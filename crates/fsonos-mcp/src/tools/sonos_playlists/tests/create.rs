use super::*;
use fsonos_api::surface::queue::QueueTrackInput;
use fsonos_api::surface::sonos_playlists::CreateSonosPlaylistRequest;

fn request() -> CreateSonosPlaylistRequest {
    CreateSonosPlaylistRequest {
        zone: "Den@S2".into(),
        title: "Evening".into(),
        tracks: vec![QueueTrackInput {
            source_uri: "spotify:track:0000000000000000000001".into(),
            title: Some("Selected track".into()),
        }],
    }
}

#[test]
fn creation_forwards_exactly_once_and_preserves_the_new_identity_and_receipt() {
    for logged in [false, true] {
        let receipt = json!({
            "done":"created selected playlist", "zone":"Den",
            "playlist":{"id":"SQ:8","title":"Evening"}, "revision":"saved:created", "total":1,
            "source_uris":["spotify:track:0000000000000000000001"], "titles":["Selected track"], "logged":logged,
        });
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Some(Ok(receipt.clone())),
        });
        let result = backend(&reply).create_sonos_playlist(&request()).unwrap();
        assert!(!result.is_error);
        assert_eq!(result.structured_content, Some(receipt));
        let text = serde_json::to_string(&result.content).unwrap();
        assert_eq!(text.contains("do not repeat this creation"), !logged);
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["POST", "/sonos/playlists/create", request()])]
        );
    }
}

#[test]
fn partial_or_unreadable_creations_never_fall_back_or_retry() {
    for answer in [
        Err(Failure::new(
            ErrorCode::OutcomeUncertain,
            "SQ:8 contains 1 of 3 confirmed occurrences",
        )),
        Err(Failure::new(ErrorCode::PlayerUnreachable, "not reachable")),
        Err(Failure::new(ErrorCode::PolicyDenied, "not permitted")),
        Ok(json!({"done":"missing receipt"})),
    ] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Some(answer),
        });
        assert!(backend(&reply).create_sonos_playlist(&request()).is_err());
        assert_eq!(reply.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn invalid_creation_stops_before_forwarding_and_tool_requires_typed_selection() {
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: None,
    });
    assert!(
        backend(&reply)
            .create_sonos_playlist(&CreateSonosPlaylistRequest {
                tracks: vec![],
                ..request()
            })
            .is_err()
    );
    assert!(reply.calls.lock().unwrap().is_empty());
    let definition = fastmcp_server::ToolHandler::definition(&CreateSonosPlaylist);
    assert_eq!(definition.name, "create_sonos_playlist");
    assert_ne!(definition.annotations.and_then(|a| a.read_only), Some(true));
    let schema = definition.input_schema;
    assert_eq!(schema["required"], json!(["zone", "title", "tracks"]));
    assert_eq!(schema["properties"]["tracks"]["type"], "array");
    let items = &schema["properties"]["tracks"]["items"];
    let items = items["$ref"]
        .as_str()
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| schema.pointer(pointer))
        .unwrap_or(items);
    assert_eq!(items["properties"]["source_uri"]["type"], "string");
    assert!(items["properties"].get("title").is_some());
    assert_eq!(items["required"], json!(["source_uri"]));
    for field in ["playlist", "expected_revision", "overwrite", "metadata"] {
        assert!(schema["properties"].get(field).is_none());
    }
    let full = crate::server_with(Vec::new(), crate::Profile::Full);
    assert!(
        full.tools()
            .iter()
            .any(|tool| tool.name == "create_sonos_playlist")
    );
    let essentials = crate::server_with(Vec::new(), crate::Profile::Essentials);
    assert!(
        essentials
            .tools()
            .iter()
            .all(|tool| tool.name != "create_sonos_playlist")
    );
}
