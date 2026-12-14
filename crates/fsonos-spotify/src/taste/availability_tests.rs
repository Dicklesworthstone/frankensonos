//! Provider restrictions never become playable music or incomplete coverage.

use super::*;
use fsonos_core::store::SqliteStore;

fn restricted(number: usize, reason: &str) -> Value {
    let mut value = track(number);
    value["restrictions"] = json!({ "reason": reason });
    value
}

fn restricted_album_track(number: usize, reason: &str) -> Value {
    let mut value = track(number);
    value["album"]["restrictions"] = json!({ "reason": reason });
    value
}

#[test]
fn saved_hydration_and_taste_skip_restrictions_without_losing_later_music() {
    let server = Server::new();
    server.set(
        "/v1/me/albums",
        page(
            vec![
                json!({ "album": {
                    "id": "RestrictedAlbum", "uri": "spotify:album:RestrictedAlbum",
                    "name": "Unavailable album", "total_tracks": 1,
                    "restrictions": { "reason": "market" },
                    "tracks": null
                }}),
                json!({ "album": {
                    "id": "AvailabilityAlbum", "uri": "spotify:album:AvailabilityAlbum",
                    "name": "Test album", "total_tracks": 4,
                    "tracks": {
                        "items": [track(0), restricted(1, "market")],
                        "offset": 0, "total": 4,
                        "next": format!("{API}/albums/AvailabilityAlbum/tracks?offset=2")
                    }
                }}),
            ],
            0,
            None,
        ),
    );
    server.set(
        "/v1/albums/AvailabilityAlbum/tracks?offset=2",
        json!({
            "items": [restricted(2, "product"), track(3)],
            "offset": 2, "total": 4, "next": null
        }),
    );
    server.set(
        "/v1/me/tracks",
        page(
            vec![
                json!({ "track": restricted(4, "explicit") }),
                json!({ "track": track(5) }),
                json!({ "track": restricted_album_track(6, "product") }),
            ],
            0,
            None,
        ),
    );
    server.set("/v1/me/playlists", page(vec![playlist(0, true)], 0, None));
    server.set(
        "/v1/playlists/TestList0/items",
        json!({
            "items": [
                { "item": track(7) },
                { "item": { "restrictions": { "reason": "future-reason" } } },
                { "item": { "album": { "restrictions": { "reason": "market" } } } },
                { "item": track(7) }
            ], "offset": 0, "total": 4, "next": null
        }),
    );
    server.set(
        "/v1/me/top/tracks",
        page(vec![restricted_album_track(8, "market"), track(9)], 0, None),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "playlist-read-private user-top-read");
        let mut store = MemStore::default();
        let result = sync_library(&mut session, &cx, &mut store).await.unwrap();
        assert_eq!((result.tracks, result.candidates), (5, 5));
        let pool = pool_from_store(&store).unwrap();
        for number in [0, 3, 5, 7, 9] {
            assert!(
                pool.get(&format!("spotify:track:TestTrack{number}"))
                    .is_some()
            );
        }
        for number in [1, 2, 4, 6, 8] {
            assert!(
                pool.get(&format!("spotify:track:TestTrack{number}"))
                    .is_none()
            );
        }
        let playlist = store
            .playlist_contents("spotify:playlist:TestList0")
            .unwrap()
            .unwrap();
        assert!(playlist.complete);
        assert_eq!((playlist.examined, playlist.source_total), (4, Some(4)));
        assert_eq!(
            playlist
                .tracks
                .iter()
                .map(|track| track.position)
                .collect::<Vec<_>>(),
            [1, 4]
        );
    });
    assert_eq!(server.calls("/v1/albums/AvailabilityAlbum/tracks").len(), 1);
    assert!(server.calls("/v1/albums/RestrictedAlbum/tracks").is_empty());
}

#[test]
fn malformed_restriction_metadata_cannot_replace_a_saved_library() {
    let server = Server::new();
    server.set(
        "/v1/me/tracks",
        page(vec![json!({ "track": track(0) })], 0, None),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let file = server.data.join("availability.db");
        let mut store = SqliteStore::open(&file).unwrap();
        let mut session = server.session(&cx, "");
        sync_library(&mut session, &cx, &mut store).await.unwrap();
        let before = store.library().unwrap();
        let owner = store.spotify_library_owner().unwrap();
        store.close().unwrap();
        server.set(
            "/v1/me/tracks",
            page(
                vec![json!({ "track": track(1) })],
                0,
                Some(format!("{API}/me/tracks?offset=1")),
            ),
        );
        for nested_album in [false, true] {
            for restriction in [json!("market"), json!([]), json!(false)] {
                let mut broken = track(2);
                if nested_album {
                    broken["album"]["restrictions"] = restriction;
                } else {
                    broken["restrictions"] = restriction;
                }
                server.set(
                    "/v1/me/tracks?offset=1",
                    page(vec![json!({ "track": broken })], 1, None),
                );
                let mut store = SqliteStore::open(&file).unwrap();
                let error = sync_library(&mut session, &cx, &mut store)
                    .await
                    .unwrap_err();
                assert!(matches!(error, crate::SpotifyError::Decode(_)), "{error}");
                assert_eq!(store.library().unwrap(), before);
                assert_eq!(store.spotify_library_owner().unwrap(), owner);
                store.close().unwrap();
            }
        }
        server.set(
            "/v1/me/tracks?offset=1",
            page(vec![json!({ "track": restricted(2, "market") })], 1, None),
        );
        let mut store = SqliteStore::open(&file).unwrap();
        let result = sync_library(&mut session, &cx, &mut store).await.unwrap();
        assert_eq!((result.tracks, result.retired), (1, 1));
        assert!(
            pool_from_store(&store)
                .unwrap()
                .get("spotify:track:TestTrack1")
                .is_some()
        );
        store.close().unwrap();
    });
}

#[test]
fn sparse_top_track_denials_keep_complete_paging_and_survive_publication() {
    let server = Server::new();
    server.set(
        "/v1/me/top/tracks",
        page(vec![track(0), track(1), track(2)], 0, None),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-top-read");
        let file = server.data.join("sparse-top-tracks.db");
        let mut store = SqliteStore::open(&file).unwrap();
        sync_library(&mut session, &cx, &mut store).await.unwrap();
        let owner = store.spotify_library_owner().unwrap();
        assert_eq!(pool_from_store(&store).unwrap().len(), 3);
        store.close().unwrap();

        server.set(
            "/v1/me/top/tracks",
            page(
                vec![
                    json!({ "uri": "spotify:track:TestTrack0", "is_playable": false }),
                    track(3),
                ],
                0,
                Some(format!("{API}/me/top/tracks?offset=2")),
            ),
        );
        server.set(
            "/v1/me/top/tracks?offset=2",
            page(
                vec![json!({ "uri": "spotify:track:TestTrack1",
                    "album": { "restrictions": { "reason": "market" } } })],
                2,
                None,
            ),
        );
        let mut store = SqliteStore::open(&file).unwrap();
        let result = crate::cache::sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert_eq!(
            (
                result.library.tracks,
                result.library.candidates,
                result.library.retired
            ),
            (1, 1, 3)
        );
        assert!(
            result.notes.iter().all(|note| !note.contains("top tracks")),
            "{result:?}"
        );
        assert_eq!(store.spotify_library_owner().unwrap(), owner);
        store.close().unwrap();

        let mut store = SqliteStore::open(&file).unwrap();
        let pool = pool_from_store(&store).unwrap();
        assert!(pool.get("spotify:track:TestTrack3").is_some());
        let unavailable = store.spotify_unavailable_tracks().unwrap();
        for number in [0, 1] {
            assert!(unavailable.contains(&format!("spotify:track:TestTrack{number}")));
        }
        server.set(
            "/v1/me/top/tracks",
            page(
                vec![json!({ "uri": "spotify:track:TestTrack3",
                    "restrictions": { "reason": "product" } })],
                0,
                None,
            ),
        );
        let result = sync_library(&mut session, &cx, &mut store).await.unwrap();
        assert_eq!(
            (result.tracks, result.candidates, result.retired),
            (0, 0, 1)
        );
        assert!(pool_from_store(&store).unwrap().is_empty());
        assert!(
            store
                .spotify_unavailable_tracks()
                .unwrap()
                .contains("spotify:track:TestTrack3")
        );
        store.close().unwrap();
    });
    assert_eq!(server.calls("/v1/me/top/tracks").len(), 4);
}

#[test]
fn sparse_recent_denials_keep_heard_history_and_reject_malformed_windows_atomically() {
    use chrono::{DateTime, SecondsFormat, Utc};

    let server = Server::new();
    let now = Utc::now().timestamp();
    let at = |seconds| {
        DateTime::from_timestamp(seconds, 0)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    };
    let history = "/v1/me/player/recently-played";
    server.set(
        history,
        json!({ "items": [
        { "track": track(1), "played_at": at(now - 120) }
    ] }),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-read-recently-played");
        let file = server.data.join("sparse-recent-tracks.db");
        let mut store = SqliteStore::open(&file).unwrap();
        sync_library(&mut session, &cx, &mut store).await.unwrap();
        let owner = store.spotify_library_owner().unwrap();
        store.close().unwrap();

        server.set(
            history,
            json!({ "items": [
            { "track": track(2), "played_at": at(now - 60) },
            { "track": { "uri": "spotify:track:TestTrack1", "is_playable": false },
                "played_at": at(now - 30) },
            { "track": { "uri": "spotify:track:TestTrack3",
                "album": { "restrictions": { "reason": "market" } } },
                "played_at": at(now - 20) }
        ] }),
        );
        let mut store = SqliteStore::open(&file).unwrap();
        let result = crate::cache::sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert_eq!((result.library.tracks, result.library.candidates), (1, 1));
        assert!(
            result
                .notes
                .iter()
                .all(|note| !note.contains("recently played")),
            "{result:?}"
        );
        assert_eq!(store.spotify_library_owner().unwrap(), owner);
        store.close().unwrap();

        let mut store = SqliteStore::open(&file).unwrap();
        assert_eq!(
            store.spotify_heard().unwrap(),
            [
                ("spotify:track:TestTrack2".into(), now - 60),
                ("spotify:track:TestTrack1".into(), now - 30),
                ("spotify:track:TestTrack3".into(), now - 20),
            ]
        );
        let pool = pool_from_store(&store).unwrap();
        assert!(pool.get("spotify:track:TestTrack2").is_some());
        for number in [1, 3] {
            let uri = format!("spotify:track:TestTrack{number}");
            assert!(pool.get(&uri).is_none());
            assert!(store.spotify_unavailable_tracks().unwrap().contains(&uri));
        }
        server.set(
            history,
            json!({ "items": [
            { "track": { "uri": "spotify:track:TestTrack2", "is_playable": false },
                "played_at": at(now - 10) }
        ] }),
        );
        let result = sync_library(&mut session, &cx, &mut store).await.unwrap();
        assert_eq!((result.tracks, result.candidates), (0, 0));
        let before = store.spotify_heard().unwrap();
        assert_eq!(before.len(), 3);
        assert!(before.contains(&("spotify:track:TestTrack2".into(), now - 10)));

        server.set(
            history,
            json!({ "items": [
            { "track": track(4), "played_at": at(now - 5) },
            { "track": { "uri": "spotify:track:TestTrack1",
                "id": "DifferentTrack", "is_playable": false }, "played_at": at(now - 1) }
        ] }),
        );
        let result = crate::cache::sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.contains("recently played")),
            "{result:?}"
        );
        assert_eq!(store.spotify_heard().unwrap(), before);
        assert!(pool_from_store(&store).unwrap().is_empty());
        assert_eq!(store.spotify_library_owner().unwrap(), owner);
        store.close().unwrap();
    });
    assert_eq!(server.calls(history).len(), 4);
}
