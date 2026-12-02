//! Archive reads stay useful offline and release the shared store between
//! batches, without changing the recording-order continuation cursor.

use super::testing::{households, surface};
use super::*;
use fsonos_core::store::{MemStore, PlayName};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

const WAIT: Duration = Duration::from_secs(5);

fn recorded() -> MemStore {
    let mut store = MemStore::default();
    for (zone, uri, at) in [
        ("RINCON_DEN", "fixture:first", 10),
        ("RINCON_KIT2", "fixture:second", 20),
    ] {
        store.record_play(zone, uri, at).unwrap();
    }
    store
        .name_play(
            &PlayName {
                source_uri: "fixture:first".into(),
                title: "An earlier recording".into(),
                artist: Some("An artist".into()),
            },
            10,
        )
        .unwrap();
    store
}

fn offline(store: MemStore) -> (Surface, Arc<AtomicUsize>) {
    let (surface, _) = surface("", Vec::new());
    let mut surface = surface.with_action_log(Box::new(store), "test");
    let surveys = Arc::new(AtomicUsize::new(0));
    let attempted = Arc::clone(&surveys);
    surface.survey = Box::new(move |_| {
        attempted.fetch_add(1, Ordering::SeqCst);
        Err(Failure::new(
            ErrorCode::Internal,
            "the speakers are offline",
        ))
    });
    (surface, surveys)
}

#[test]
fn unscoped_history_does_not_discover_speakers_to_name_recordings() {
    let (surface, surveys) = offline(recorded());
    let recent = surface.recent_plays(&Client::Cli, None, 10).unwrap();
    let archive = surface.history_page(&Client::Cli, None, None, 10).unwrap();
    let found = surface
        .search_history_page(&Client::Cli, None, Some("EARLIER"), None, 10)
        .unwrap();
    assert_eq!(recent, archive.items);
    assert_eq!(recent.len(), 2);
    assert!(recent.iter().all(|play| play.room.is_none()));
    assert_eq!(found.items, [recent[1].clone()]);
    assert_eq!(
        found.items[0].title.as_deref(),
        Some("An earlier recording")
    );
    assert_eq!(surveys.load(Ordering::SeqCst), 0);

    // Scoped history still needs the current coordinator; losing that lookup
    // must not silently turn a room filter into the whole archive.
    assert!(
        surface
            .history_page(&Client::Cli, Some("Den"), None, 10)
            .is_err()
    );
    assert_eq!(surveys.load(Ordering::SeqCst), 1);
}

#[test]
fn unscoped_history_uses_expired_cached_names_without_a_refresh() {
    let (surface, surveys) = offline(recorded());
    *surface.cache.lock().unwrap() = Some((Instant::now() - Duration::from_hours(1), households()));
    let page = surface.history_page(&Client::Cli, None, None, 10).unwrap();
    assert_eq!(page.items[0].room.as_deref(), Some("Kitchen"));
    assert_eq!(page.items[1].room.as_deref(), Some("Den"));
    assert_eq!(surveys.load(Ordering::SeqCst), 0);
}

#[test]
fn unscoped_history_does_not_wait_behind_an_in_flight_survey() {
    let (surface, surveys) = offline(recorded());
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::scope(|threads| {
        // A survey owns this mutex while it talks to speakers.
        let surveying = surface.cache.lock().unwrap();
        let reader = threads.spawn(|| {
            let _ = send.send(surface.history_page(&Client::Cli, None, None, 10));
        });
        let answer = receive.recv_timeout(WAIT);
        drop(surveying);
        reader.join().unwrap();
        let page = answer
            .expect("local history must answer while speaker discovery is blocked")
            .unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.items.iter().all(|play| play.room.is_none()));
    });
    assert_eq!(surveys.load(Ordering::SeqCst), 0);
}

#[test]
fn scoped_history_resolves_a_group_members_current_coordinator() {
    let (surface, _) = surface("", households());
    let surface = surface.with_action_log(Box::new(recorded()), "test");
    let page = surface
        .search_history_page(&Client::Cli, Some("Kitchen@S1"), Some("earlier"), None, 10)
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].room.as_deref(), Some("Den"));
    assert_eq!(page.items[0].source_uri, "fixture:first");
}

#[test]
fn archive_search_keeps_sparse_occurrences_and_continues_before_new_insertions() {
    let mut store = MemStore::default();
    for id in 1..=1200 {
        let uri = if [9, 333, 1001].contains(&id) {
            "fixture:match"
        } else {
            "fixture:other"
        };
        // Wall-clock order disagrees with recording order.
        store.record_play("RINCON_DEN", uri, 1200 - id).unwrap();
    }
    let (surface, surveys) = offline(store);
    let first = surface
        .search_history_page(&Client::Cli, None, Some("MATCH"), None, 1)
        .unwrap();
    assert_eq!(first.items[0].played_at, 199);
    assert_eq!(first.next_before.as_deref(), Some("1001"));
    surface
        .with_store(|store| store.record_play("RINCON_DEN", "fixture:match", -100))
        .unwrap();
    let continuation = surface
        .search_history_page(&Client::Cli, None, Some("match"), Some(1001), 2)
        .unwrap();
    assert_eq!(
        continuation
            .items
            .iter()
            .map(|play| play.played_at)
            .collect::<Vec<_>>(),
        [867, 1191],
    );
    assert!(continuation.next_before.is_none());
    assert_eq!(surveys.load(Ordering::SeqCst), 0);
}

#[test]
fn processing_a_history_batch_allows_an_action_and_a_new_play_to_be_recorded() {
    let (surface, _) = offline(recorded());
    let (entered, waiting) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let (written, completed) = mpsc::sync_channel(1);
    std::thread::scope(|threads| {
        let reading = &surface;
        let reader = threads.spawn(move || {
            reading.with_read_store(|store| {
                let first = store.play_history_page(None, None, 1)?;
                entered.send(()).unwrap();
                // Stand in for filtering an already-read batch. No store call
                // is running here, so a writer must not wait for this work.
                resume.recv().unwrap();
                crate::reads::search_play_history(store, None, "fixture:", Some(first[0].0), 10)
            })
        });
        waiting.recv_timeout(WAIT).unwrap();
        let writer = threads.spawn(|| {
            let result = surface.with_store(|store| {
                store.record_action(&Action {
                    at: 30,
                    client: "cli".into(),
                    surface: "test".into(),
                    intent: "synthetic action".into(),
                    decision: "allow".into(),
                    result: "recorded".into(),
                    before_state: None,
                    undo_of: None,
                })?;
                store.record_play("RINCON_DEN", "fixture:new", 30)
            });
            let _ = written.send(result);
        });
        let write = completed.recv_timeout(WAIT);
        // Release the reader even if a lock regression made the writer wait.
        release.send(()).unwrap();
        let history = reader.join().unwrap().unwrap().unwrap();
        writer.join().unwrap();
        write
            .expect("action logging and listening evidence must progress between history reads")
            .unwrap();
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].1.source_uri, "fixture:first");
    });
    assert_eq!(
        surface
            .recent_actions(&Client::Cli, &ActionFilter::default())
            .unwrap()
            .len(),
        1,
    );
    assert_eq!(
        surface.recent_plays(&Client::Cli, None, 10).unwrap()[0].source_uri,
        "fixture:new",
    );
}
