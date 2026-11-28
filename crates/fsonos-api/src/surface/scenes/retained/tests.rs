use super::*;
use crate::surface::scenes::{SceneDto, SceneSaveRequest};
use crate::zones::fixtures::households;
use crate::{ErrorCode, Surface};
use chrono::DateTime;
use fsonos_core::clock::FakeClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::scenes::{
    NativeTrackSelection, QueueBackup, QueueBackupEntry, QueueReference, Scene, SceneNativeTrack,
    SonosPlaylistReference,
};
use fsonos_core::store::{MemStore, Store};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{HouseholdId, PlayMode, PlayerId};
use serde_json::json;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

struct NoSpeakerIo;

impl Transport for NoSpeakerIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("editing a retained scene source must not read or change speakers")
    }
}

fn queue() -> QueueReference {
    QueueReference {
        coordinator: PlayerId("RINCON_DEN".into()),
        household: Some(HouseholdId("HH_ONE".into())),
        update_id: 19,
        track: 2,
        position_secs: 73,
        play_mode: Some(PlayMode::RepeatOne),
        boot_seq: Some(7),
    }
}

fn sources() -> Vec<SceneSource> {
    let uri = "https://example.invalid/retained.mp3";
    let metadata = format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"saved\" parentID=\"Q:0\" restricted=\"1\">\
         <dc:title>Synthetic private source metadata</dc:title>\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res>{uri}</res></item></DIDL-Lite>"
    );
    vec![
        SceneSource::Uri {
            uri: uri.into(),
            metadata: metadata.clone(),
        },
        SceneSource::Favorite {
            name: "Saved radio".into(),
            uri: Some(uri.into()),
        },
        SceneSource::Queue { queue: queue() },
        SceneSource::QueueBackup {
            backup: QueueBackup {
                reference: queue(),
                entries: vec![
                    QueueBackupEntry {
                        uri: uri.into(),
                        metadata: metadata.clone(),
                    },
                    QueueBackupEntry {
                        uri: uri.into(),
                        metadata: metadata.clone(),
                    },
                ],
            },
        },
        SceneSource::SonosPlaylistTracks {
            selection: NativeTrackSelection {
                playlist: SonosPlaylistReference {
                    household: HouseholdId("HH_ONE".into()),
                    id: "SQ:7".into(),
                    title: "Retained native playlist".into(),
                },
                positions: vec![3, 3],
                tracks: vec![
                    SceneNativeTrack {
                        id: "saved".into(),
                        title: "Retained native track".into(),
                        uri: uri.into(),
                        metadata: metadata
                            .replace("Synthetic private source metadata", "Retained native track",),
                        description: None,
                        art_uri: None,
                    };
                    2
                ],
            },
        },
    ]
}

fn original(source: SceneSource, playing: Option<bool>) -> Scene {
    Scene {
        name: "Evening".into(),
        groups: vec![SceneGroup {
            coordinator: "Den".into(),
            members: vec!["Kitchen@HH_ONE".into()],
            source,
            playing,
        }],
        volumes: BTreeMap::from([("Den".into(), 21)]),
        mutes: BTreeMap::from([("Kitchen@HH_ONE".into(), true)]),
        writer: Some("cli".into()),
    }
}

fn surface(scene: &Scene, houses: Vec<HouseholdState>) -> Surface {
    surface_with(scene, Box::new(move |_| Ok(houses.clone())))
}

fn surface_with(scene: &Scene, survey: crate::surface::Survey) -> Surface {
    let mut store = MemStore::default();
    store
        .save_scene(&StoredScene {
            name: scene.name.clone(),
            spec: serde_json::to_string(scene).unwrap(),
            updated: 12,
        })
        .unwrap();
    Surface::new(
        Box::new(NoSpeakerIo),
        survey,
        Policy::default(),
        Box::new(FakeClock::new(
            DateTime::parse_from_rfc3339("2026-10-08T12:00:00Z").unwrap(),
        )),
    )
    .with_action_log(Box::new(store), "retained-scene")
}

fn stored(surface: &Surface) -> Scene {
    surface
        .with_store(|store| Ok(scenes::from_stored(&store.scenes()?.remove(0)).unwrap()))
        .unwrap()
        .unwrap()
}

fn edit(saved: &SceneDto) -> SceneSaveRequest {
    serde_json::from_value(json!({
        "expected_revision": saved.revision,
        "groups": [{ "coordinator": "Den", "members": ["Kitchen@HH_ONE"],
            "source": {"kind": "saved", "name": "Den"} }],
        "volumes": {"Den": 29}, "mutes": {"Kitchen@HH_ONE": false}
    }))
    .unwrap()
}

#[test]
fn levels_and_playback_edits_retain_every_private_source_and_undo_the_exact_original() {
    for source in sources() {
        for playing in [None, Some(false), Some(true)] {
            let before = original(source.clone(), playing);
            let surface = surface(&before, households());
            let observed = surface.scene(&Client::Cli, "Evening").unwrap();
            let request = edit(&observed);
            let saved = surface
                .save_scene_with(&Client::Cli, "Evening", &request)
                .unwrap();
            let after = stored(&surface);
            assert_eq!(after.groups[0].source, source);
            assert_eq!(after.groups[0].playing, playing);
            assert_eq!(after.volumes["Den"], 29);
            assert!(!after.mutes["Kitchen@HH_ONE"]);
            assert_ne!(saved.revision, observed.revision);
            assert!(
                !serde_json::to_string(&saved)
                    .unwrap()
                    .contains("Synthetic private source metadata")
            );
            surface.undo(&Client::Cli, true).unwrap().unwrap();
            assert_eq!(stored(&surface), before);
            assert_eq!(surface.scene(&Client::Cli, "Evening").unwrap(), observed);
        }
    }
}

#[test]
fn explicit_playback_and_membership_changes_do_not_recapture_the_source() {
    let before = original(sources().remove(0), None);
    let surface = surface(&before, households());
    let mut request = edit(&surface.scene(&Client::Cli, "Evening").unwrap());
    request.groups[0].playing = Some(false);
    request.groups[0].members.clear();
    surface
        .save_scene_with(&Client::Cli, "Evening", &request)
        .unwrap();
    let after = stored(&surface);
    assert_eq!(after.groups[0].source, before.groups[0].source);
    assert_eq!(after.groups[0].playing, Some(false));
    assert!(after.groups[0].members.is_empty());
}

#[test]
fn retained_sources_require_the_exact_existing_revision_and_authorized_scene() {
    let before = original(sources().remove(0), Some(true));
    let surface = surface(&before, households());
    let observed = surface.scene(&Client::Cli, "Evening").unwrap();
    for revision in [None, Some("absent"), Some("scene-v1:old")] {
        let mut request = edit(&observed);
        request.expected_revision = revision.map(str::to_owned);
        assert!(
            surface
                .save_scene_with(&Client::Cli, "Evening", &request)
                .is_err()
        );
        assert_eq!(stored(&surface), before);
    }
    let request = edit(&observed);
    assert_eq!(
        surface
            .save_scene_with(&Client::Cli, "Different scene", &request)
            .unwrap_err()
            .code,
        ErrorCode::ConfigChanged
    );
    assert_eq!(
        surface
            .save_scene_with(&Client::Tailnet("tag:other".into()), "Evening", &request)
            .unwrap_err()
            .code,
        ErrorCode::PolicyDenied
    );
    let changed = surface
        .save_scene_with(&Client::Cli, "Evening", &request)
        .unwrap();
    assert_eq!(
        surface
            .save_scene_with(&Client::Cli, "Evening", &request)
            .unwrap_err()
            .code,
        ErrorCode::ConfigChanged
    );
    assert_eq!(surface.scene(&Client::Cli, "Evening").unwrap(), changed);
}

#[test]
fn source_references_cannot_be_duplicated_injected_or_moved_to_another_player() {
    let before = original(sources().remove(0), Some(true));
    let surface = surface(&before, households());
    let observed = surface.scene(&Client::Cli, "Evening").unwrap();
    for destination in ["Kitchen@HH_ONE", "Patio"] {
        let mut request = edit(&observed);
        request.groups[0].coordinator = destination.into();
        assert!(
            surface
                .save_scene_with(&Client::Cli, "Evening", &request)
                .is_err()
        );
    }
    for name in ["den", "Patio", "", "Den\n"] {
        let mut request = edit(&observed);
        request.groups[0].source.as_mut().unwrap().name = Some(name.into());
        assert!(
            surface
                .save_scene_with(&Client::Cli, "Evening", &request)
                .is_err()
        );
    }
    let mut request = edit(&observed);
    request.groups.push(request.groups[0].clone());
    assert!(
        surface
            .save_scene_with(&Client::Cli, "Evening", &request)
            .is_err()
    );
    for (field, value) in [
        ("uri", json!("https://example.invalid/another")),
        (
            "queue",
            json!({
                "coordinator": "RINCON_DEN", "update_id": 2, "track": 1, "position_secs": 0
            }),
        ),
        ("tracks", json!([])),
        ("direction", json!({})),
    ] {
        let mut request = serde_json::to_value(edit(&observed)).unwrap();
        request["groups"][0]["source"][field] = value;
        let request = serde_json::from_value(request).unwrap();
        assert!(
            surface
                .save_scene_with(&Client::Cli, "Evening", &request)
                .is_err()
        );
    }
    assert_eq!(stored(&surface), before);
}

#[test]
fn private_queue_identity_rejects_reused_room_names_or_a_changed_household() {
    for source in sources().into_iter().filter(|source| {
        matches!(
            source,
            SceneSource::Queue { .. } | SceneSource::QueueBackup { .. }
        )
    }) {
        for changed_house in [false, true] {
            let before = original(source.clone(), Some(false));
            let mut houses = households();
            if changed_house {
                houses[0].id = Some(HouseholdId("HH_OTHER".into()));
            } else {
                let room = houses[0]
                    .rooms
                    .iter_mut()
                    .find(|room| room.name == "Den")
                    .unwrap();
                room.primary = PlayerId("RINCON_REPLACEMENT".into());
                room.players = vec![room.primary.clone()];
            }
            let surface = surface(&before, houses);
            let request = edit(&surface.scene(&Client::Cli, "Evening").unwrap());
            assert_eq!(
                surface
                    .save_scene_with(&Client::Cli, "Evening", &request)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
            assert_eq!(stored(&surface), before);
        }
    }
}

#[test]
fn a_private_source_change_during_preparation_wins_over_the_retained_edit() {
    let before = original(sources().remove(0), Some(false));
    let (enter, entered) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let released = Mutex::new(released);
    let surface = Arc::new(surface_with(
        &before,
        Box::new(move |_| {
            enter.send(()).unwrap();
            released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(households())
        }),
    ));
    let request = edit(&surface.scene(&Client::Cli, "Evening").unwrap());
    let editing = Arc::clone(&surface);
    let thread =
        std::thread::spawn(move || editing.save_scene_with(&Client::Cli, "Evening", &request));
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut other = before;
    let SceneSource::Uri { metadata, .. } = &mut other.groups[0].source else {
        unreachable!()
    };
    metadata.push_str("<!-- private source changed -->");
    surface
        .with_store(|store| {
            store.save_scene(&StoredScene {
                name: other.name.clone(),
                spec: serde_json::to_string(&other).unwrap(),
                updated: 13,
            })
        })
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(
        thread.join().unwrap().unwrap_err().code,
        ErrorCode::ConfigChanged
    );
    assert_eq!(stored(&surface), other);
}
