//! Whole-album absence is independent of track availability and commits with
//! the saved-read receipt. Delayed album completions cannot restore retired
//! caches or erase unrelated retry deadlines.

use fsonos_core::store::{
    AlbumTrack, CachedAlbum, LibraryEntry, LibraryOrigin, MemStore, SpotifyAlbumPublication,
    SpotifyAvailability, SpotifyLibraryOwner, SqliteStore, Store,
};

const ACCOUNT: &str = "album-availability-owner";
const ALBUM: &str = "spotify:album:UnavailableAlbum";
const OTHER: &str = "spotify:album:OtherMissingAlbum";
const TRACK: &str = "spotify:track:IndependentlyLiked";
const PROOF: &str = "complete saved album observation";

fn tracks() -> Vec<AlbumTrack> {
    vec![
        AlbumTrack {
            artist_ids: Vec::new(),
            disc_number: 1,
            track_number: 1,
            source_uri: TRACK.into(),
            title: "Concerto: I. Allegro".into(),
            duration_secs: Some(180),
            explicit: Some(false),
        },
        AlbumTrack {
            artist_ids: Vec::new(),
            disc_number: 1,
            track_number: 2,
            source_uri: "spotify:track:OldCachedCompanion".into(),
            title: "Concerto: II. Andante".into(),
            duration_secs: Some(240),
            explicit: Some(false),
        },
    ]
}

fn liked() -> LibraryEntry {
    LibraryEntry {
        track: fsonos_types::Track {
            source_uri: TRACK.into(),
            title: "Concerto: I. Allegro".into(),
            artist: None,
            album: None,
            duration_secs: None,
            uri: None,
        },
        album_uri: Some(ALBUM.into()),
        origin: LibraryOrigin::LikedTrack,
        candidate: Some(true),
        ..LibraryEntry::default()
    }
}

fn stage(store: &mut dyn Store, owner: &SpotifyLibraryOwner) {
    assert!(
        store
            .save_spotify_library_progress(ACCOUNT, Some(owner), None, PROOF)
            .unwrap()
    );
}

fn absence(revision: Option<u64>) -> SpotifyAvailability {
    SpotifyAvailability {
        unavailable_albums: vec![(ALBUM.into(), 1_000)],
        expected_revision: revision,
        ..SpotifyAvailability::default()
    }
}

fn seed(store: &mut dyn Store) -> SpotifyLibraryOwner {
    let owner = store.adopt_spotify_library_owner(ACCOUNT).unwrap().0;
    store.upsert_library(&[liked()]).unwrap();
    store.save_album_tracks(ALBUM, &tracks(), 10).unwrap();
    store.save_album_misses(&[(OTHER.into(), 2_000)]).unwrap();
    stage(store, &owner);
    owner
}

fn accept_absence(store: &mut dyn Store, owner: &SpotifyLibraryOwner) -> bool {
    let evidence = absence(store.library_catalog_revision().unwrap());
    store
        .publish_spotify_library_from_progress(
            owner,
            PROOF,
            &[liked()],
            None,
            &[],
            None,
            None,
            None,
            Some(&evidence),
        )
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    album: Option<CachedAlbum>,
    misses: Vec<(String, i64)>,
    library: Vec<LibraryEntry>,
    revision: Option<u64>,
    album_revision: Option<u64>,
    proof: Option<String>,
    unavailable: std::collections::HashSet<String>,
}

fn state(store: &dyn Store, owner: &SpotifyLibraryOwner) -> State {
    State {
        album: store.album_tracks(ALBUM).unwrap(),
        misses: store.album_misses().unwrap(),
        library: store.library().unwrap(),
        revision: store.library_catalog_revision().unwrap(),
        album_revision: store.spotify_album_observation_revision(ALBUM).unwrap(),
        proof: store
            .spotify_library_progress(ACCOUNT, Some(owner))
            .unwrap(),
        unavailable: store.spotify_unavailable_tracks().unwrap(),
    }
}

fn retired_atomically(store: &mut dyn Store) {
    let owner = seed(store);
    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(accept_absence(store, &owner));
    assert_eq!(store.album_tracks(ALBUM).unwrap(), None);
    let misses = store.album_misses().unwrap();
    assert!(misses.contains(&(ALBUM.into(), 1_000)));
    assert!(misses.contains(&(OTHER.into(), 2_000)));
    assert_eq!(store.library().unwrap(), vec![liked()]);
    assert!(store.spotify_unavailable_tracks().unwrap().is_empty());
    assert_eq!(
        store.library_catalog_revision().unwrap(),
        Some(revision + 1)
    );
    assert_eq!(
        store
            .spotify_library_progress(ACCOUNT, Some(&owner))
            .unwrap(),
        None
    );
}

#[test]
fn both_backends_retire_album_expansion_without_denying_independently_liked_tracks() {
    retired_atomically(&mut MemStore::default());
    retired_atomically(&mut SqliteStore::open_in_memory().unwrap());
}

fn rejected_absence_is_atomic(store: &mut dyn Store) {
    let owner = seed(store);
    let before = state(store, &owner);
    for (proof, expected_revision) in [
        ("stale saved proof", before.revision),
        (PROOF, before.revision.map(|revision| revision + 1)),
    ] {
        let evidence = absence(expected_revision);
        assert!(
            !store
                .publish_spotify_library_from_progress(
                    &owner,
                    proof,
                    &[],
                    None,
                    &[],
                    None,
                    None,
                    None,
                    Some(&evidence),
                )
                .unwrap()
        );
        assert_eq!(state(store, &owner), before);
    }
    for (uri, retry_at) in [
        ("spotify:track:WrongKind", 1_000),
        ("spotify:album:", 1_000),
        ("spotify:album:bad/id", 1_000),
        (ALBUM, -1),
    ] {
        let mut evidence = absence(before.revision);
        // A valid earlier entry must not mutate the in-memory backend before
        // this later entry fails validation.
        evidence.unavailable_albums.push((uri.into(), retry_at));
        evidence.unavailable.push(TRACK.into());
        assert!(
            store
                .publish_spotify_library_from_progress(
                    &owner,
                    PROOF,
                    &[],
                    None,
                    &[],
                    None,
                    None,
                    None,
                    Some(&evidence),
                )
                .is_err()
        );
        assert_eq!(state(store, &owner), before);
    }
    assert!(
        store
            .publish_spotify_library_from_progress(
                &owner,
                PROOF,
                &[],
                None,
                &[],
                None,
                None,
                None,
                Some(&absence(None)),
            )
            .is_err(),
        "album absence requires the catalog receipt captured before observation"
    );
    assert_eq!(state(store, &owner), before);

    // The reverse race matters too: a delayed saved absence cannot erase a
    // newer independently completed album, even while its saved proof remains.
    let old_absence = absence(before.revision);
    assert!(
        store
            .publish_spotify_album(Some(&owner), before.revision.unwrap(), &publication(None))
            .unwrap()
    );
    let fresh_album = state(store, &owner);
    assert!(
        !store
            .publish_spotify_library_from_progress(
                &owner,
                PROOF,
                &[],
                None,
                &[],
                None,
                None,
                None,
                Some(&old_absence),
            )
            .unwrap()
    );
    assert_eq!(state(store, &owner), fresh_album);
    assert!(accept_absence(store, &owner));
}

#[test]
fn both_backends_validate_album_absence_before_mutation_and_fence_the_saved_read() {
    rejected_absence_is_atomic(&mut MemStore::default());
    rejected_absence_is_atomic(&mut SqliteStore::open_in_memory().unwrap());
}

fn publication(retry_at: Option<i64>) -> SpotifyAlbumPublication {
    SpotifyAlbumPublication {
        album_uri: ALBUM.into(),
        tracks: if retry_at.is_some() {
            Vec::new()
        } else {
            tracks()
        },
        fetched_at: 20,
        retry_at,
    }
}

fn delayed_completion_cannot_restore_absence(store: &mut dyn Store) {
    let owner = seed(store);
    let old_revision = store.library_catalog_revision().unwrap().unwrap();
    let old_complete = publication(None);
    assert!(accept_absence(store, &owner));
    let retired = state(store, &owner);
    assert!(
        !store
            .publish_spotify_album(Some(&owner), old_revision, &old_complete)
            .unwrap()
    );
    // A delayed negative result cannot replace the newer retry deadline.
    assert!(
        !store
            .publish_spotify_album(Some(&owner), old_revision, &publication(Some(5_000)))
            .unwrap()
    );
    assert_eq!(state(store, &owner), retired);

    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &old_complete)
            .unwrap()
    );
    assert_eq!(store.album_tracks(ALBUM).unwrap().unwrap().tracks, tracks());
    assert_eq!(store.album_misses().unwrap(), vec![(OTHER.into(), 2_000)]);
    assert_eq!(store.library().unwrap(), vec![liked()]);
    assert!(store.spotify_unavailable_tracks().unwrap().is_empty());
    assert_eq!(
        store.library_catalog_revision().unwrap(),
        Some(revision + 1)
    );
    let recovered = state(store, &owner);
    assert!(
        !store
            .publish_spotify_album(Some(&owner), revision, &publication(Some(5_000)))
            .unwrap(),
        "a delayed negative observation cannot erase the recovered list"
    );
    assert_eq!(state(store, &owner), recovered);
}

#[test]
fn both_backends_fence_delayed_completion_and_recover_only_from_current_evidence() {
    delayed_completion_cannot_restore_absence(&mut MemStore::default());
    delayed_completion_cannot_restore_absence(&mut SqliteStore::open_in_memory().unwrap());
}

fn album_ownership_and_input_fences(store: &mut dyn Store) {
    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(
        store
            .publish_spotify_album(None, revision, &publication(None))
            .unwrap(),
        "standalone unowned expansion remains supported"
    );
    let unowned_revision = store.library_catalog_revision().unwrap().unwrap();
    let owner = store.adopt_spotify_library_owner(ACCOUNT).unwrap().0;
    let before = state(store, &owner);
    assert!(
        !store
            .publish_spotify_album(None, unowned_revision, &publication(Some(1_000)))
            .unwrap()
    );
    let revision = store.library_catalog_revision().unwrap().unwrap();
    let mut contradictory = publication(None);
    contradictory.retry_at = Some(1_000);
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &contradictory)
            .is_err()
    );
    contradictory.tracks.clear();
    contradictory.retry_at = None;
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &contradictory)
            .is_err(),
        "an empty observation must carry its explicit retry deadline"
    );
    assert_eq!(state(store, &owner), before);

    store.adopt_spotify_library_owner("other-account").unwrap();
    let returned = store.adopt_spotify_library_owner(ACCOUNT).unwrap().0;
    let before = state(store, &returned);
    assert!(
        !store
            .publish_spotify_album(Some(&owner), before.revision.unwrap(), &publication(None))
            .unwrap(),
        "a current revision cannot authorize an old adoption"
    );
    assert_eq!(state(store, &returned), before);
}

#[test]
fn both_backends_bind_album_publication_to_owned_and_unowned_receipts() {
    album_ownership_and_input_fences(&mut MemStore::default());
    album_ownership_and_input_fences(&mut SqliteStore::open_in_memory().unwrap());
}

#[test]
fn sqlite_album_absence_fences_other_connections_and_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("album-availability.db");
    let mut delayed = SqliteStore::open(&file).unwrap();
    let owner = seed(&mut delayed);
    let revision = delayed.library_catalog_revision().unwrap().unwrap();
    let mut current = SqliteStore::open(&file).unwrap();
    assert!(accept_absence(&mut current, &owner));
    assert!(
        !delayed
            .publish_spotify_album(Some(&owner), revision, &publication(None))
            .unwrap()
    );
    let before = state(&current, &owner);
    delayed.close().unwrap();
    current.close().unwrap();
    let reopened = SqliteStore::open(&file).unwrap();
    assert_eq!(state(&reopened, &owner), before);
    reopened.close().unwrap();
}

#[test]
fn sqlite_failed_saved_publication_restores_album_cache_misses_and_private_proof() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("album-saved-rollback.db");
    let mut store = SqliteStore::open(&file).unwrap();
    let owner = seed(&mut store);
    let before = state(&store, &owner);
    let raw = fsqlite::AsyncConnection::open_sync(file.to_string_lossy()).unwrap();
    // This failure occurs after the album cache and miss writes.
    raw.execute_sync("DROP TABLE spotify_heard").unwrap();
    let evidence = absence(before.revision);
    assert!(
        store
            .publish_spotify_library_from_progress(
                &owner,
                PROOF,
                &[liked()],
                None,
                &[],
                Some(&[]),
                None,
                None,
                Some(&evidence),
            )
            .is_err()
    );
    assert_eq!(state(&store, &owner), before);
}

#[test]
fn sqlite_failed_album_publication_rolls_back_the_track_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("album-publication-rollback.db");
    let mut store = SqliteStore::open(&file).unwrap();
    let owner = seed(&mut store);
    let before = store.album_tracks(ALBUM).unwrap();
    let revision = store.library_catalog_revision().unwrap().unwrap();
    let raw = fsqlite::AsyncConnection::open_sync(file.to_string_lossy()).unwrap();
    raw.execute_sync("DROP TABLE album_misses").unwrap();
    let mut incoming = publication(None);
    incoming.tracks.truncate(1);
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &incoming)
            .is_err()
    );
    assert_eq!(store.album_tracks(ALBUM).unwrap(), before);
    assert_eq!(store.library_catalog_revision().unwrap(), Some(revision));
}

fn repeated_absence_supersedes_in_flight_completion(store: &mut dyn Store) {
    let owner = seed(store);
    assert!(accept_absence(store, &owner));
    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &publication(Some(1_000)))
            .unwrap()
    );
    assert_eq!(
        store.library_catalog_revision().unwrap(),
        Some(revision + 1)
    );
    assert!(
        !store
            .publish_spotify_album(Some(&owner), revision, &publication(None))
            .unwrap(),
        "the repeated identical miss is newer than the in-flight positive"
    );

    let revision = store.library_catalog_revision().unwrap().unwrap();
    stage(store, &owner);
    assert!(
        store
            .publish_spotify_library_from_progress(
                &owner,
                PROOF,
                &[],
                None,
                &[],
                None,
                None,
                None,
                Some(&absence(Some(revision))),
            )
            .unwrap()
    );
    assert_eq!(
        store.library_catalog_revision().unwrap(),
        Some(revision + 1),
        "saved absence advances the receipt even without another changed row"
    );
    assert!(
        !store
            .publish_spotify_album(Some(&owner), revision, &publication(None))
            .unwrap()
    );
    assert_eq!(store.album_tracks(ALBUM).unwrap(), None);
    assert_eq!(store.library().unwrap(), vec![liked()]);
}

#[test]
fn both_backends_advance_the_receipt_for_repeated_identical_album_absence() {
    repeated_absence_supersedes_in_flight_completion(&mut MemStore::default());
    repeated_absence_supersedes_in_flight_completion(&mut SqliteStore::open_in_memory().unwrap());
}

fn album_receipts_are_scoped_and_never_reuse_old_observations(store: &mut dyn Store) {
    let owner = store.adopt_spotify_library_owner(ACCOUNT).unwrap().0;
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(0)
    );
    store.upsert_library(&[liked()]).unwrap();
    store
        .save_artist_genres("Artist", &["classical".into()], 10)
        .unwrap();
    store
        .save_playlists(&[("spotify:playlist:Collection".into(), "Collection".into())])
        .unwrap();
    store.save_album_tracks(OTHER, &tracks(), 10).unwrap();
    store.save_album_misses(&[(OTHER.into(), 2_000)]).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(0)
    );
    assert_eq!(
        store.spotify_album_observation_revision(OTHER).unwrap(),
        Some(2)
    );

    store.save_album_tracks(ALBUM, &tracks(), 10).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(1)
    );
    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(
        store
            .publish_spotify_album(Some(&owner), revision, &publication(None))
            .unwrap()
    );
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(2)
    );

    for expected in [3, 4] {
        stage(store, &owner);
        assert!(accept_absence(store, &owner));
        assert_eq!(
            store.spotify_album_observation_revision(ALBUM).unwrap(),
            Some(expected)
        );
    }
    // An unchanged low-level cache rewrite is not a fresh provider observation.
    let revision = store.library_catalog_revision().unwrap();
    store
        .save_album_misses(&[(ALBUM.into(), 1_000), (OTHER.into(), 2_000)])
        .unwrap();
    assert_eq!(store.library_catalog_revision().unwrap(), revision);
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(4)
    );

    // Removing and restoring the same miss must not resurrect the old receipt.
    store.save_album_misses(&[(OTHER.into(), 2_000)]).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(5)
    );
    store
        .save_album_misses(&[(ALBUM.into(), 1_000), (OTHER.into(), 2_000)])
        .unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(6)
    );
    assert!(store.library_catalog_revision().unwrap() > revision);
    assert_eq!(
        store.spotify_album_observation_revision(OTHER).unwrap(),
        Some(2)
    );

    store.save_album_tracks(ALBUM, &tracks(), 30).unwrap();
    store.save_album_tracks(ALBUM, &[], 40).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(8)
    );
    store.save_album_tracks(ALBUM, &[], 50).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(8)
    );
}

#[test]
fn both_backends_keep_album_verification_independent_of_unrelated_catalog_writes() {
    album_receipts_are_scoped_and_never_reuse_old_observations(&mut MemStore::default());
    album_receipts_are_scoped_and_never_reuse_old_observations(
        &mut SqliteStore::open_in_memory().unwrap(),
    );
}

#[test]
fn sqlite_album_receipt_exhaustion_survives_restart_without_blocking_writes() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("album-receipt-exhausted.db");
    let mut store = SqliteStore::open(&file).unwrap();
    store.save_album_tracks(ALBUM, &tracks(), 10).unwrap();
    let mut raw = fsqlite::AsyncConnection::open_sync(file.to_string_lossy()).unwrap();
    raw.execute_with_params_sync(
        "UPDATE spotify_album_observation_clock SET revision = ?1 WHERE album_uri = ?2",
        &[(i64::MAX - 1).into(), ALBUM.into()],
    )
    .unwrap();
    store.save_album_tracks(ALBUM, &tracks(), 20).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        Some(i64::MAX.unsigned_abs())
    );
    store.save_album_tracks(ALBUM, &[], 30).unwrap();
    assert_eq!(
        store.spotify_album_observation_revision(ALBUM).unwrap(),
        None
    );
    raw.close_sync().unwrap();
    store.close().unwrap();

    let mut reopened = SqliteStore::open(&file).unwrap();
    assert_eq!(
        reopened.spotify_album_observation_revision(ALBUM).unwrap(),
        None
    );
    reopened.save_album_tracks(ALBUM, &tracks(), 40).unwrap();
    assert_eq!(
        reopened.spotify_album_observation_revision(ALBUM).unwrap(),
        None
    );
    assert_eq!(
        reopened.album_tracks(ALBUM).unwrap().unwrap().tracks,
        tracks()
    );
    reopened.save_album_tracks(OTHER, &tracks(), 40).unwrap();
    assert_eq!(
        reopened.spotify_album_observation_revision(OTHER).unwrap(),
        Some(1)
    );
    reopened.close().unwrap();
}
