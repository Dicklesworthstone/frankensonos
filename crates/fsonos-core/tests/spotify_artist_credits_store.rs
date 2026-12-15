//! Credited artist identities survive every additive taste-publication path.

use fsonos_core::store::{
    AlbumTrack, LibraryEntry, LibraryOrigin, MemStore, SpotifyArtistDiscoveryFence,
    SpotifyRecentPublication, SqliteStore, Store,
};
use fsonos_types::Track;

fn candidate(n: u32) -> LibraryEntry {
    LibraryEntry {
        track: Track {
            source_uri: format!("spotify:track:{n:022}"),
            title: format!("Synthetic song {n}"),
            artist: Some("Lead; Unknown guest; Known guest".into()),
            album: Some("Synthetic album".into()),
            uri: None,
            duration_secs: Some(180),
        },
        artist_id: Some("0000000000000000000001".into()),
        artist_ids: vec![
            Some("0000000000000000000001".into()),
            None,
            Some("0000000000000000000002".into()),
        ],
        origin: LibraryOrigin::Taste,
        candidate: Some(true),
        ..LibraryEntry::default()
    }
}

fn preserves_credits(store: &mut dyn Store) {
    let (owner, _) = store
        .adopt_spotify_library_owner("synthetic-owner")
        .unwrap();
    let first = candidate(1);
    store.upsert_library(std::slice::from_ref(&first)).unwrap();
    let second = candidate(2);
    assert!(
        store
            .publish_spotify_artist_continuation(
                &owner,
                &SpotifyArtistDiscoveryFence {
                    expected: None,
                    progress: "observed-artists".into()
                },
                std::slice::from_ref(&second),
                &[],
            )
            .unwrap()
    );
    let third = candidate(3);
    let before = store.library_catalog_revision().unwrap().unwrap();
    assert_eq!(
        store
            .publish_spotify_recent(
                &owner,
                &SpotifyRecentPublication {
                    expected_revision: before,
                    plays: vec![(third.track.source_uri.clone(), 100)],
                    entries: vec![third.clone()],
                    unavailable: Vec::new(),
                }
            )
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        store.library().unwrap(),
        [first.clone(), second.clone(), third.clone()]
    );

    // An older optional observation cannot overwrite the accepted credits of
    // an active saved row, just as it cannot overwrite its title or provenance.
    let mut older = first.clone();
    older.artist_ids = vec![Some("0000000000000000000009".into())];
    older.artist_id = Some("0000000000000000000009".into());
    assert!(
        store
            .publish_spotify_artist_continuation(
                &owner,
                &SpotifyArtistDiscoveryFence {
                    expected: Some("observed-artists".into()),
                    progress: "next-observation".into()
                },
                &[older],
                &[],
            )
            .unwrap()
    );
    assert_eq!(store.library().unwrap(), [first.clone(), second, third]);

    let movement = AlbumTrack {
        disc_number: 1,
        track_number: 1,
        source_uri: first.track.source_uri,
        title: first.track.title,
        duration_secs: Some(180),
        explicit: Some(false),
        artist_ids: first.artist_ids,
    };
    let album = "spotify:album:0000000000000000000010";
    store
        .save_album_tracks(album, std::slice::from_ref(&movement), 200)
        .unwrap();
    assert_eq!(
        store.album_tracks(album).unwrap().unwrap().tracks,
        [movement.clone()]
    );
    let many = store.album_tracks_many(&[album]).unwrap();
    assert_eq!(many[0].1.tracks, [movement]);
}

#[test]
fn credited_artists_round_trip_through_memory_publications() {
    preserves_credits(&mut MemStore::default());
}

#[test]
fn credited_artists_round_trip_through_sqlite_publications_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("artist-credits.db");
    let mut store = SqliteStore::open(&path).unwrap();
    preserves_credits(&mut store);
    let library = store.library().unwrap();
    let album = store
        .album_tracks("spotify:album:0000000000000000000010")
        .unwrap();
    let revision = store.library_catalog_revision().unwrap();
    store.close().unwrap();
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.library().unwrap(), library);
    assert_eq!(
        reopened
            .album_tracks("spotify:album:0000000000000000000010")
            .unwrap(),
        album
    );
    assert_eq!(reopened.library_catalog_revision().unwrap(), revision);
    reopened.close().unwrap();
}
