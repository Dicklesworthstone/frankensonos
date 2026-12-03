//! Unrelated catalog publications cannot starve a retained album proof, while
//! newer observations of that album still supersede its verified pages.

use super::*;
use crate::client::SimplifiedTrack;
use crate::expand::album_track;
use fsonos_core::store::{AlbumTrack, SpotifyAlbumPublication};

fn tracks(album: &str, count: u32) -> Vec<AlbumTrack> {
    (1..=count)
        .map(|number| {
            let track: SimplifiedTrack = serde_json::from_value(movement(album, number)).unwrap();
            album_track(&track).unwrap()
        })
        .collect()
}

fn publish(store: &mut dyn Store, publication: &SpotifyAlbumPublication) {
    let owner = store.spotify_library_owner().unwrap();
    let revision = store.library_catalog_revision().unwrap().unwrap();
    assert!(
        store
            .publish_spotify_album(owner.as_ref(), revision, publication)
            .unwrap()
    );
}

#[test]
fn unrelated_catalog_publications_preserve_verification_across_restarts() {
    let server = Server::new();
    album_pages(&server, ALBUM, 10);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("album-scoped-progress.db");
        let uri = format!("spotify:album:{ALBUM}");
        let mut store = SqliteStore::open(&file).unwrap();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[held(ALBUM)]).unwrap();
        let observed = store.spotify_album_observation_revision(&uri).unwrap();
        let first = continue_with(&server, &cx, &mut store, None).await;
        assert_eq!(server.calls(ROUTE).len(), ALBUM_PAGE_BUDGET);
        let first = serde_json::to_string(&first.albums).unwrap();
        let global = store.library_catalog_revision().unwrap();
        store
            .save_artist_genres("UnrelatedArtist", &["jazz".into()], 1)
            .unwrap();
        assert_ne!(store.library_catalog_revision().unwrap(), global);
        assert_eq!(
            store.spotify_album_observation_revision(&uri).unwrap(),
            observed
        );
        store.close().unwrap();

        let first = serde_json::from_str(&first).unwrap();
        let mut store = SqliteStore::open(&file).unwrap();
        let checking = continue_with(&server, &cx, &mut store, Some(&first)).await;
        assert_eq!(
            serde_json::to_value(&checking.albums).unwrap()["partial"]["checked"],
            json!(6)
        );
        assert_eq!(server.calls(ROUTE).len(), 2 * ALBUM_PAGE_BUDGET);
        let checking = serde_json::to_string(&checking.albums).unwrap();
        let global = store.library_catalog_revision().unwrap();
        store
            .save_album_tracks(
                "spotify:album:UnrelatedAlbum",
                &tracks("UnrelatedAlbum", 3),
                1,
            )
            .unwrap();
        store
            .save_playlists(&[(
                "spotify:playlist:UnrelatedPlaylist".into(),
                "Other music".into(),
            )])
            .unwrap();
        assert_ne!(store.library_catalog_revision().unwrap(), global);
        assert_eq!(
            store.spotify_album_observation_revision(&uri).unwrap(),
            observed
        );
        store.close().unwrap();

        let checking = serde_json::from_str(&checking).unwrap();
        let mut store = SqliteStore::open(&file).unwrap();
        let done = continue_with(&server, &cx, &mut store, Some(&checking)).await;
        assert_eq!((done.albums.completed, done.albums.pending), (1, 0));
        let calls = server.calls(ROUTE);
        assert_eq!(
            calls.len(),
            21,
            "every retained middle page is verified once"
        );
        let resumed = &calls[2 * ALBUM_PAGE_BUDGET..];
        assert_eq!(resumed.len(), 5);
        for (call, offset) in resumed.iter().zip([0, 6, 7, 8, 9]) {
            assert!(call.contains(&format!("offset={offset}")), "{call}");
        }
        assert_eq!(store.album_tracks(&uri).unwrap().unwrap().tracks.len(), 10);
        assert_eq!(store.library().unwrap().len(), 1);
        store.close().unwrap();
    });
}

#[test]
fn identical_new_album_observations_recheck_previously_verified_middle_pages() {
    for missing in [false, true] {
        let server = Server::new();
        album_pages(&server, ALBUM, 10);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let file = server.data.join("album-scoped-replacement.db");
            let uri = format!("spotify:album:{ALBUM}");
            let mut store = SqliteStore::open(&file).unwrap();
            store.adopt_spotify_library_owner(OWNER).unwrap();
            apply_library_read(&mut store, &[held(ALBUM)]).unwrap();
            let observation = SpotifyAlbumPublication {
                album_uri: uri.clone(),
                tracks: if missing {
                    Vec::new()
                } else {
                    tracks(ALBUM, 3)
                },
                fetched_at: 1,
                retry_at: missing.then_some(1),
            };
            publish(&mut store, &observation);
            let first = continue_with(&server, &cx, &mut store, None).await;
            let checking = continue_with(&server, &cx, &mut store, Some(&first.albums)).await;
            let saved = serde_json::to_string(&checking.albums).unwrap();
            assert_eq!(
                serde_json::to_value(&checking.albums).unwrap()["partial"]["checked"],
                json!(6)
            );
            let old = store.album_tracks(&uri).unwrap();
            let receipt = store.spotify_album_observation_revision(&uri).unwrap();
            publish(&mut store, &observation);
            assert_ne!(
                store.spotify_album_observation_revision(&uri).unwrap(),
                receipt
            );
            assert_eq!(store.album_tracks(&uri).unwrap(), old);
            store.close().unwrap();

            // This changed middle page was already verified in the old pass.
            // A content hash of the identical intervening observation would
            // miss its newer authority and permit the stale retained page.
            proof::corrected_page(&server, 3, 10);
            let previous = serde_json::from_str(&saved).unwrap();
            let mut store = SqliteStore::open(&file).unwrap();
            let before = server.calls(ROUTE).len();
            let changed = continue_with(&server, &cx, &mut store, Some(&previous)).await;
            assert_eq!((changed.albums.completed, changed.albums.pending), (0, 1));
            assert!(
                changed
                    .notes
                    .iter()
                    .any(|note| note.contains("catalog changed"))
            );
            assert_eq!(server.calls(ROUTE).len() - before, 4);
            assert_eq!(store.album_tracks(&uri).unwrap(), old);
            let done = finish_with(&server, &cx, &mut store, &changed.albums).await;
            assert_eq!((done.albums.completed, done.albums.pending), (1, 0));
            let album = store.album_tracks(&uri).unwrap().unwrap();
            assert_eq!(album.tracks.len(), 10);
            assert_eq!(album.tracks[3].duration_secs, Some(510));
            assert_eq!(album.tracks[3].explicit, Some(true));
            store.close().unwrap();
        });
    }
}

#[test]
fn an_observation_accepted_during_a_page_read_defers_the_old_publication() {
    let server = Server::new();
    album_pages(&server, ALBUM, 10);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("album-scoped-race.db");
        let uri = format!("spotify:album:{ALBUM}");
        let mut store = SqliteStore::open(&file).unwrap();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[held(ALBUM)]).unwrap();
        let first = continue_with(&server, &cx, &mut store, None).await;
        let checking = continue_with(&server, &cx, &mut store, Some(&first.albums)).await;
        let next = chrono::Utc::now().timestamp() + crate::expand::MISS_RETRY_SECS;
        let other_file = file.clone();
        let other_uri = uri.clone();
        server.state.lock().unwrap().before_response = Some((
            ROUTE.into(),
            Box::new(move || {
                let mut other = SqliteStore::open(&other_file).unwrap();
                publish(
                    &mut other,
                    &SpotifyAlbumPublication {
                        album_uri: other_uri,
                        tracks: Vec::new(),
                        fetched_at: next - crate::expand::MISS_RETRY_SECS,
                        retry_at: Some(next),
                    },
                );
                other.close().unwrap();
            }),
        ));
        let before = server.calls(ROUTE).len();
        let changed = continue_with(&server, &cx, &mut store, Some(&checking.albums)).await;
        assert_eq!((changed.albums.completed, changed.albums.pending), (0, 0));
        assert_eq!(changed.albums.recheck_at, Some(next));
        assert!(
            changed
                .notes
                .iter()
                .any(|note| note.contains("accepted catalog changed"))
        );
        assert_eq!(server.calls(ROUTE).len() - before, 1);
        assert!(store.album_tracks(&uri).unwrap().is_none());
        assert_eq!(store.album_misses().unwrap(), [(uri, next)]);
        assert_eq!(store.library().unwrap().len(), 1);
        store.close().unwrap();
    });
}

#[test]
fn an_unrelated_publication_during_http_keeps_the_previously_verified_prefix() {
    let server = Server::new();
    album_pages(&server, ALBUM, 10);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("album-unrelated-publication-race.db");
        let uri = format!("spotify:album:{ALBUM}");
        let mut store = SqliteStore::open(&file).unwrap();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[held(ALBUM)]).unwrap();
        let first = continue_with(&server, &cx, &mut store, None).await;
        let checking = continue_with(&server, &cx, &mut store, Some(&first.albums)).await;
        let previous = serde_json::to_value(&checking.albums).unwrap();
        assert_eq!(previous["partial"]["checked"], json!(6));
        let observed = store.spotify_album_observation_revision(&uri).unwrap();
        let global = store.library_catalog_revision().unwrap();
        let other_file = file.clone();
        server.state.lock().unwrap().before_response = Some((
            ROUTE.into(),
            Box::new(move || {
                let mut other = SqliteStore::open(&other_file).unwrap();
                other
                    .save_artist_genres("ConcurrentArtist", &["jazz".into()], 1)
                    .unwrap();
                other.close().unwrap();
            }),
        ));
        let before = server.calls(ROUTE).len();
        let deferred = continue_with(&server, &cx, &mut store, Some(&checking.albums)).await;
        assert_eq!((deferred.albums.completed, deferred.albums.pending), (0, 1));
        assert_eq!(
            deferred.albums.advanced, 0,
            "the rejected reply is not ingested"
        );
        assert_eq!(server.calls(ROUTE).len() - before, 1);
        assert_ne!(store.library_catalog_revision().unwrap(), global);
        assert_eq!(
            store.spotify_album_observation_revision(&uri).unwrap(),
            observed
        );
        assert_eq!(
            serde_json::to_value(&deferred.albums).unwrap()["partial"],
            previous["partial"],
            "the accepted prefix survives the unrelated publication unchanged"
        );
        assert!(store.album_tracks(&uri).unwrap().is_none());
        let saved = serde_json::to_string(&deferred.albums).unwrap();
        store.close().unwrap();

        let previous = serde_json::from_str(&saved).unwrap();
        let mut store = SqliteStore::open(&file).unwrap();
        let done = continue_with(&server, &cx, &mut store, Some(&previous)).await;
        assert_eq!((done.albums.completed, done.albums.pending), (1, 0));
        assert_eq!(
            server.calls(ROUTE).len(),
            22,
            "only the rejected root is repeated"
        );
        assert_eq!(store.album_tracks(&uri).unwrap().unwrap().tracks.len(), 10);
        assert_ne!(
            store.spotify_album_observation_revision(&uri).unwrap(),
            observed
        );
        store.close().unwrap();
    });
}
