//! Discover and use native saved Sonos playlists directly and through the
//! daemon's real HTTP API; no Spotify token or My Sonos favorite is needed.

#[path = "e2e_sonos_playlists/composition.rs"]
mod composition;
mod e2e;

use e2e::{Run, Scenario};
use fsonos_api::surface::queue::{QueueAddedDto, QueueDto};
use fsonos_api::surface::sonos_playlists::{
    ManagedSonosPlaylistDto, SavedSonosPlaylistDto, SonosPlaylistContentsDto, SonosPlaylistDto,
    SonosPlaylistOperation, SonosPlaylistSearchDto, SonosPlaylistTrackDto, SonosPlaylistTrackMode,
    SonosPlaylistTracksDto,
};
use fsonos_proto::content::{QUEUE, browse_all};
use fsonos_proto::control as soap;
use fsonos_proto::didl::DidlObject;
use fsonos_sim::SimHousehold;
use fsonos_types::TransportState;
use std::time::Duration;

fn setup(name: &str) -> Scenario {
    let mut s = Scenario::start(name);
    let sim = s.sim(SimHousehold::standard());
    sim.retain_favorites(1, |_| false).unwrap();
    sim.retain_favorites(2, |_| false).unwrap();
    s
}

fn call(s: &mut Scenario, route: &str, step: &str, args: &[&str]) -> Run {
    let missing = s.dir().join("no-client-seeds.toml");
    let mut command = vec![route, "--json"];
    if route == "--daemon" {
        // A local fallback cannot read this file: every daemon call must use
        // the daemon's warm catalog and control state.
        command.extend(["--seeds", missing.to_str().unwrap()]);
    }
    command.extend_from_slice(args);
    s.cli(step, &command)
}

fn exercise(s: &mut Scenario, route: &str) {
    for (room, generation) in [("Kitchen", "S1"), ("Living Room", "S2")] {
        let host = s.ip(room);
        let catalog = call(s, route, "native-list", &["playlists", room]);
        assert!(catalog.ok(), "{catalog:?}");
        let listed: Vec<SonosPlaylistDto> = serde_json::from_str(&catalog.stdout).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "SQ:1");
        assert_eq!(listed[0].title, format!("Saved Mix {generation}"));
        let before = soap::get_transport_info(&s.lan(), host).unwrap().state;
        let queued = call(
            s,
            route,
            "native-append",
            &["play", room, "--playlist", "SQ:7", "--queue"],
        );
        assert!(queued.ok(), "{queued:?}");
        let added: QueueAddedDto = serde_json::from_str(&queued.stdout).unwrap();
        s.check(
            "native-append",
            "cli",
            "native append leaves playback unchanged",
            added.count == 3
                && added.first == 1
                && soap::get_transport_info(&s.lan(), host).unwrap().state == before,
            &queued.stdout,
        );

        let played = call(
            s,
            route,
            "native-play",
            &["play", room, "--playlist", &listed[0].title],
        );
        assert!(played.ok(), "{played:?}");
        let selected = browse_all(&s.lan(), host, QUEUE).unwrap();
        let playing = soap::get_position_info(&s.lan(), host).unwrap().uri;
        s.check(
            "native-play",
            "cli",
            "playing a named Sonos playlist replaces the queue",
            selected.len() == 2
                && played.stdout.contains("Sonos playlist")
                && soap::get_transport_info(&s.lan(), host).unwrap().state
                    == TransportState::Playing,
            &played.stdout,
        );

        inspect_saved_contents(s, route, room, &selected, &playing);

        let next = call(
            s,
            route,
            "native-next",
            &["play", room, "--playlist", "SQ:7", "--next"],
        );
        assert!(next.ok(), "{next:?}");
        let added: QueueAddedDto = serde_json::from_str(&next.stdout).unwrap();
        s.check(
            "native-next",
            "cli",
            "native next adds the saved order without restarting playback",
            added.first == 2
                && added.count == 3
                && added.playing_queue
                && browse_all(&s.lan(), host, QUEUE).unwrap().len() == 5
                && soap::get_position_info(&s.lan(), host).unwrap().uri == playing,
            &next.stdout,
        );
        let undone = call(s, route, "native-undo", &["undo"]);
        s.check(
            "native-undo",
            "cli",
            "undo removes only the confirmed native insertion",
            undone.ok() && browse_all(&s.lan(), host, QUEUE).unwrap() == selected,
            format!("{} {}", undone.stdout, undone.stderr),
        );

        save_and_recall(s, route, room, generation, &selected);
        select_native_tracks(s, route, room);
        select_native_track(s, route, room);
        composition::exercise(s, route, room);
        manage_saved_playlist(s, route, room);
    }
}

fn select_native_tracks(s: &mut Scenario, route: &str, room: &str) {
    let read = call(
        s,
        route,
        "native-batch-read",
        &["playlist-contents", room, "SQ:7"],
    );
    assert!(read.ok(), "{read:?}");
    let page: SonosPlaylistContentsDto = serde_json::from_str(&read.stdout).unwrap();
    let selected: Vec<_> = [3, 2, 3]
        .into_iter()
        .map(|position| {
            page.items[position - 1]
                .uri
                .clone()
                .expect("playable saved occurrence")
        })
        .collect();
    queue_native_selection(s, route, room, &page, &selected);
    play_native_selection(s, route, room, &page, &selected);
}

fn queue_native_selection(
    s: &mut Scenario,
    route: &str,
    room: &str,
    page: &SonosPlaylistContentsDto,
    selected: &[String],
) {
    let host = s.ip(room);
    soap::pause(&s.lan(), host).unwrap();
    let original = browse_all(&s.lan(), host, QUEUE).unwrap();
    let before = soap::get_position_info(&s.lan(), host).unwrap();
    let transport = soap::get_transport_info(&s.lan(), host).unwrap();
    for mode in ["next", "append"] {
        let queue = call(s, route, "native-batch-destination", &["queue", room]);
        assert!(queue.ok(), "{queue:?}");
        let queue: QueueDto = serde_json::from_str(&queue.stdout).unwrap();
        let added = call(
            s,
            route,
            "native-batch-queue",
            &[
                "playlist-tracks",
                room,
                &page.playlist.id,
                "3",
                "2",
                "3",
                "--revision",
                &page.revision,
                "--queue-revision",
                queue.revision.as_ref().unwrap(),
                "--mode",
                mode,
            ],
        );
        assert!(added.ok(), "{added:?}");
        let result: SonosPlaylistTracksDto = serde_json::from_str(&added.stdout).unwrap();
        let current = browse_all(&s.lan(), host, QUEUE).unwrap();
        let first = if mode == "next" {
            2
        } else {
            original.len() + 1
        };
        let inserted: Vec<_> = current[first - 1..first + 2]
            .iter()
            .map(|item| item.res.as_ref().unwrap().uri.clone())
            .collect();
        s.check("native-batch-queue", "cli", "one native batch retains caller order and duplicate occurrences without changing playback",
            result.positions == [3, 2, 3] && result.count == Some(3)
                && result.first == Some(u32::try_from(first).unwrap()) && result.playing_queue == Some(true)
                && inserted.as_slice() == selected && current.len() == original.len() + 3
                && soap::get_position_info(&s.lan(), host).unwrap() == before
                && soap::get_transport_info(&s.lan(), host).unwrap() == transport,
            &added.stdout);
        let undone = call(s, route, "native-batch-undo", &["undo"]);
        assert!(undone.ok(), "{undone:?}");
        assert_eq!(
            browse_all(&s.lan(), host, QUEUE).unwrap(),
            original,
            "one undo removes the complete batch together"
        );
        let stale = call(
            s,
            route,
            "native-batch-stale-destination",
            &[
                "playlist-tracks",
                room,
                &page.playlist.id,
                "3",
                "2",
                "3",
                "--revision",
                &page.revision,
                "--queue-revision",
                queue.revision.as_ref().unwrap(),
                "--mode",
                mode,
            ],
        );
        assert!(!stale.ok(), "{stale:?}");
        assert_eq!(browse_all(&s.lan(), host, QUEUE).unwrap(), original);
    }
}

fn play_native_selection(
    s: &mut Scenario,
    route: &str,
    room: &str,
    page: &SonosPlaylistContentsDto,
    selected: &[String],
) {
    let host = s.ip(room);
    let original = browse_all(&s.lan(), host, QUEUE).unwrap();
    let before = soap::get_position_info(&s.lan(), host).unwrap();
    let stale = call(
        s,
        route,
        "native-batch-stale-playlist",
        &[
            "playlist-tracks",
            room,
            &page.playlist.id,
            "3",
            "2",
            "3",
            "--revision",
            "obsolete",
            "--mode",
            "play",
        ],
    );
    assert!(!stale.ok(), "{stale:?}");
    assert_eq!(browse_all(&s.lan(), host, QUEUE).unwrap(), original);
    assert_eq!(soap::get_position_info(&s.lan(), host).unwrap(), before);
    let played = call(
        s,
        route,
        "native-batch-play",
        &[
            "playlist-tracks",
            room,
            &page.playlist.id,
            "3",
            "2",
            "3",
            "--revision",
            &page.revision,
            "--mode",
            "play",
        ],
    );
    assert!(played.ok(), "{played:?}");
    let result: SonosPlaylistTracksDto = serde_json::from_str(&played.stdout).unwrap();
    let current: Vec<_> = browse_all(&s.lan(), host, QUEUE)
        .unwrap()
        .into_iter()
        .map(|item| item.res.unwrap().uri)
        .collect();
    s.check(
        "native-batch-play",
        "cli",
        "playing a native selection replaces the queue with the exact ordered occurrences",
        result.mode == SonosPlaylistTrackMode::Play
            && result.positions == [3, 2, 3]
            && result.titles.len() == 3
            && current.as_slice() == selected
            && soap::get_position_info(&s.lan(), host).unwrap().track == 1
            && soap::get_transport_info(&s.lan(), host).unwrap().state == TransportState::Playing
            && fsonos_proto::play_mode::get_play_mode(&s.lan(), host).unwrap()
                == fsonos_types::PlayMode::Normal,
        &played.stdout,
    );
}

fn manage_saved_playlist(s: &mut Scenario, route: &str, room: &str) {
    let host = s.ip(room);
    let queue = browse_all(&s.lan(), host, QUEUE).unwrap();
    let playing = soap::get_position_info(&s.lan(), host).unwrap();
    let transport = soap::get_transport_info(&s.lan(), host).unwrap();
    let read = call(
        s,
        route,
        "native-manage-read",
        &["playlist-contents", room, "SQ:8"],
    );
    assert!(read.ok(), "{read:?}");
    let before: SonosPlaylistContentsDto = serde_json::from_str(&read.stdout).unwrap();
    let renamed = call(
        s,
        route,
        "native-rename",
        &[
            "playlist-rename",
            room,
            "SQ:8",
            "Café, A & B",
            "--expected-revision",
            &before.revision,
        ],
    );
    assert!(renamed.ok(), "{renamed:?}");
    let result: ManagedSonosPlaylistDto = serde_json::from_str(&renamed.stdout).unwrap();
    assert_eq!(result.operation, SonosPlaylistOperation::Rename);
    assert!(result.changed && result.logged);
    assert_eq!(result.playlist.id, "SQ:8");
    assert_eq!(result.playlist.title, "Café, A & B");

    let stale = call(
        s,
        route,
        "native-remove-stale",
        &[
            "playlist-remove",
            room,
            "SQ:8",
            "--expected-revision",
            &before.revision,
        ],
    );
    assert!(!stale.ok(), "{stale:?}");
    let read = call(
        s,
        route,
        "native-renamed-read",
        &["playlist-contents", room, "SQ:8"],
    );
    assert!(read.ok(), "{read:?}");
    let after: SonosPlaylistContentsDto = serde_json::from_str(&read.stdout).unwrap();
    assert_eq!(before.items, after.items);
    assert_ne!(before.revision, after.revision);
    let unchanged = call(
        s,
        route,
        "native-rename-no-op",
        &[
            "playlist-rename",
            room,
            "SQ:8",
            "Café, A & B",
            "--expected-revision",
            &after.revision,
        ],
    );
    assert!(unchanged.ok(), "{unchanged:?}");
    let no_op: ManagedSonosPlaylistDto = serde_json::from_str(&unchanged.stdout).unwrap();
    assert!(!no_op.changed);
    let removed = call(
        s,
        route,
        "native-remove",
        &[
            "playlist-remove",
            room,
            "SQ:8",
            "--expected-revision",
            &after.revision,
        ],
    );
    assert!(removed.ok(), "{removed:?}");
    let result: ManagedSonosPlaylistDto = serde_json::from_str(&removed.stdout).unwrap();
    assert_eq!(result.operation, SonosPlaylistOperation::Remove);
    assert!(result.changed && result.logged);
    assert_eq!(result.playlist, after.playlist);
    let catalog = call(s, route, "native-removed-catalog", &["playlists", room]);
    assert!(catalog.ok(), "{catalog:?}");
    let entries: Vec<SonosPlaylistDto> = serde_json::from_str(&catalog.stdout).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(!entries.iter().any(|entry| entry.id == "SQ:8"));
    s.check(
        "native-manage",
        "cli",
        "rename and remove leave queue and playback unchanged",
        browse_all(&s.lan(), host, QUEUE).unwrap() == queue
            && soap::get_position_info(&s.lan(), host).unwrap() == playing
            && soap::get_transport_info(&s.lan(), host).unwrap() == transport,
        &removed.stdout,
    );
}

fn select_native_track(s: &mut Scenario, route: &str, room: &str) {
    let host = s.ip(room);
    let read = call(
        s,
        route,
        "native-track-read",
        &["playlist-contents", room, "SQ:7"],
    );
    assert!(read.ok(), "{read:?}");
    let page: SonosPlaylistContentsDto = serde_json::from_str(&read.stdout).unwrap();
    let original = browse_all(&s.lan(), host, QUEUE).unwrap();
    let before = soap::get_position_info(&s.lan(), host).unwrap();
    for (mode, expected) in [("next", 2), ("append", original.len() as u32 + 1)] {
        let added = call(
            s,
            route,
            "native-track-queue",
            &[
                "playlist-track",
                room,
                &page.playlist.id,
                "3",
                "--expected-revision",
                &page.revision,
                "--mode",
                mode,
            ],
        );
        assert!(added.ok(), "{added:?}");
        let result: SonosPlaylistTrackDto = serde_json::from_str(&added.stdout).unwrap();
        let current = browse_all(&s.lan(), host, QUEUE).unwrap();
        s.check(
            "native-track-queue",
            "cli",
            "one exact saved occurrence is queued silently",
            result.position == 3
                && result.first == Some(expected)
                && result.count == Some(1)
                && current.len() == original.len() + 1
                && current[expected as usize - 1]
                    .res
                    .as_ref()
                    .map(|resource| &resource.uri)
                    == page.items[2].uri.as_ref()
                && soap::get_position_info(&s.lan(), host).unwrap() == before,
            &added.stdout,
        );
        let undone = call(s, route, "native-track-undo", &["undo"]);
        assert!(undone.ok(), "{undone:?}");
        assert_eq!(browse_all(&s.lan(), host, QUEUE).unwrap(), original);
    }
    let stale = call(
        s,
        route,
        "native-track-stale",
        &[
            "playlist-track",
            room,
            &page.playlist.id,
            "3",
            "--expected-revision",
            "obsolete",
        ],
    );
    assert!(!stale.ok(), "{stale:?}");
    assert_eq!(soap::get_position_info(&s.lan(), host).unwrap(), before);
    let played = call(
        s,
        route,
        "native-track-play",
        &[
            "playlist-track",
            room,
            &page.playlist.id,
            "3",
            "--expected-revision",
            &page.revision,
        ],
    );
    assert!(played.ok(), "{played:?}");
    let result: SonosPlaylistTrackDto = serde_json::from_str(&played.stdout).unwrap();
    s.check(
        "native-track-play",
        "cli",
        "single-track play retains the queue and uses its native resource",
        result.mode == SonosPlaylistTrackMode::Play
            && result.position == 3
            && result.playlist == page.playlist.id
            && result.count.is_none()
            && soap::get_media_info(&s.lan(), host).unwrap().uri
                == *page.items[2].uri.as_ref().unwrap()
            && soap::get_transport_info(&s.lan(), host).unwrap().state == TransportState::Playing
            && browse_all(&s.lan(), host, QUEUE).unwrap() == original,
        &played.stdout,
    );
}

fn inspect_saved_contents(
    s: &mut Scenario,
    route: &str,
    room: &str,
    selected: &[DidlObject],
    playing: &str,
) {
    let host = s.ip(room);
    let first = call(
        s,
        route,
        "native-contents",
        &["playlist-contents", room, "SQ:7", "--limit", "2"],
    );
    assert!(first.ok(), "{first:?}");
    let page: SonosPlaylistContentsDto = serde_json::from_str(&first.stdout).unwrap();
    assert_eq!(page.playlist.id, "SQ:7");
    assert_eq!(page.total, 3);
    assert_eq!(page.next_offset, Some(2));
    assert_eq!(page.items.len(), 2);
    search_saved_contents(s, route, room, &page);
    let continuation = call(
        s,
        route,
        "native-contents-next",
        &[
            "playlist-contents",
            room,
            &page.playlist.id,
            "--limit",
            "2",
            "--offset",
            "2",
            "--expected-revision",
            &page.revision,
        ],
    );
    assert!(continuation.ok(), "{continuation:?}");
    let last: SonosPlaylistContentsDto = serde_json::from_str(&continuation.stdout).unwrap();
    s.check(
        "native-contents",
        "cli",
        "saved contents retain duplicates and leave current music untouched",
        last.revision == page.revision
            && last.items.len() == 1
            && last.items[0].position == 3
            && last.items[0].uri == page.items[0].uri
            && last.next_offset.is_none()
            && browse_all(&s.lan(), host, QUEUE).unwrap() == selected
            && soap::get_position_info(&s.lan(), host).unwrap().uri == playing
            && soap::get_transport_info(&s.lan(), host).unwrap().state == TransportState::Playing,
        format!("{} {}", first.stdout, continuation.stdout),
    );
    let stale = call(
        s,
        route,
        "native-contents-stale",
        &[
            "playlist-contents",
            room,
            &page.playlist.id,
            "--offset",
            "2",
            "--expected-revision",
            "stale",
        ],
    );
    s.check(
        "native-contents-stale",
        "cli",
        "stale saved playlist continuations are refused",
        !stale.ok()
            && (stale.stdout.contains("QUEUE_CHANGED") || stale.stderr.contains("QUEUE_CHANGED")),
        format!("{} {}", stale.stdout, stale.stderr),
    );
}

fn search_saved_contents(
    s: &mut Scenario,
    route: &str,
    room: &str,
    page: &SonosPlaylistContentsDto,
) {
    let query = &page.items[0].title;
    let first = call(
        s,
        route,
        "native-search-first",
        &[
            "playlist-search",
            room,
            &page.playlist.title,
            query,
            "--limit",
            "1",
        ],
    );
    assert!(first.ok(), "{first:?}");
    let found: SonosPlaylistSearchDto = serde_json::from_str(&first.stdout).unwrap();
    assert_eq!(found.revision, page.revision);
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].position, 1);
    let offset = found
        .next_offset
        .expect("the repeated track occurs later")
        .to_string();
    let next = call(
        s,
        route,
        "native-search-next",
        &[
            "playlist-search",
            room,
            &page.playlist.id,
            query,
            "--offset",
            &offset,
            "--expected-revision",
            &found.revision,
        ],
    );
    assert!(next.ok(), "{next:?}");
    let rest: SonosPlaylistSearchDto = serde_json::from_str(&next.stdout).unwrap();
    assert_eq!(rest.revision, found.revision);
    assert!(rest.complete && rest.next_offset.is_none());
    assert!(
        rest.items
            .iter()
            .any(|item| item.position == 3 && item.uri == found.items[0].uri)
    );
}

fn save_and_recall(
    s: &mut Scenario,
    route: &str,
    room: &str,
    generation: &str,
    selected: &[DidlObject],
) {
    let host = s.ip(room);
    let title = format!("Saved from CLI {generation}");
    let before_save = soap::get_position_info(&s.lan(), host).unwrap();
    let save = call(s, route, "native-save", &["playlist-save", room, &title]);
    assert!(save.ok(), "{save:?}");
    let saved: SavedSonosPlaylistDto = serde_json::from_str(&save.stdout).unwrap();
    s.check(
        "native-save",
        "cli",
        "saving confirms a new native playlist without interrupting the playing queue",
        saved.logged
            && saved.playlist.id == "SQ:8"
            && saved.playlist.title == title
            && browse_all(&s.lan(), host, QUEUE).unwrap() == selected
            && soap::get_position_info(&s.lan(), host).unwrap() == before_save,
        &save.stdout,
    );
    let catalog = call(s, route, "native-saved-catalog", &["playlists", room]);
    assert!(catalog.ok(), "{catalog:?}");
    let listed: Vec<SonosPlaylistDto> = serde_json::from_str(&catalog.stdout).unwrap();
    assert!(listed.contains(&saved.playlist));

    let replace = call(
        s,
        route,
        "native-replace",
        &["play", room, "--playlist", "SQ:7"],
    );
    assert!(replace.ok(), "{replace:?}");
    let recall = call(
        s,
        route,
        "native-recall-saved",
        &["play", room, "--playlist", &saved.playlist.id],
    );
    s.check(
        "native-recall-saved",
        "cli",
        "the newly saved playlist replays its original ordered queue",
        recall.ok() && browse_all(&s.lan(), host, QUEUE).unwrap() == selected,
        format!("{} {}", recall.stdout, recall.stderr),
    );
}

#[test]
fn native_playlists_work_directly_on_both_sonos_generations() {
    let mut s = setup("sonos-playlists-direct");
    exercise(&mut s, "--direct");
    s.finish();
}

#[test]
fn native_playlists_use_the_daemons_http_catalog_control_and_action_log() {
    let mut s = setup("sonos-playlists-daemon");
    let mut daemon = s.spawn("serve", &["serve", "--http", "127.0.0.1:0"]);
    assert!(
        daemon
            .wait_line("fsonos serve: live", Duration::from_secs(20))
            .is_some()
    );
    exercise(&mut s, "--daemon");
    let log = call(&mut s, "--daemon", "native-log", &["log", "--limit", "100"]);
    s.check(
        "native-log",
        "cli",
        "the daemon records native playlist commands",
        log.ok()
            && log.stdout.contains("Sonos playlist")
            && log.stdout.contains("save_sonos_playlist")
            && log.stdout.contains("append_sonos_playlist_tracks"),
        format!("{} {}", log.stdout, log.stderr),
    );
    drop(daemon);
    s.finish();
}
