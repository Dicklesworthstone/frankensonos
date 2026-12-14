//! Recent listening must survive delayed readers and account changes atomically.

use fsonos_core::store::{
    LibraryEntry, LibraryOrigin, MemStore, SpotifyAvailability, SpotifyLibraryOwner,
    SpotifyRecentPublication, SqliteStore, Store,
};
use fsonos_types::Track;

fn play(track: &str, at: i64) -> (String, i64) {
    (format!("spotify:track:{track}"), at)
}

fn exercise(store: &mut dyn Store) {
    let (owner, _) = store
        .adopt_spotify_library_owner("listening-test-owner")
        .unwrap();
    let revision = store.library_catalog_revision().unwrap();
    store
        .record_play("local-room", "spotify:track:Local", 50)
        .unwrap();
    assert!(
        store
            .merge_spotify_heard(&owner, &[play("A", 200), play("B", 100)])
            .unwrap()
    );
    assert!(
        store
            .merge_spotify_heard(&owner, &[play("A", 150), play("C", 300)])
            .unwrap()
    );
    // A full library read which began earlier must not replace fresher evidence.
    assert!(
        store
            .publish_spotify_library(&owner, &[], None, &[], Some(&[play("A", 120)]))
            .unwrap()
    );
    assert!(
        store
            .publish_spotify_library(&owner, &[], None, &[], Some(&[]))
            .unwrap()
    );
    assert_eq!(
        store.spotify_heard().unwrap(),
        [play("B", 100), play("A", 200), play("C", 300)]
    );
    assert_eq!(store.library_catalog_revision().unwrap(), revision);
    assert_eq!(store.recent_plays(Some("local-room"), 10).unwrap().len(), 1);

    let (other, _) = store
        .adopt_spotify_library_owner("other-listening-owner")
        .unwrap();
    assert!(store.spotify_heard().unwrap().is_empty());
    assert!(
        !store
            .merge_spotify_heard(&owner, &[play("Leaked", 500)])
            .unwrap()
    );
    assert!(
        store
            .merge_spotify_heard(&other, &[play("Other", 600)])
            .unwrap()
    );
    let (returning, _) = store.adopt_spotify_library_owner(&owner.owner_id).unwrap();
    assert_ne!(owner.generation, returning.generation);
    assert!(
        !store
            .merge_spotify_heard(&owner, &[play("Stale", 700)])
            .unwrap()
    );
    assert!(store.spotify_heard().unwrap().is_empty());
    assert!(
        store
            .merge_spotify_heard(&returning, &[play("Current", 800)])
            .unwrap()
    );
}

#[test]
fn memory_merges_monotonically_and_fences_account_adoption() {
    exercise(&mut MemStore::default());
}

#[test]
fn sqlite_merges_and_retains_listening_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recent-listening.db");
    let mut store = SqliteStore::open(&path).unwrap();
    exercise(&mut store);
    store.close().unwrap();
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.spotify_heard().unwrap(), [play("Current", 800)]);
    reopened.close().unwrap();
}

#[test]
fn concurrent_sqlite_readers_cannot_erase_newer_plays_or_publish_old_accounts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recent-listening-race.db");
    let mut first = SqliteStore::open(&path).unwrap();
    let mut second = SqliteStore::open(&path).unwrap();
    let (owner, _) = first.adopt_spotify_library_owner("first-listener").unwrap();
    assert!(
        first
            .merge_spotify_heard(&owner, &[play("A", 100)])
            .unwrap()
    );
    assert!(
        second
            .merge_spotify_heard(&owner, &[play("A", 300), play("B", 200)])
            .unwrap()
    );
    assert!(
        first
            .publish_spotify_library(&owner, &[], None, &[], Some(&[play("A", 150)]))
            .unwrap()
    );
    assert_eq!(
        first.spotify_heard().unwrap(),
        [play("B", 200), play("A", 300)]
    );
    second
        .adopt_spotify_library_owner("second-listener")
        .unwrap();
    let (returned, _) = second
        .adopt_spotify_library_owner("first-listener")
        .unwrap();
    assert!(
        !first
            .merge_spotify_heard(&owner, &[play("Stale", 999)])
            .unwrap()
    );
    assert!(
        first
            .merge_spotify_heard(&returned, &[play("Fresh", 1_000)])
            .unwrap()
    );
    assert_eq!(second.spotify_heard().unwrap(), [play("Fresh", 1_000)]);
    first.close().unwrap();
    second.close().unwrap();
}

#[test]
fn an_unadopted_store_cannot_accept_a_fabricated_owner() {
    let mut store = MemStore::default();
    let owner = SpotifyLibraryOwner {
        owner_id: "unknown-owner".into(),
        generation: 1,
    };
    assert!(
        !store
            .merge_spotify_heard(&owner, &[play("Unowned", 10)])
            .unwrap()
    );
    assert!(store.spotify_heard().unwrap().is_empty());
}

fn candidate(name: &str) -> LibraryEntry {
    LibraryEntry {
        track: Track {
            source_uri: format!("spotify:track:{name}"),
            title: name.into(),
            artist: Some("Recent performer".into()),
            album: Some("Recent album".into()),
            uri: None,
            duration_secs: Some(180),
        },
        origin: LibraryOrigin::Taste,
        candidate: Some(true),
        taste_weight: Some(1_030),
        ..LibraryEntry::default()
    }
}

fn recent(
    store: &dyn Store,
    entries: Vec<LibraryEntry>,
    unavailable: Vec<String>,
    plays: Vec<(String, i64)>,
) -> SpotifyRecentPublication {
    SpotifyRecentPublication {
        expected_revision: store.library_catalog_revision().unwrap().unwrap(),
        entries,
        unavailable,
        plays,
    }
}

fn exercise_candidate_publication(store: &mut dyn Store) {
    let (owner, _) = store
        .adopt_spotify_library_owner("recent-candidate-owner")
        .unwrap();
    let mut saved = candidate("Saved");
    saved.origin = LibraryOrigin::Both;
    saved.taste_weight = Some(1_500);
    saved.track.title = "Authoritative saved title".into();
    saved.genres = vec!["jazz".into()];
    store
        .upsert_library(&[
            saved.clone(),
            candidate("Retire"),
            candidate("Denied"),
            candidate("Other"),
        ])
        .unwrap();
    let denial = recent(
        store,
        vec![],
        vec![play("Denied", 10).0],
        vec![play("Denied", 10)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &denial).unwrap(),
        Some(true)
    );
    let mut publication = recent(
        store,
        vec![candidate("New"), candidate("Saved"), candidate("Denied")],
        vec![play("Retire", 200).0],
        vec![
            play("New", 200),
            play("Saved", 200),
            play("Denied", 200),
            play("Retire", 200),
        ],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &publication).unwrap(),
        Some(true)
    );
    let rows = store.library().unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row.track.source_uri == saved.track.source_uri),
        Some(&saved)
    );
    assert_eq!(
        rows.iter()
            .find(|row| row.track.source_uri == play("New", 0).0),
        Some(&candidate("New"))
    );
    assert!(
        rows.iter()
            .find(|row| row.track.source_uri == play("Other", 0).0)
            .unwrap()
            .is_candidate()
    );
    for name in ["Denied", "Retire"] {
        assert!(
            !rows
                .iter()
                .find(|row| row.track.source_uri == play(name, 0).0)
                .unwrap()
                .is_candidate()
        );
        assert!(
            store
                .spotify_unavailable_tracks()
                .unwrap()
                .contains(&play(name, 0).0)
        );
    }
    let revision = store.library_catalog_revision().unwrap();
    let recent_revision = store.spotify_recent_revision().unwrap();
    publication.expected_revision = revision.unwrap();
    publication.plays[0].1 = 300;
    assert_eq!(
        store.publish_spotify_recent(&owner, &publication).unwrap(),
        Some(false)
    );
    assert_eq!(store.library_catalog_revision().unwrap(), revision);
    assert_eq!(store.spotify_recent_revision().unwrap(), recent_revision);
    assert!(store.spotify_heard().unwrap().contains(&play("New", 300)));

    // A delayed window cannot publish any projection over a newer catalog.
    let stale = recent(
        store,
        vec![candidate("Stale")],
        vec![],
        vec![play("Stale", 400)],
    );
    store.upsert_library(&[candidate("Competing")]).unwrap();
    let heard = store.spotify_heard().unwrap();
    let library = store.library().unwrap();
    assert_eq!(store.publish_spotify_recent(&owner, &stale).unwrap(), None);
    assert_eq!(store.library().unwrap(), library);
    assert_eq!(store.spotify_heard().unwrap(), heard);

    // Validate the whole batch before even its usable first row can publish.
    let invalid = recent(
        store,
        vec![candidate("Invalid")],
        vec![play("Unheard", 0).0],
        vec![play("Invalid", 400)],
    );
    assert!(store.publish_spotify_recent(&owner, &invalid).is_err());
    assert_eq!(store.library().unwrap(), library);
    assert_eq!(store.spotify_heard().unwrap(), heard);

    store
        .adopt_spotify_library_owner("another-listener")
        .unwrap();
    let returning = store
        .adopt_spotify_library_owner(&owner.owner_id)
        .unwrap()
        .0;
    let stale_owner = recent(
        store,
        vec![candidate("OldOwner")],
        vec![],
        vec![play("OldOwner", 500)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &stale_owner).unwrap(),
        None
    );
    assert!(store.spotify_heard().unwrap().is_empty());
    assert_eq!(
        store
            .publish_spotify_recent(&returning, &stale_owner)
            .unwrap(),
        Some(true)
    );
}

fn exercise_delayed_full_publication(store: &mut dyn Store) {
    let owner = store
        .adopt_spotify_library_owner("full-race-owner")
        .unwrap()
        .0;
    assert!(
        store
            .save_spotify_library_progress(&owner.owner_id, Some(&owner), None, "prepared")
            .unwrap()
    );
    let before_recent = store.spotify_recent_revision().unwrap();
    let publication = recent(
        store,
        vec![candidate("New")],
        vec![],
        vec![play("New", 100)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &publication).unwrap(),
        Some(true)
    );
    let mut stale_row = candidate("New");
    stale_row.candidate = Some(false);
    assert!(
        !store
            .publish_spotify_library_from_progress(
                &owner,
                "prepared",
                &[stale_row],
                None,
                &[],
                Some(&[]),
                None,
                None,
                Some(&SpotifyAvailability {
                    expected_recent_revision: before_recent,
                    ..SpotifyAvailability::default()
                }),
            )
            .unwrap()
    );
    assert!(store.library().unwrap()[0].is_candidate());
    assert_eq!(store.spotify_heard().unwrap(), [play("New", 100)]);
    assert_eq!(
        store
            .spotify_library_progress(&owner.owner_id, Some(&owner))
            .unwrap()
            .as_deref(),
        Some("prepared")
    );

    // The unchanged window advances history only and does not starve a retry.
    let after_recent = store.spotify_recent_revision().unwrap();
    let repeated = recent(
        store,
        vec![candidate("New")],
        vec![],
        vec![play("New", 150)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &repeated).unwrap(),
        Some(false)
    );
    assert!(
        store
            .publish_spotify_library_from_progress(
                &owner,
                "prepared",
                &[candidate("New")],
                None,
                &[],
                Some(&[play("New", 120)]),
                None,
                None,
                Some(&SpotifyAvailability {
                    expected_recent_revision: after_recent,
                    ..SpotifyAvailability::default()
                }),
            )
            .unwrap()
    );
    assert!(
        store
            .spotify_library_progress(&owner.owner_id, Some(&owner))
            .unwrap()
            .is_none()
    );
    assert_eq!(store.spotify_heard().unwrap(), [play("New", 150)]);

    // A renewed denial after an authoritative restoration is a new change.
    let deny = recent(
        store,
        vec![],
        vec![play("New", 0).0],
        vec![play("New", 200)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &deny).unwrap(),
        Some(true)
    );
    assert!(
        store
            .save_spotify_library_progress(&owner.owner_id, Some(&owner), None, "restored")
            .unwrap()
    );
    assert!(
        store
            .publish_spotify_library_from_progress(
                &owner,
                "restored",
                &[candidate("New")],
                None,
                &[],
                None,
                None,
                None,
                Some(&SpotifyAvailability {
                    available: vec![play("New", 0).0],
                    ..SpotifyAvailability::default()
                }),
            )
            .unwrap()
    );
    let revision = store.spotify_recent_revision().unwrap();
    let renewed = recent(
        store,
        vec![],
        vec![play("New", 0).0],
        vec![play("New", 250)],
    );
    assert_eq!(
        store.publish_spotify_recent(&owner, &renewed).unwrap(),
        Some(true)
    );
    assert!(store.spotify_recent_revision().unwrap() > revision);
    assert!(!store.library().unwrap()[0].is_candidate());
}

#[test]
fn memory_recent_candidates_preserve_saved_music_exclusions_and_publication_fences() {
    exercise_candidate_publication(&mut MemStore::default());
    exercise_delayed_full_publication(&mut MemStore::default());
}

#[test]
fn sqlite_recent_candidates_survive_reopen_and_fence_delayed_full_publications() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recent-candidates.db");
    let mut store = SqliteStore::open(&path).unwrap();
    exercise_candidate_publication(&mut store);
    let revision = store.spotify_recent_revision().unwrap();
    let library = store.library().unwrap();
    let heard = store.spotify_heard().unwrap();
    store.close().unwrap();
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.spotify_recent_revision().unwrap(), revision);
    assert_eq!(reopened.library().unwrap(), library);
    assert_eq!(reopened.spotify_heard().unwrap(), heard);
    reopened.close().unwrap();
    exercise_delayed_full_publication(&mut SqliteStore::open_in_memory().unwrap());
}

#[test]
fn independent_sqlite_connections_fence_recent_candidates_and_the_reverse_full_race() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recent-candidate-race.db");
    let mut first = SqliteStore::open(&path).unwrap();
    let mut second = SqliteStore::open(&path).unwrap();
    let owner = first
        .adopt_spotify_library_owner("concurrent-listener")
        .unwrap()
        .0;
    let stale = recent(
        &first,
        vec![candidate("OldWindow")],
        vec![],
        vec![play("OldWindow", 100)],
    );
    let revision = first.spotify_recent_revision().unwrap();
    assert!(
        first
            .save_spotify_library_progress(&owner.owner_id, Some(&owner), None, "full")
            .unwrap()
    );
    let newer = recent(
        &second,
        vec![candidate("NewWindow")],
        vec![],
        vec![play("NewWindow", 200)],
    );
    assert_eq!(
        second.publish_spotify_recent(&owner, &newer).unwrap(),
        Some(true)
    );
    assert_eq!(first.publish_spotify_recent(&owner, &stale).unwrap(), None);
    assert!(
        !first
            .publish_spotify_library_from_progress(
                &owner,
                "full",
                &[],
                None,
                &[],
                None,
                None,
                None,
                Some(&SpotifyAvailability {
                    expected_recent_revision: revision,
                    ..SpotifyAvailability::default()
                }),
            )
            .unwrap()
    );
    assert_eq!(first.library().unwrap(), [candidate("NewWindow")]);
    assert_eq!(first.spotify_heard().unwrap(), [play("NewWindow", 200)]);
    assert_eq!(
        second
            .spotify_library_progress(&owner.owner_id, Some(&owner))
            .unwrap()
            .as_deref(),
        Some("full")
    );
    first.close().unwrap();
    second.close().unwrap();
}
