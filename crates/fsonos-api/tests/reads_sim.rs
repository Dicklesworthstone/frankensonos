//! Library search and play history through `Surface`, against `fsonos-sim`
//! players over real sockets: the owner's saved tracks and a household's
//! favorites rank together, and plays started through the surface are
//! recorded for `recent_plays`, newest first, under the room that played
//! them.

use fsonos_api::plan::plan_play;
use fsonos_api::surface::{Surface, Survey};
use fsonos_api::{ErrorCode, PlayFavoriteRequest, PlayRequest, SearchRequest};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::{LibraryEntry, LibraryOrigin, MemStore, Store};
use fsonos_sim::{SimHandle, SimHousehold, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, Track};
use std::time::Duration;

const STREAM: &str = "x-rincon-mp3radio://stream.example.invalid/a.mp3";

#[test]
fn member_state_reads_group_mute_from_the_coordinator_on_both_generations() {
    for generation in [1, 2] {
        let builder = SimHousehold::builder();
        let sim = match generation {
            1 => builder.s1([
                SimPlayerSpec::new("Leader", SimModel::Play5Gen1),
                SimPlayerSpec::new("Member", SimModel::Play5Gen1),
            ]),
            _ => builder.s2([
                SimPlayerSpec::new("Leader", SimModel::One),
                SimPlayerSpec::new("Member", SimModel::One),
            ]),
        }
        .spawn()
        .unwrap();
        let lan = sim.lan();
        let leader = sim.player("Leader").unwrap();
        let member = sim.player("Member").unwrap();
        fsonos_proto::control::join_group(&lan, member.ip, &PlayerId(leader.uuid.clone())).unwrap();
        let surface = surface(&sim, MemStore::default());
        for (leader_mute, member_mute, group_mute) in [
            (false, true, false),
            (true, true, true),
            (true, false, false),
            (false, false, false),
        ] {
            fsonos_proto::control::set_mute(&lan, leader.ip, leader_mute).unwrap();
            fsonos_proto::control::set_mute(&lan, member.ip, member_mute).unwrap();
            let before = sim.soap_log().len();
            let state = surface.zone_state(&Client::Cli, "Member").unwrap();
            assert_eq!(state.mute, Some(member_mute), "S{generation}");
            assert_eq!(state.group_mute, Some(group_mute), "S{generation}");
            assert_eq!(
                serde_json::to_value(&state).unwrap()["group_mute"],
                serde_json::json!(group_mute)
            );
            let log = sim.soap_log();
            let reads = &log[before..];
            let group_reads: Vec<_> = reads
                .iter()
                .filter(|entry| entry.action == "GetGroupMute")
                .collect();
            assert_eq!(group_reads.len(), 1);
            assert_eq!(group_reads[0].room, "Leader");
            assert!(reads.iter().all(|entry| entry.action.starts_with("Get")));
        }
        sim.shutdown();
    }
}

fn surface(sim: &SimHandle, store: MemStore) -> Surface {
    let survey: Survey = Box::new(|t| {
        Ok(fsonos_core::inventory::survey(t, &[], Duration::from_millis(500))?.households)
    });
    Surface::new(
        Box::new(sim.lan()),
        survey,
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(store), "mcp")
}

fn library() -> MemStore {
    let mut store = MemStore::default();
    let entry = |title: &str, artist: &str, id: &str| LibraryEntry {
        track: Track {
            title: title.into(),
            artist: Some(artist.into()),
            album: Some("Goldberg Variations".into()),
            source_uri: format!("spotify:track:{id}"),
            uri: None,
            duration_secs: Some(180),
        },
        is_classical: true,
        added: 1_700_000_000,
        album_uri: None,
        album_artists: Some(artist.into()),
        origin: LibraryOrigin::SavedAlbum,
        disc_number: Some(1),
        track_number: Some(1),
        work_key: None,
        ..LibraryEntry::default()
    };
    store
        .upsert_library(&[
            entry(
                "Goldberg Variations, BWV 988: Aria",
                "Glenn Gould",
                "aria00000000000000000a",
            ),
            entry(
                "Symphony No. 9: Largo",
                "Antonin Dvorak",
                "largo000000000000000b",
            ),
        ])
        .unwrap();
    store
}

fn search(query: &str, zone: Option<&str>) -> SearchRequest {
    SearchRequest {
        query: query.into(),
        zone: zone.map(str::to_string),
        limit: None,
    }
}

#[test]
fn the_library_and_a_households_favorites_rank_together() {
    let sim = SimHousehold::standard().spawn().unwrap();
    let surface = surface(&sim, library());
    let hits = surface
        .search_library(&Client::Cli, &search("bwv 988", None))
        .unwrap();
    assert_eq!(hits[0].kind, "track");
    assert_eq!(
        hits[0].source_uri.as_deref(),
        Some("spotify:track:aria00000000000000000a")
    );
    // Favorites need a room: they belong to its household.
    assert!(
        surface
            .search_library(&Client::Cli, &search("sim radio", None))
            .unwrap()
            .is_empty()
    );
    let hits = surface
        .search_library(&Client::Cli, &search("sim radio", Some("Living Room")))
        .unwrap();
    assert_eq!(hits[0].kind, "favorite", "{hits:?}");
    assert!(hits[0].favorite.as_deref().unwrap().starts_with("FV:2/"));
    // Bad requests are coded.
    let empty = surface
        .search_library(&Client::Cli, &search("  ", None))
        .unwrap_err();
    assert_eq!(empty.code, ErrorCode::InvalidArgument);
    let many = SearchRequest {
        limit: Some(500),
        ..search("x", None)
    };
    assert_eq!(
        surface
            .search_library(&Client::Cli, &many)
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
}

#[test]
fn a_library_play_is_named_in_the_history() {
    let sim = SimHousehold::standard().spawn().unwrap();
    let surface = surface(&sim, library());
    for source_uri in ["spotify:track:aria00000000000000000a", STREAM] {
        let req = PlayRequest {
            zone: "Living Room".into(),
            source_uri: source_uri.into(),
            title: None,
        };
        surface
            .control(&Client::Cli, "play", |h| plan_play(h, &req))
            .unwrap();
    }
    let plays = surface.recent_plays(&Client::Cli, None, 20).unwrap();
    assert_eq!(plays.len(), 2, "{plays:?}");
    // Newest first: the stream has no name; the saved track has its own.
    assert_eq!(
        (plays[0].title.as_deref(), plays[0].artist.as_deref()),
        (None, None)
    );
    assert_eq!(
        (plays[1].title.as_deref(), plays[1].artist.as_deref()),
        (
            Some("Goldberg Variations, BWV 988: Aria"),
            Some("Glenn Gould")
        ),
        "{plays:?}"
    );
    sim.shutdown();
}

#[test]
fn plays_through_the_surface_are_history_newest_first() {
    let sim = SimHousehold::standard().spawn().unwrap();
    let surface = surface(&sim, MemStore::default());
    assert!(
        surface
            .recent_plays(&Client::Cli, None, 20)
            .unwrap()
            .is_empty()
    );

    let req = PlayRequest {
        zone: "Kitchen".into(),
        source_uri: STREAM.into(),
        title: None,
    };
    surface
        .control(&Client::Cli, "play", |h| plan_play(h, &req))
        .unwrap();
    surface
        .play_favorite(
            &Client::Cli,
            &PlayFavoriteRequest {
                zone: "Living Room".into(),
                favorite: "sim radio".into(),
            },
        )
        .unwrap();

    let all = surface.recent_plays(&Client::Cli, None, 20).unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0].room.as_deref(), Some("Living Room"), "newest first");
    assert_eq!(all[1].source_uri, STREAM);
    assert_eq!(all[1].room.as_deref(), Some("Kitchen"));

    let kitchen = surface
        .recent_plays(&Client::Cli, Some("kitchen"), 20)
        .unwrap();
    assert_eq!(kitchen.len(), 1);
    assert_eq!(kitchen[0].source_uri, STREAM);
}
