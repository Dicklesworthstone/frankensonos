//! A declared saved-album restriction retires all stale expansion metadata,
//! even when Spotify omits the album's embedded movements.

use super::*;

fn liked_movement() -> Value {
    let item = movement(1);
    json!({
        "uri": item.source_uri, "name": item.title,
        "artists": [{ "name": "Ludwig van Beethoven" }, { "name": "Test Orchestra" }],
        "album": {
            "uri": ALBUM_URI, "name": "Beethoven: Symphony No. 5",
            "artists": [{ "name": "Test Orchestra" }]
        },
        "disc_number": 1, "track_number": 1, "duration_ms": 300_000,
        "is_playable": true, "explicit": false
    })
}

fn restricted_save(embedded: bool) -> Value {
    let mut saved = saved_album(2);
    saved["items"][0]["album"]["restrictions"] = json!({ "reason": "market" });
    if embedded {
        saved["items"][0]["album"]["tracks"] = json!({
            "items": [liked_movement()], "offset": 0, "total": 2, "next": null
        });
    }
    saved
}

fn liked_collection(server: &Server) {
    liked_library(server, 4);
    server.set(
        "/v1/me/tracks?offset=0",
        json!({
            "items": [{ "track": liked_movement() }],
            "offset": 0, "total": 4, "next": null
        }),
    );
}

fn expanded_movement_count<S: Store + ?Sized>(store: &S) -> usize {
    crate::expand::complete_from_cache(store, held_works(store))
        .unwrap()
        .iter()
        .find(|work| {
            work.movements
                .iter()
                .any(|item| item.source_uri == "spotify:track:Movement1")
        })
        .unwrap()
        .movements
        .len()
}

#[test]
fn restricted_saved_album_retires_completion_after_restart_and_keeps_its_liked_movement() {
    for embedded in [false, true] {
        let server = Server::new();
        server.set("/v1/me/albums", restricted_save(embedded));
        liked_collection(&server);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let file = server.data.join("restricted-saved-completion.db");
            let mut store = SqliteStore::open(&file).unwrap();
            let (owner, _) = store.adopt_spotify_library_owner(OWNER).unwrap();
            apply_library_read(&mut store, &[movement(1)]).unwrap();
            store
                .save_album_tracks(ALBUM_URI, &catalog_tracks(), at())
                .unwrap();
            assert_eq!(expanded_movement_count(&store), 2);
            let accepted = store.library().unwrap();
            assert!(matches!(
                pass(&server, &cx, &mut store, 3).await,
                Err(SpotifyError::LibraryPending {
                    pages: 3,
                    tracks: 2
                })
            ));
            assert_eq!(store.library().unwrap(), accepted);
            assert!(store.album_tracks(ALBUM_URI).unwrap().is_some());
            assert!(store.album_misses().unwrap().is_empty());
            let checkpoint: Value = serde_json::from_str(
                &store
                    .spotify_library_progress(OWNER, Some(&owner))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(checkpoint["read"]["unavailable_albums"], json!([ALBUM_URI]));
            assert_eq!(
                checkpoint["proofs"][0]["unavailable_albums"],
                json!([ALBUM_URI])
            );
            store.close().unwrap();

            let mut store = SqliteStore::open(&file).unwrap();
            let done = finish(&server, &cx, &mut store).await;
            assert_eq!((done.library.tracks, done.library.retired), (4, 0));
            assert!(store.album_tracks(ALBUM_URI).unwrap().is_none());
            assert!(
                store
                    .album_misses()
                    .unwrap()
                    .iter()
                    .any(|(uri, retry)| uri == ALBUM_URI && *retry > at())
            );
            assert!(store.spotify_unavailable_tracks().unwrap().is_empty());
            assert!(
                server.calls(ALBUM).is_empty(),
                "the restriction itself supplies authority; no redundant hydration or completion"
            );
            store.close().unwrap();

            let store = SqliteStore::open(&file).unwrap();
            assert_eq!(expanded_movement_count(&store), 1);
            let pool = pool_from_store(&store).unwrap();
            assert_eq!(
                pool.get("spotify:track:Movement1").unwrap().origin,
                Origin::LikedTrack
            );
            assert!(pool.get("spotify:track:Movement2").is_none());
            store.close().unwrap();
        });
    }
}

#[test]
fn changed_restricted_album_identity_restarts_the_saved_proof_before_retiring_catalogs() {
    const REPLACEMENT: &str = "spotify:album:DifferentRecording";
    let server = Server::new();
    server.set("/v1/me/albums", restricted_save(false));
    liked_collection(&server);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("changed-album-restriction.db");
        let mut store = SqliteStore::open(&file).unwrap();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[movement(1)]).unwrap();
        for uri in [ALBUM_URI, REPLACEMENT] {
            store
                .save_album_tracks(uri, &catalog_tracks(), at())
                .unwrap();
        }
        let accepted = store.library().unwrap();
        assert!(matches!(
            pass(&server, &cx, &mut store, 3).await,
            Err(SpotifyError::LibraryPending { .. })
        ));
        assert_eq!(store.library().unwrap(), accepted);
        store.close().unwrap();

        let mut replacement = restricted_save(false);
        replacement["items"][0]["album"]["id"] = json!("DifferentRecording");
        replacement["items"][0]["album"]["uri"] = json!(REPLACEMENT);
        server.set("/v1/me/albums", replacement);
        let mut store = SqliteStore::open(&file).unwrap();
        let done = finish(&server, &cx, &mut store).await;
        assert_eq!(done.library.tracks, 4);
        assert!(store.album_tracks(ALBUM_URI).unwrap().is_some());
        assert!(store.album_tracks(REPLACEMENT).unwrap().is_none());
        let misses = store.album_misses().unwrap();
        assert!(misses.iter().any(|(uri, _)| uri == REPLACEMENT));
        assert!(misses.iter().all(|(uri, _)| uri != ALBUM_URI));
        assert_eq!(expanded_movement_count(&store), 2);
        assert!(server.calls(ALBUM).is_empty());
        store.close().unwrap();
    });
}

#[test]
fn an_older_album_restriction_cannot_retire_a_newer_catalog_recovery() {
    let server = Server::new();
    server.set("/v1/me/albums", restricted_save(false));
    server.set("/v1/me/top/tracks", page(Vec::new(), 0, None));
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("album-restriction-publication-race.db");
        let mut store = SqliteStore::open(&file).unwrap();
        let (owner, _) = store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[movement(1)]).unwrap();
        let accepted = store.library().unwrap();
        let target = file.clone();
        server.state.lock().unwrap().before_response = Some((
            "/v1/me/top/tracks".into(),
            Box::new(move || {
                let mut other = SqliteStore::open(&target).unwrap();
                let revision = other.library_catalog_revision().unwrap().unwrap();
                assert!(
                    other
                        .publish_spotify_album(
                            Some(&owner),
                            revision,
                            &SpotifyAlbumPublication {
                                album_uri: ALBUM_URI.into(),
                                tracks: catalog_tracks(),
                                fetched_at: at(),
                                retry_at: None,
                            }
                        )
                        .unwrap()
                );
                other.close().unwrap();
            }),
        ));
        let mut session = server.session(&cx, "user-top-read");
        assert!(
            crate::cache::sync_library_detailed(&mut session, &cx, &mut store)
                .await
                .is_err()
        );
        assert_eq!(store.library().unwrap(), accepted);
        assert_eq!(
            store.album_tracks(ALBUM_URI).unwrap().unwrap().tracks,
            catalog_tracks()
        );
        assert!(store.album_misses().unwrap().is_empty());
        assert!(server.calls(ALBUM).is_empty());
        store.close().unwrap();
    });
}
