use super::*;
use crate::docs::{AV_TRANSPORT, CONTENT_DIRECTORY};
use crate::model::{Source, TransportState};
use crate::{SimClock, SimModel};
use fsonos_proto::didl::{spotify_bare_didl, spotify_bare_uri};

const EPISODE: &str = "spotify:episode:0123456789abcdefghijkl";

fn state(generation: u8) -> State {
    let mut state = State::new(vec![crate::household(generation)], SimClock::default());
    state.add_player(
        "Synthetic room",
        if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        },
        0,
    );
    let transport = &mut state.players[0].transport;
    transport.queue = state.households[0].saved_playlists[0].tracks.clone();
    transport.source = Source::Queue;
    transport.state = TransportState::PausedPlayback;
    transport.track = 2;
    transport.position_ms = 23_000;
    transport.queue_update_id = 71;
    transport.play_mode = "SHUFFLE_REPEAT_ONE".into();
    transport.sleep_at = Some(900_000);
    state
}

fn args(state: &State, title: &str) -> Vec<(String, String)> {
    let sid = state.households[0].params.sid;
    [
        ("InstanceID", "0".into()),
        ("Title", title.into()),
        ("EnqueuedURI", spotify_bare_uri(EPISODE, sid)),
        (
            "EnqueuedURIMetaData",
            spotify_bare_didl(EPISODE, "Selected episode", sid),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

fn get<'a>(out: &'a Out, name: &str) -> &'a str {
    &out.iter().find(|(key, _)| *key == name).unwrap().1
}

#[test]
fn creating_selected_playlists_preserves_live_playback_and_equal_titles_are_distinct() {
    for generation in [1, 2] {
        let mut state = state(generation);
        let original_players = format!("{:?}", state.players);
        let original_catalog = format!("{:?}", state.households[0].saved_playlists);
        let original_favorites = format!("{:?}", state.households[0].favorites);
        let old_count = state.households[0].saved_playlists.len();
        let before_revision = state.households[0].saved_playlists_update_id;
        let arguments = args(&state, "New & selected");
        let mut ids = Vec::new();
        for number in 1..=2 {
            let reply = state
                .invoke(0, &AV_TRANSPORT, "CreateSavedQueue", &Args(&arguments))
                .unwrap();
            assert_eq!(get(&reply, "NumTracksAdded"), "1");
            assert_eq!(get(&reply, "NewQueueLength"), "1");
            assert_eq!(
                get(&reply, "NewUpdateID"),
                (before_revision + number).to_string()
            );
            ids.push(get(&reply, "AssignedObjectID").to_owned());
            let browse = [
                ("ObjectID".into(), ids.last().unwrap().clone()),
                ("BrowseFlag".into(), "BrowseDirectChildren".into()),
                ("StartingIndex".into(), "0".into()),
                ("RequestedCount".into(), "100".into()),
            ];
            let contents = state
                .invoke(0, &CONTENT_DIRECTORY, "Browse", &Args(&browse))
                .unwrap();
            let objects = parse_didl(get(&contents, "Result")).unwrap();
            assert_eq!(objects.len(), 1);
            assert_eq!(objects[0].title, "Selected episode");
            assert_eq!(objects[0].res.as_ref().unwrap().uri, arguments[2].1);
            assert_eq!(get(&contents, "UpdateID"), get(&reply, "NewUpdateID"));
            assert_eq!(format!("{:?}", state.players), original_players);
            assert_eq!(
                format!("{:?}", &state.households[0].saved_playlists[..old_count]),
                original_catalog
            );
            assert_eq!(
                format!("{:?}", state.households[0].favorites),
                original_favorites
            );
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(state.households[0].saved_playlists.len(), old_count + 2);
    }
}

#[test]
fn invalid_or_empty_creation_source_does_not_allocate_a_native_object() {
    for generation in [1, 2] {
        let mut state = state(generation);
        for (name, value, expected) in [
            ("InstanceID", "1", INVALID_ARGS),
            ("Title", "", INVALID_ARGS),
            ("EnqueuedURI", "", Fault(811)),
            ("EnqueuedURIMetaData", "", Fault(811)),
            ("EnqueuedURIMetaData", "<DIDL-Lite/>", INVALID_ARGS),
            (
                "EnqueuedURI",
                "https://example.test/another.mp3",
                INVALID_ARGS,
            ),
        ] {
            let before = format!("{:?}{:?}", state.players, state.households);
            let mut arguments = args(&state, "New");
            arguments.iter_mut().find(|(key, _)| key == name).unwrap().1 = value.into();
            assert_eq!(
                state.invoke(0, &AV_TRANSPORT, "CreateSavedQueue", &Args(&arguments)),
                Err(expected)
            );
            assert_eq!(format!("{:?}{:?}", state.players, state.households), before);
        }
        state.add_player(
            "Synthetic member",
            if generation == 1 {
                SimModel::Play5Gen1
            } else {
                SimModel::One
            },
            0,
        );
        state.players[1].coordinator = 0;
        let arguments = args(&state, "New");
        let before = format!("{:?}{:?}", state.players, state.households);
        assert_eq!(
            state.invoke(1, &AV_TRANSPORT, "CreateSavedQueue", &Args(&arguments)),
            Err(SONOS_FAILURE)
        );
        assert_eq!(format!("{:?}{:?}", state.players, state.households), before);
    }
}
