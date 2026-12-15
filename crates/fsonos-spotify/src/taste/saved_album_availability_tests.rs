//! A stale saved album must not wedge the owner's essential library refresh.

use super::*;
use fsonos_core::store::{AlbumTrack, LibraryOrigin, SpotifyAlbumPublication};
use std::time::{SystemTime, UNIX_EPOCH};

const ALBUM: &str = "/v1/albums/SavedRecording/tracks";
const ALBUM_URI: &str = "spotify:album:SavedRecording";

#[test]
fn removed_saved_album_preserves_other_saved_liked_and_taste_music() {
    for status in [404, 410] {
        let server = Server::new();
        let mut saved = saved_album(4);
        saved["items"][0]["album"]["tracks"] = json!({
            "items": [track(0), track(1), track(3)], "offset": 0, "total": 4,
            "next": format!("{API}/albums/SavedRecording/tracks?offset=3")
        });
        saved["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "album": {
                "id": "HealthyRecording", "uri": "spotify:album:HealthyRecording",
                "name": "Available album", "total_tracks": 1,
                "tracks": { "items": [track(2)], "offset": 0, "total": 1, "next": null }
            }}));
        saved["total"] = json!(2);
        server.set("/v1/me/albums", saved);
        server.set("/v1/me/tracks", liked_page(0, 1, 0));
        server.set("/v1/me/top/tracks", page(vec![track(1)], 0, None));
        server
            .state
            .lock()
            .unwrap()
            .refused
            .insert(ALBUM.into(), status);

        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-top-read");
            let standalone = session.read_library(&cx).await.unwrap();
            assert_eq!(standalone.len(), 2);
            assert!(
                standalone
                    .iter()
                    .any(|item| item.source_uri == "spotify:track:TestTrack2"
                        && item.origin == Origin::SavedAlbum)
            );
            assert!(
                standalone
                    .iter()
                    .any(|item| item.source_uri == "spotify:track:TestTrack0"
                        && item.origin == Origin::LikedTrack)
            );

            let mut store = MemStore::default();
            apply_library_read(&mut store, &[held(0)]).unwrap();
            let done = sync_library(&mut session, &cx, &mut store).await.unwrap();
            assert_eq!((done.tracks, done.retired), (3, 1));
            let rows = store.library().unwrap();
            for (number, origin) in [
                (0, LibraryOrigin::LikedTrack),
                (1, LibraryOrigin::Taste),
                (2, LibraryOrigin::SavedAlbum),
            ] {
                let row = rows
                    .iter()
                    .find(|row| row.track.source_uri == format!("spotify:track:TestTrack{number}"))
                    .unwrap();
                assert_eq!(row.origin, origin);
                assert!(row.is_candidate());
            }
            assert!(
                rows.iter()
                    .all(|row| row.track.source_uri != "spotify:track:TestTrack3")
            );
            assert!(
                store.spotify_unavailable_tracks().unwrap().is_empty(),
                "absence of an album must not ban independently playable tracks"
            );
        });
    }
}

#[test]
fn later_album_absence_resumes_mixed_pages_across_sqlite_restarts() {
    for status in [404, 410] {
        let server = Server::new();
        server.set("/v1/me/albums", saved_album(3));
        liked_library(&server, 3);
        server.set(&format!("{ALBUM}?offset=0"), album_page(0, 3));
        server
            .state
            .lock()
            .unwrap()
            .refused
            .insert(format!("{ALBUM}?offset=1"), status);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let file = server.data.join("missing-album-restart.db");
            let mut store = SqliteStore::open(&file).unwrap();
            apply_library_read(&mut store, &[held(0)]).unwrap();
            let accepted = store.library().unwrap();
            assert!(matches!(
                pass(&server, &cx, &mut store, 4).await,
                Err(SpotifyError::LibraryPending {
                    pages: 4,
                    tracks: 3
                })
            ));
            assert_eq!(store.library().unwrap(), accepted);
            store.close().unwrap();
            let mut store = SqliteStore::open(&file).unwrap();
            assert!(matches!(
                pass(&server, &cx, &mut store, 4).await,
                Err(SpotifyError::LibraryPending {
                    pages: 6,
                    tracks: 4
                })
            ));
            assert_eq!(store.library().unwrap(), accepted);
            let encoded = store
                .spotify_library_progress(OWNER, None)
                .unwrap()
                .unwrap();
            let checkpoint: Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(
                checkpoint["read"]["unavailable_albums"],
                json!(["spotify:album:SavedRecording"])
            );
            store.close().unwrap();

            let mut store = SqliteStore::open(&file).unwrap();
            let done = finish(&server, &cx, &mut store).await;
            assert_eq!((done.library.tracks, done.library.retired), (3, 1));
            let rows = store.library().unwrap();
            let independently_liked = rows
                .iter()
                .find(|row| row.track.source_uri == "spotify:track:TestTrack0")
                .unwrap();
            assert_eq!(independently_liked.origin, LibraryOrigin::LikedTrack);
            assert_eq!(
                independently_liked.track.album.as_deref(),
                Some("Test album")
            );
            assert_eq!(
                server.calls(ALBUM).len(),
                4,
                "each accepted album page and absence is revalidated once"
            );
            store.close().unwrap();
        });
    }
}

#[test]
fn recovered_album_invalidates_a_resumed_absence_before_publication() {
    let server = Server::new();
    server.set("/v1/me/albums", saved_album(2));
    liked_library(&server, 4);
    server
        .state
        .lock()
        .unwrap()
        .refused
        .insert(ALBUM.into(), 404);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("recovered-saved-album.db");
        let mut store = SqliteStore::open(&file).unwrap();
        apply_library_read(&mut store, &[held(0)]).unwrap();
        let accepted = store.library().unwrap();
        assert!(matches!(
            pass(&server, &cx, &mut store, 3).await,
            Err(SpotifyError::LibraryPending {
                pages: 3,
                tracks: 1
            })
        ));
        assert_eq!(store.library().unwrap(), accepted);
        store.close().unwrap();

        server.state.lock().unwrap().refused.remove(ALBUM);
        for position in 0..2 {
            let mut body = album_page(position, 2);
            body["items"][0] = track(90 + position as usize);
            server.set(&format!("{ALBUM}?offset={position}"), body);
        }
        let mut completed = None;
        for _ in 0..30 {
            let mut store = SqliteStore::open(&file).unwrap();
            match pass(&server, &cx, &mut store, 4).await {
                Ok(done) => {
                    let pool = pool_from_store(&store).unwrap();
                    assert!(pool.get("spotify:track:TestTrack90").is_some());
                    assert!(pool.get("spotify:track:TestTrack91").is_some());
                    completed = Some(done);
                    store.close().unwrap();
                    break;
                }
                Err(SpotifyError::LibraryPending { .. }) => {
                    assert_eq!(store.library().unwrap(), accepted);
                }
                Err(error) => panic!("recovered album failed: {error}"),
            }
            store.close().unwrap();
        }
        let done = completed.expect("recovered music must enter a fresh complete read");
        assert_eq!((done.library.tracks, done.library.retired), (6, 1));
    });
}

#[test]
fn missing_saved_collections_and_forbidden_albums_remain_failures() {
    for (route, status) in [("/v1/me/albums", 404), ("/v1/me/tracks", 410), (ALBUM, 403)] {
        let server = Server::new();
        server.set("/v1/me/albums", saved_album(2));
        server
            .state
            .lock()
            .unwrap()
            .refused
            .insert(route.into(), status);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "");
            assert!(matches!(session.read_library(&cx).await,
                Err(SpotifyError::Api { status: observed, .. }) if observed == status));
            let mut store = MemStore::default();
            apply_library_read(&mut store, &[held(0)]).unwrap();
            let accepted = store.library().unwrap();
            assert!(matches!(pass(&server, &cx, &mut store, 512).await,
                Err(SpotifyError::Api { status: observed, .. }) if observed == status));
            assert_eq!(store.library().unwrap(), accepted);
        });
    }
}

fn at() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn movement(number: u32) -> LibraryItem {
    LibraryItem {
        source_uri: format!("spotify:track:Movement{number}"),
        title: format!(
            "Symphony No. 5 in C Minor, Op. 67: {}",
            if number == 1 {
                "I. Allegro con brio"
            } else {
                "II. Andante con moto"
            }
        ),
        artists: vec!["Ludwig van Beethoven".into(), "Test Orchestra".into()],
        album: Some("Beethoven: Symphony No. 5".into()),
        album_uri: Some(ALBUM_URI.into()),
        album_artists: vec!["Test Orchestra".into()],
        disc_number: Some(1),
        track_number: Some(number),
        duration_secs: Some(300),
        origin: Origin::LikedTrack,
        ..LibraryItem::default()
    }
}

fn catalog_tracks() -> Vec<AlbumTrack> {
    (1..=2)
        .map(|number| {
            let item = movement(number);
            AlbumTrack {
                artist_ids: Vec::new(),
                source_uri: item.source_uri,
                title: item.title,
                disc_number: 1,
                track_number: number,
                duration_secs: item.duration_secs,
                explicit: Some(false),
            }
        })
        .collect()
}

fn held_works<S: Store + ?Sized>(store: &S) -> Vec<crate::works::Work> {
    crate::works::group_works(pool_from_store(store).unwrap().tracks())
}

#[test]
fn saved_absence_retires_old_completion_without_retiring_the_liked_movement() {
    let server = Server::new();
    server.set("/v1/me/albums", saved_album(2));
    let liked = movement(1);
    let mut item = track(0);
    item["uri"] = json!(liked.source_uri);
    item["name"] = json!(liked.title);
    item["artists"] = json!([{ "name": "Ludwig van Beethoven" }, { "name": "Test Orchestra" }]);
    item["album"] = json!({
        "uri": ALBUM_URI, "name": "Beethoven: Symphony No. 5",
        "artists": [{ "name": "Test Orchestra" }]
    });
    item["disc_number"] = json!(1);
    item["track_number"] = json!(1);
    server.set(
        "/v1/me/tracks",
        json!({
            "items": [{ "track": item }], "offset": 0, "total": 1, "next": null
        }),
    );
    server
        .state
        .lock()
        .unwrap()
        .refused
        .insert(ALBUM.into(), 404);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("missing-saved-completion.db");
        let mut store = SqliteStore::open(&file).unwrap();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[movement(1)]).unwrap();
        store
            .save_album_tracks(ALBUM_URI, &catalog_tracks(), at())
            .unwrap();
        assert_eq!(
            crate::expand::complete_from_cache(&store, held_works(&store)).unwrap()[0]
                .movements
                .len(),
            2
        );
        let done = pass(&server, &cx, &mut store, 512).await.unwrap();
        assert_eq!((done.library.tracks, done.library.retired), (1, 0));
        assert!(store.album_tracks(ALBUM_URI).unwrap().is_none());
        assert!(
            store
                .album_misses()
                .unwrap()
                .iter()
                .any(|(uri, retry)| uri == ALBUM_URI && *retry > at())
        );
        assert_eq!(
            server.calls(ALBUM).len(),
            1,
            "no immediate redundant catalog retry"
        );
        store.close().unwrap();

        let store = SqliteStore::open(&file).unwrap();
        let works = crate::expand::complete_from_cache(&store, held_works(&store)).unwrap();
        assert_eq!(works[0].movements.len(), 1);
        assert_eq!(works[0].movements[0].origin, Origin::LikedTrack);
        assert!(store.spotify_unavailable_tracks().unwrap().is_empty());
        store.close().unwrap();
    });
}

#[test]
fn an_inflight_album_response_cannot_restore_newer_absence_or_erase_its_retry() {
    for background in [false, true] {
        let server = Server::new();
        server.set(
            ALBUM,
            json!({
                "items": catalog_tracks().iter().map(|track| json!({
                    "uri": track.source_uri, "name": track.title,
                    "artists": [{ "name": "Ludwig van Beethoven" }, { "name": "Test Orchestra" }],
                    "disc_number": track.disc_number, "track_number": track.track_number,
                    "duration_ms": 300_000, "is_playable": true, "explicit": false
                })).collect::<Vec<_>>(),
                "offset": 0, "total": 2, "next": null
            }),
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let file = server.data.join("album-publication-race.db");
            let mut store = SqliteStore::open(&file).unwrap();
            let (owner, _) = store.adopt_spotify_library_owner(OWNER).unwrap();
            apply_library_read(&mut store, &[movement(1)]).unwrap();
            store
                .save_album_tracks(ALBUM_URI, &catalog_tracks(), 1)
                .unwrap();
            let target = file.clone();
            let retry_at = at().saturating_add(crate::expand::MISS_RETRY_SECS);
            server.state.lock().unwrap().before_response = Some((
                ALBUM.into(),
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
                                    tracks: Vec::new(),
                                    fetched_at: at(),
                                    retry_at: Some(retry_at),
                                }
                            )
                            .unwrap()
                    );
                    other.close().unwrap();
                }),
            ));
            let mut session = server.session(&cx, "");
            if background {
                let result = crate::cache::continue_albums(&mut session, &cx, &mut store, None)
                    .await
                    .unwrap();
                assert_eq!(result.albums.completed, 0);
            } else {
                let works = held_works(&store);
                let mut misses = crate::expand::AlbumMisses::default();
                let (works, report) = crate::expand::complete_works(
                    &mut session,
                    &cx,
                    &mut store,
                    works,
                    &crate::dj::DjConfig::default(),
                    at(),
                    &mut misses,
                )
                .await;
                assert_eq!(works[0].movements.len(), 1);
                assert!(report.halted.is_some());
            }
            assert!(store.album_tracks(ALBUM_URI).unwrap().is_none());
            assert!(
                store
                    .album_misses()
                    .unwrap()
                    .iter()
                    .any(|(uri, retry)| uri == ALBUM_URI && *retry == retry_at)
            );
            assert_eq!(server.calls(ALBUM).len(), 1);
            store.close().unwrap();
        });
    }
}

#[test]
fn missing_saved_album_publishes_before_optional_genre_cache_writes() {
    let server = Server::new();
    server.set("/v1/me/albums", saved_album(2));
    let mut liked = liked_page(0, 1, 0);
    liked["items"][0]["track"]["artists"] = json!([
        { "id": "DeferredArtist", "name": "Deferred Artist" }
    ]);
    server.set("/v1/me/tracks", liked);
    server.set("/v1/me/top/tracks", page(Vec::new(), 0, None));
    server.set(
        "/v1/me/top/artists",
        page(
            vec![json!({
                "id": "DeferredArtist", "uri": "spotify:artist:DeferredArtist",
                "name": "Deferred Artist", "genres": ["jazz"]
            })],
            0,
            None,
        ),
    );
    server.set(
        "/v1/artists/DeferredArtist",
        json!({
            "id": "DeferredArtist", "name": "Deferred Artist", "genres": ["jazz"]
        }),
    );
    server
        .state
        .lock()
        .unwrap()
        .refused
        .insert(ALBUM.into(), 404);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut store = MemStore::default();
        store.adopt_spotify_library_owner(OWNER).unwrap();
        let mut session = server.session(&cx, "user-top-read");
        let done = crate::cache::sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert_eq!(done.library.tracks, 1);
        assert_eq!(
            store.library().unwrap()[0].origin,
            LibraryOrigin::LikedTrack
        );
        assert!(
            store.artist_genres("DeferredArtist").unwrap().is_none(),
            "neither top-artist taste nor full genre reads can invalidate the absence receipt"
        );
        assert_eq!(done.genre_continuation.pending, 1);
        assert!(server.calls("/v1/artists/DeferredArtist").is_empty());

        let enriched = crate::cache::continue_genres(
            &mut session,
            &cx,
            &mut store,
            Some(&done.genre_continuation),
        )
        .await
        .unwrap();
        assert_eq!(enriched.genre_continuation.completed, 1);
        assert_eq!(enriched.genre_continuation.pending, 0);
        assert_eq!(
            store.artist_genres("DeferredArtist").unwrap().unwrap().0,
            ["jazz"]
        );
        assert!(
            pool_from_store(&store)
                .unwrap()
                .get("spotify:track:TestTrack0")
                .unwrap()
                .genres
                .iter()
                .any(|genre| genre == "jazz")
        );
    });
}

#[test]
fn an_older_saved_absence_cannot_retire_a_newer_catalog_recovery() {
    let server = Server::new();
    server.set("/v1/me/albums", saved_album(2));
    server.set("/v1/me/top/tracks", page(Vec::new(), 0, None));
    server
        .state
        .lock()
        .unwrap()
        .refused
        .insert(ALBUM.into(), 404);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("saved-absence-publication-race.db");
        let mut store = SqliteStore::open(&file).unwrap();
        let (owner, _) = store.adopt_spotify_library_owner(OWNER).unwrap();
        apply_library_read(&mut store, &[held(0)]).unwrap();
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
        store.close().unwrap();

        server.state.lock().unwrap().refused.remove(ALBUM);
        server.set(
            ALBUM,
            json!({
                "items": [track(90), track(91)], "offset": 0, "total": 2, "next": null
            }),
        );
        let mut store = SqliteStore::open(&file).unwrap();
        let completed = finish(&server, &cx, &mut store).await;
        assert_eq!(completed.library.tracks, 2);
        assert!(
            pool_from_store(&store)
                .unwrap()
                .get("spotify:track:TestTrack90")
                .is_some()
        );
        store.close().unwrap();
    });
}

#[path = "saved_album_restriction_tests.rs"]
mod restrictions;
