//! Create a native playlist from one retained track without touching playback.
//! The device-derived AVTransport signature is recorded in docs/RE_CDS.md;
//! a real source and DIDL are required (an empty source can answer fault 811).

use super::saved_append::validate_track;
use crate::{ProtoError, Transport, soap};
use std::net::IpAddr;

/// Native creation acknowledgement. The caller must browse this exact object
/// and prove its initial contents and revision before appending more tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedQueueCreated {
    pub playlist_id: String,
    pub added: u32,
    pub total: u32,
    pub update_id: u32,
}

/// Create a new saved playlist seeded by exactly one native music-track item.
/// This sends CreateSavedQueue once; it never clears or changes the live queue
/// and never treats an equal title as an existing destination. A lost response
/// may follow a completed creation and must not trigger another create request.
pub fn create_saved_queue<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    title: &str,
    uri: &str,
    metadata: &str,
) -> Result<SavedQueueCreated, ProtoError> {
    if title.trim().is_empty() || title.len() > 1023 || title.chars().any(char::is_control) {
        return Err(ProtoError::Malformed(
            "a saved playlist title must contain 1–1023 bytes without control characters".into(),
        ));
    }
    validate_track(uri, metadata)?;
    let response = soap::call(
        transport,
        host,
        &soap::AV_TRANSPORT,
        "CreateSavedQueue",
        &soap::args_xml(&[
            ("InstanceID", "0"),
            ("Title", title),
            ("EnqueuedURI", uri),
            ("EnqueuedURIMetaData", metadata),
        ]),
    )?;
    let id = response.require("AssignedObjectID")?;
    if id.len() > 1024
        || !id
            .strip_prefix("SQ:")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(ProtoError::Malformed(
            "saved playlist creation did not return an exact SQ: object id".into(),
        ));
    }
    let field = |name| {
        response.require_u32(name).map_err(|error| {
            ProtoError::Malformed(format!(
                "saved playlist {id} was assigned but its creation acknowledgement is incomplete: {error}"
            ))
        })
    };
    Ok(SavedQueueCreated {
        playlist_id: id.to_owned(),
        added: field("NumTracksAdded")?,
        total: field("NewQueueLength")?,
        update_id: field("NewUpdateID")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::didl::{spotify_bare_didl, spotify_bare_uri};
    use crate::xml;
    use std::cell::RefCell;

    const SOURCE: &str = "spotify:episode:0123456789abcdefghijkl";

    #[derive(Default)]
    struct Wire {
        calls: RefCell<Vec<String>>,
        reply: Option<&'static str>,
        lost: bool,
    }

    impl Transport for Wire {
        fn soap_post(
            &self,
            _: IpAddr,
            path: &str,
            action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            assert_eq!(path, "/MediaRenderer/AVTransport/Control");
            assert_eq!(
                action,
                "\"urn:schemas-upnp-org:service:AVTransport:1#CreateSavedQueue\""
            );
            self.calls.borrow_mut().push(body.into());
            if self.lost {
                return Err(ProtoError::Network {
                    target: "synthetic player".into(),
                    detail: "creation reply lost".into(),
                });
            }
            Ok(soap::envelope(
                &soap::AV_TRANSPORT,
                "CreateSavedQueueResponse",
                self.reply.unwrap_or(
                    "<NumTracksAdded>1</NumTracksAdded><NewQueueLength>1</NewQueueLength><AssignedObjectID>SQ:8</AssignedObjectID><NewUpdateID>27</NewUpdateID>",
                ),
            ))
        }
    }

    fn create(wire: &Wire, title: &str) -> Result<SavedQueueCreated, ProtoError> {
        create_saved_queue(
            wire,
            "192.0.2.10".parse().unwrap(),
            title,
            &spotify_bare_uri(SOURCE, 42),
            &spotify_bare_didl(SOURCE, "Episode & friends", 42),
        )
    }

    #[test]
    fn creation_seeds_the_native_playlist_and_preserves_wire_argument_order() {
        let wire = Wire::default();
        assert_eq!(
            create(&wire, "New & selected").unwrap(),
            SavedQueueCreated {
                playlist_id: "SQ:8".into(),
                added: 1,
                total: 1,
                update_id: 27,
            }
        );
        let calls = wire.calls.borrow();
        assert_eq!(calls.len(), 1);
        let doc = xml::parse(&calls[0]).unwrap();
        let action = doc
            .descendants()
            .find(|node| node.has_tag_name("CreateSavedQueue"))
            .unwrap();
        let fields: Vec<_> = action
            .children()
            .filter(roxmltree::Node::is_element)
            .map(|node| (node.tag_name().name(), node.text().unwrap_or_default()))
            .collect();
        let uri = spotify_bare_uri(SOURCE, 42);
        let metadata = spotify_bare_didl(SOURCE, "Episode & friends", 42);
        assert_eq!(
            fields,
            [
                ("InstanceID", "0"),
                ("Title", "New & selected"),
                ("EnqueuedURI", uri.as_str()),
                ("EnqueuedURIMetaData", metadata.as_str()),
            ]
        );
    }

    #[test]
    fn lost_or_malformed_creation_replies_never_issue_a_second_write() {
        let wire = Wire {
            lost: true,
            ..Wire::default()
        };
        assert!(matches!(
            create(&wire, "New"),
            Err(ProtoError::Network { .. })
        ));
        assert_eq!(wire.calls.borrow().len(), 1);
        for reply in [
            "<AssignedObjectID>Q:0</AssignedObjectID>",
            "<AssignedObjectID>SQ:</AssignedObjectID>",
            "<AssignedObjectID>SQ:8</AssignedObjectID>",
            "<AssignedObjectID>SQ:8</AssignedObjectID><NumTracksAdded>1</NumTracksAdded><NewQueueLength>1</NewQueueLength><NewUpdateID>invalid</NewUpdateID>",
        ] {
            let wire = Wire {
                reply: Some(reply),
                ..Wire::default()
            };
            assert!(matches!(
                create(&wire, "New"),
                Err(ProtoError::Malformed(_))
            ));
            assert_eq!(wire.calls.borrow().len(), 1);
        }
    }

    #[test]
    fn invalid_titles_and_sources_do_not_create_an_empty_playlist() {
        let wire = Wire::default();
        for title in [String::new(), "   ".into(), "a\nb".into(), "x".repeat(1024)] {
            assert!(create(&wire, &title).is_err());
        }
        assert!(create_saved_queue(&wire, "192.0.2.10".parse().unwrap(), "New", "", "").is_err());
        assert!(wire.calls.borrow().is_empty());
    }
}
