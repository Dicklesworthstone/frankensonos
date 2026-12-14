use super::*;
use crate::client::{CachedToken, TokenCache};
use crate::fake_spotify::{FakeSpotify, config, runtime};
use asupersync::http::Client;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const ARTIST: &str = "Artist0000000000000001";
const OTHER: &str = "Artist0000000000000002";
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct Server {
    fake: Option<FakeSpotify>,
    data: PathBuf,
}

impl Server {
    fn new() -> Self {
        let fake = FakeSpotify::start();
        let data = std::env::temp_dir().join(format!(
            "fsonos-artist-playback-{}-{}-{}",
            std::process::id(),
            fake.addr.port(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        Self {
            fake: Some(fake),
            data,
        }
    }

    fn fake(&self) -> &FakeSpotify {
        self.fake.as_ref().unwrap()
    }

    fn session(&self, cx: &Cx, authorized: bool) -> Session {
        let cache = TokenCache::in_data_dir(&self.data);
        if authorized {
            cache
                .store(&CachedToken {
                    access_token: "artist-test-access".into(),
                    refresh_token: "artist-test-refresh".into(),
                    expires_at: i64::MAX / 2,
                    scope: "user-library-read".into(),
                })
                .unwrap();
            "artist-test-access".clone_into(&mut self.fake().state.lock().unwrap().access);
        }
        Session::open(config(), cache, Client::default_for_runtime(cx))
            .unwrap()
            .with_endpoints(self.fake().endpoints())
    }

    fn set(&self, url: &str, value: &Value) {
        let prefix = format!("http://{}", self.fake().addr);
        let route = url.strip_prefix(&prefix).unwrap().to_owned();
        self.fake()
            .state
            .lock()
            .unwrap()
            .library_pages
            .insert(route, value.to_string());
    }

    fn top(&self, tracks: &[Value]) {
        self.set(
            &self.fake().endpoints().artist_top_tracks(ARTIST),
            &json!({ "tracks": tracks }),
        );
    }

    fn albums(&self, albums: &[Value]) {
        self.set(
            &self
                .fake()
                .endpoints()
                .artist_albums(ARTIST, CATALOG_ALBUM_LIMIT),
            &page(albums, CATALOG_ALBUM_LIMIT),
        );
    }

    fn tracks(&self, album: usize, tracks: &[Value]) {
        self.track_page(album, 0, u32::try_from(tracks.len()).unwrap(), tracks);
    }

    fn track_page(&self, album: usize, offset: u32, total: u32, tracks: &[Value]) {
        self.set(
            &self
                .fake()
                .endpoints()
                .album_tracks(&album_id(album), offset),
            &json!({
                "total": total, "offset": offset, "limit": PAGE_LIMIT, "items": tracks,
                "next": "https://example.invalid/never-follow-this-page",
            }),
        );
    }

    fn refused_top(&self, status: u16) {
        self.fake().state.lock().unwrap().top_tracks_refused = Some(status);
    }

    fn calls(&self) -> Vec<String> {
        self.fake().state.lock().unwrap().log.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(fake) = self.fake.take() {
            fake.stop();
        }
    }
}

fn album_id(number: usize) -> String {
    format!("Album{number:017}")
}

fn track_id(number: usize) -> String {
    format!("Track{number:017}")
}

fn artist(id: &str) -> Value {
    json!({ "id": id, "name": "Lantern Coast" })
}

fn album(number: usize) -> Value {
    json!({
        "id": album_id(number), "uri": format!("spotify:album:{}", album_id(number)),
        "name": format!("Catalog album {number}"), "album_type": "album",
        "artists": [artist(ARTIST)], "release_date": "1994-05-17", "total_tracks": 100,
    })
}

fn track(number: usize) -> Value {
    json!({
        "id": track_id(number), "uri": format!("spotify:track:{}", track_id(number)),
        "name": format!("Song {number}"), "artists": [artist(ARTIST)], "album": album(1),
        "duration_ms": 210_000, "disc_number": 1, "track_number": number,
        "is_playable": true, "explicit": false,
    })
}

fn page(items: &[Value], limit: u32) -> Value {
    json!({
        "total": items.len() + 100, "offset": 0, "limit": limit, "items": items,
        "next": "https://example.invalid/never-follow-this-page",
    })
}

#[test]
fn top_tracks_preserve_provider_order_metadata_and_explicit_content() {
    let server = Server::new();
    let mut explicit = track(3);
    explicit["explicit"] = true.into();
    let mut unavailable = track(4);
    unavailable["is_playable"] = false.into();
    unavailable["uri"] = "an unavailable row needs no valid identity".into();
    let mut local = track(5);
    local["is_local"] = true.into();
    let mut uncredited = track(6);
    uncredited["artists"] = json!([artist(OTHER)]);
    server.top(&[
        explicit.clone(),
        track(1),
        explicit,
        unavailable,
        local,
        uncredited,
        track(2),
    ]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, &format!("spotify:artist:{ARTIST}"))
            .await
            .unwrap();
        assert_eq!(selected.source, SelectionSource::TopTracks);
        assert_eq!(selected.albums_read, 0);
        assert_eq!(selected.artist_uri, format!("spotify:artist:{ARTIST}"));
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(3), Some(1), Some(2)]
        );
        let first = &selected.tracks[0];
        assert!(
            first.explicit,
            "direct catalog playback does not apply DJ preferences"
        );
        assert_eq!(first.artist_id.as_deref(), Some(ARTIST));
        assert_eq!(first.album.as_deref(), Some("Catalog album 1"));
        assert_eq!(first.release_year, Some(1994));
        assert_eq!(first.duration_secs, Some(210));
        assert_eq!(first.origin, Origin::Taste);
        assert_eq!(first.taste_pm, None);
    });
    assert_eq!(server.calls().len(), 1);
}

#[test]
fn top_tracks_stop_after_ten_distinct_playable_tracks() {
    let server = Server::new();
    server.top(&(1..=20).map(track).collect::<Vec<_>>());
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.tracks.len(), MAX_TRACKS);
        assert_eq!(selected.tracks.last().unwrap().track_number, Some(10));
    });
    assert_eq!(server.calls().len(), 1);
}

#[test]
fn explicit_artist_playback_skips_restricted_tracks_on_both_catalog_paths() {
    for fallback in [false, true] {
        let server = Server::new();
        let mut restricted = track(1);
        restricted["restrictions"] = json!({ "reason": "product" });
        // Unavailable rows need no playable identity, just like is_playable=false.
        restricted["uri"] = "unavailable catalog identity".into();
        let mut future = track(2);
        future.as_object_mut().unwrap().remove("is_playable");
        future["restrictions"] = json!({ "reason": "future-provider-reason" });
        let selection = [restricted, future, track(3)];
        if fallback {
            server.refused_top(403);
            server.albums(&[album(1)]);
            server.tracks(1, &selection);
        } else {
            server.top(&selection);
        }
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
            assert_eq!(selected.tracks.len(), 1);
            assert_eq!(selected.tracks[0].track_number, Some(3));
            if !fallback {
                server.top(&selection[..2]);
                server.albums(&[album(1)]);
            }
            server.tracks(1, &selection[..2]);
            let error = resolve(&mut session, &cx, ARTIST).await.unwrap_err();
            assert!(matches!(error, SpotifyError::Decode(_)), "{error}");
            assert!(error.to_string().contains("no playable tracks"));
        });
        assert_eq!(server.calls().len(), if fallback { 6 } else { 4 });
    }
}

#[test]
fn album_restrictions_skip_top_tracks_and_catalog_reads_before_the_album_budget() {
    for fallback in [false, true] {
        let server = Server::new();
        let mut restricted = track(1);
        restricted["album"]["restrictions"] = json!({ "reason": "market" });
        restricted["album"]["uri"] = "unavailable album identity".into();
        let mut future = track(2);
        future["album"]["restrictions"] = json!({ "reason": "future-reason" });
        let top = [restricted, future, track(3)];
        let mut albums: Vec<_> = (1..=3).map(album).collect();
        for album in &mut albums {
            album["restrictions"] = json!({ "reason": "product" });
        }
        albums[0]["uri"] = "unavailable album identity".into();
        if fallback {
            server.refused_top(403);
            let mut available = albums.clone();
            available.push(album(4));
            server.albums(&available);
            server.tracks(4, &[track(3)]);
        } else {
            server.top(&top);
        }
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
            assert_eq!(selected.tracks.len(), 1);
            assert_eq!(selected.tracks[0].track_number, Some(3));
            assert_eq!(selected.albums_read, usize::from(fallback));
            if !fallback {
                server.top(&top[..2]);
            }
            server.albums(&albums);
            let error = resolve(&mut session, &cx, ARTIST).await.unwrap_err();
            assert!(error.to_string().contains("no playable tracks"));
        });
        let calls = server.calls();
        assert_eq!(calls.len(), if fallback { 5 } else { 3 });
        for number in 1..=3 {
            assert!(
                calls
                    .iter()
                    .all(|call| !call.contains(&format!("/albums/{}/tracks", album_id(number)))),
                "declared unavailable albums must not consume catalog requests"
            );
        }
    }
}

#[test]
fn a_forbidden_or_missing_top_endpoint_uses_the_catalog_fallback() {
    for status in [403, 404] {
        let server = Server::new();
        server.refused_top(status);
        server.albums(&[album(1)]);
        server.tracks(1, &(1..=12).map(track).collect::<Vec<_>>());
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
            assert_eq!(selected.source, SelectionSource::CatalogSample);
            assert_eq!(selected.albums_read, 1);
            assert_eq!(selected.tracks.len(), MAX_TRACKS);
            assert_eq!(
                selected.tracks[0].album_uri,
                Some(format!("spotify:album:{}", album_id(1)))
            );
        });
        let calls = server.calls();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[1].contains("include_groups=album,single&limit=10&offset=0"));
        assert!(calls[2].contains("limit=50&offset=0"));
        assert!(calls.iter().all(|call| !call.contains("never-follow")));
    }
}

#[test]
fn catalog_verifies_artist_credits_deduplicates_and_reads_at_most_three_albums() {
    let server = Server::new();
    server.refused_top(403);
    let mut other_album = album(7);
    other_album["artists"] = json!([artist(OTHER)]);
    let mut compilation = album(8);
    compilation["album_type"] = "compilation".into();
    server.albums(&[
        other_album,
        compilation,
        album(1),
        album(1),
        album(2),
        album(3),
        album(4),
    ]);
    let mut guest = track(8);
    guest["artists"] = json!([artist(OTHER)]);
    let mut unavailable = track(9);
    unavailable["is_playable"] = false.into();
    let mut explicit = track(1);
    explicit["explicit"] = true.into();
    server.tracks(1, &[guest, unavailable, explicit.clone(), explicit]);
    server.tracks(2, &[track(1), track(2)]);
    server.tracks(3, &[track(3)]);
    server.tracks(4, &[track(4)]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.albums_read, MAX_CATALOG_ALBUMS);
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3)]
        );
        assert!(selected.tracks[0].explicit);
        assert!(
            selected
                .tracks
                .iter()
                .all(|track| track.origin == Origin::Taste)
        );
    });
    let calls = server.calls();
    assert_eq!(
        calls.len(),
        5,
        "one top, one directory, three track pages: {calls:?}"
    );
    assert!(calls.iter().all(|call| !call.contains(&album_id(4))
        && !call.contains(&album_id(7))
        && !call.contains(&album_id(8))));
}

#[test]
fn catalog_continues_past_unavailable_and_uncredited_first_page_tracks() {
    let server = Server::new();
    server.refused_top(403);
    server.albums(&[album(1)]);
    let first: Vec<_> = (1..=50)
        .map(|number| {
            let mut item = track(number);
            match number % 4 {
                0 => item["is_playable"] = false.into(),
                1 => item["artists"] = json!([artist(OTHER)]),
                2 => item["restrictions"] = json!({ "reason": "market" }),
                _ => item["is_local"] = true.into(),
            }
            item
        })
        .collect();
    server.track_page(1, 0, 53, &first);
    let mut explicit = track(51);
    explicit["explicit"] = true.into();
    server.track_page(1, 50, 53, &[explicit, track(52), track(53)]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.source, SelectionSource::CatalogSample);
        assert_eq!(selected.albums_read, 1);
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(51), Some(52), Some(53)]
        );
        assert!(selected.tracks[0].explicit);
        assert_eq!(selected.tracks[0].duration_secs, Some(210));
        assert_eq!(selected.tracks[0].album.as_deref(), Some("Catalog album 1"));
    });
    let calls = server.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[3].contains("limit=50&offset=50"));
    assert!(calls.iter().all(|call| !call.contains("never-follow")));
}

#[test]
fn catalog_pages_use_raw_offsets_and_keep_first_distinct_occurrence_order() {
    let server = Server::new();
    server.refused_top(404);
    server.albums(&[album(1)]);
    server.track_page(1, 0, 7, &[track(3), track(1), track(3)]);
    server.track_page(1, 3, 7, &[track(1), track(2), track(2)]);
    server.track_page(1, 6, 7, &[track(4)]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(3), Some(1), Some(2), Some(4)]
        );
    });
    let calls = server.calls();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(calls[3].contains("offset=3"));
    assert!(calls[4].contains("offset=6"));
}

fn unavailable(number: usize) -> Value {
    let mut item = track(number);
    item["is_playable"] = false.into();
    item
}

#[test]
fn one_album_can_use_all_four_track_pages_but_never_a_fifth() {
    for last_playable in [false, true] {
        let server = Server::new();
        server.refused_top(403);
        server.albums(&[album(1)]);
        for page in 0..=MAX_CATALOG_TRACK_PAGES {
            let offset = u32::try_from(page).unwrap() * PAGE_LIMIT;
            let mut items: Vec<_> = (0..PAGE_LIMIT)
                .map(|index| unavailable(usize::try_from(offset + index + 1).unwrap()))
                .collect();
            if page == MAX_CATALOG_TRACK_PAGES - 1 && last_playable {
                items[49] = track(200);
            } else if page == MAX_CATALOG_TRACK_PAGES {
                items[0] = track(201);
            }
            server.track_page(1, offset, 1000, &items);
        }
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let selected = resolve(&mut session, &cx, ARTIST).await;
            if last_playable {
                let selected = selected.unwrap();
                assert_eq!(selected.albums_read, 1);
                assert_eq!(selected.tracks.len(), 1);
                assert_eq!(selected.tracks[0].track_number, Some(200));
            } else {
                assert!(
                    selected
                        .unwrap_err()
                        .to_string()
                        .contains("no playable tracks")
                );
            }
        });
        let calls = server.calls();
        assert_eq!(calls.len(), 2 + MAX_CATALOG_TRACK_PAGES, "{calls:?}");
        assert!(calls.iter().all(|call| !call.contains("offset=200")));
    }
}

#[test]
fn a_large_unplayable_album_preserves_one_page_for_each_later_album() {
    let server = Server::new();
    server.refused_top(403);
    server.albums(&[album(1), album(1), album(2), album(3), album(4)]);
    for offset in [0, 50, 100] {
        let tracks: Vec<_> = (offset + 1..=offset + 50).map(unavailable).collect();
        server.track_page(1, u32::try_from(offset).unwrap(), 1000, &tracks);
    }
    server.tracks(2, &[track(201)]);
    server.tracks(3, &[track(301)]);
    server.tracks(4, &[track(401)]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.albums_read, MAX_CATALOG_ALBUMS);
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(201), Some(301)]
        );
    });
    let calls = server.calls();
    assert_eq!(calls.len(), 2 + MAX_CATALOG_TRACK_PAGES, "{calls:?}");
    assert!(calls[2].contains(&album_id(1)));
    assert!(calls[3].contains(&album_id(1)));
    assert!(calls[4].contains(&album_id(2)));
    assert!(calls[5].contains(&album_id(3)));
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("offset=100") && !call.contains(&album_id(4)))
    );
}

#[test]
fn malformed_later_track_pages_reject_the_whole_selection() {
    for variant in 0..7 {
        let server = Server::new();
        server.refused_top(403);
        server.albums(&[album(1)]);
        server.track_page(1, 0, 3, &[track(1)]);
        let mut later = json!({
            "total": 3, "offset": 1, "limit": PAGE_LIMIT, "items": [track(2), track(3)],
            "next": "https://example.invalid/never-follow-this-page",
        });
        match variant {
            0 => later["offset"] = 0.into(),
            1 => later["total"] = 4.into(),
            2 => later["items"] = json!([]),
            3 => later["items"] = json!([track(2), track(3), track(4)]),
            4 => later["limit"] = 1.into(),
            5 => later["items"][1]["uri"] = format!("spotify:track:{}", track_id(4)).into(),
            _ => {
                later["items"][1]
                    .as_object_mut()
                    .unwrap()
                    .remove("explicit");
            }
        }
        server.set(
            &server.fake().endpoints().album_tracks(&album_id(1), 1),
            &later,
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            assert!(
                matches!(
                    resolve(&mut session, &cx, ARTIST).await,
                    Err(SpotifyError::Decode(_))
                ),
                "variant {variant}"
            );
        });
        assert_eq!(server.calls().len(), 4, "variant {variant}");
    }
}

#[test]
fn later_page_api_errors_never_publish_an_earlier_sample_and_retain_cooldown() {
    for status in [400, 404, 429] {
        let server = Server::new();
        server.refused_top(403);
        server.albums(&[album(1)]);
        server.track_page(1, 0, 2, &[track(1)]);
        let url = server.fake().endpoints().album_tracks(&album_id(1), 1);
        let prefix = format!("http://{}", server.fake().addr);
        server.fake().state.lock().unwrap().api_errors.insert(
            url.strip_prefix(&prefix).unwrap().to_owned(),
            (status, (status == 429).then_some(3600)),
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            assert!(matches!(
                resolve(&mut session, &cx, ARTIST).await,
                Err(SpotifyError::Api { status: actual, .. }) if actual == status
            ));
            if status == 429 {
                assert!(session.retry_after_secs() > 3500);
                assert!(matches!(
                    resolve(&mut session, &cx, ARTIST).await,
                    Err(SpotifyError::Api { status: 429, .. })
                ));
            }
        });
        assert_eq!(server.calls().len(), 4, "status {status}");
    }
}

#[test]
fn empty_or_unusable_top_tracks_use_the_bounded_catalog_selection() {
    let mut unavailable = track(1);
    unavailable["is_playable"] = false.into();
    let mut restricted = track(1);
    restricted["restrictions"] = json!({ "reason": "market" });
    let mut album_restricted = track(1);
    album_restricted["album"]["restrictions"] = json!({ "reason": "product" });
    let mut local = track(1);
    local["is_local"] = true.into();
    let mut uncredited = track(1);
    uncredited["artists"] = json!([artist(OTHER)]);
    for tracks in [
        vec![],
        vec![unavailable],
        vec![restricted],
        vec![album_restricted],
        vec![local],
        vec![uncredited],
    ] {
        let server = Server::new();
        server.top(&tracks);
        server.albums(&[album(1)]);
        server.tracks(1, &[track(3), track(2)]);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
            assert_eq!(selected.source, SelectionSource::CatalogSample);
            assert_eq!(selected.artist_uri, format!("spotify:artist:{ARTIST}"));
            assert_eq!(selected.albums_read, 1);
            assert_eq!(
                selected
                    .tracks
                    .iter()
                    .map(|track| track.track_number)
                    .collect::<Vec<_>>(),
                [Some(3), Some(2)]
            );
        });
        let calls = server.calls();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[0].contains("/top-tracks?market=from_token"));
        assert!(calls[1].contains("include_groups=album,single&limit=10&offset=0"));
        assert!(calls[2].contains("limit=50&offset=0"));
        assert!(calls.iter().all(|call| !call.contains("never-follow")));
    }
}

#[test]
fn empty_catalog_is_an_error_before_any_playback_can_begin() {
    for empty_top in [false, true] {
        let server = Server::new();
        if empty_top {
            server.top(&[]);
        } else {
            server.refused_top(404);
        }
        server.albums(&[]);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            let error = resolve(&mut session, &cx, ARTIST).await.unwrap_err();
            assert!(matches!(error, SpotifyError::Decode(_)), "{error}");
            assert!(error.to_string().contains("no playable tracks"));
        });
        assert_eq!(server.calls().len(), 2);
    }
}

#[test]
fn malformed_top_track_envelopes_do_not_authorize_catalog_fallback() {
    for body in [
        json!({}),
        json!({ "tracks": null }),
        json!({ "tracks": {} }),
        json!({ "tracks": [null] }),
    ] {
        let server = Server::new();
        server.set(&server.fake().endpoints().artist_top_tracks(ARTIST), &body);
        server.albums(&[album(1)]);
        server.tracks(1, &[track(1)]);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            assert!(matches!(
                resolve(&mut session, &cx, ARTIST).await,
                Err(SpotifyError::Decode(_))
            ));
        });
        assert_eq!(server.calls().len(), 1, "{body}");
    }
}

#[test]
fn malformed_artist_ids_are_rejected_before_network_or_authentication() {
    let server = Server::new();
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, false);
        for input in [
            "",
            "short",
            "spotify:track:Artist0000000000000001",
            " Artist0000000000000001",
            "Artist000000000000000/",
            "Artist000000000000000é",
        ] {
            assert!(
                matches!(
                    resolve(&mut session, &cx, input).await,
                    Err(SpotifyError::Config(_))
                ),
                "{input}"
            );
        }
    });
    assert!(server.calls().is_empty());
}

#[test]
fn malformed_playable_track_and_album_identities_never_publish_a_partial_selection() {
    for variant in 0..5 {
        let server = Server::new();
        let mut malformed = track(2);
        match variant {
            0 => malformed["id"] = "short".into(),
            1 => malformed["uri"] = format!("spotify:track:{}", track_id(3)).into(),
            2 => malformed["album"]["id"] = "short".into(),
            3 => malformed["album"]["uri"] = "https://example.invalid/album".into(),
            _ => {
                malformed.as_object_mut().unwrap().remove("explicit");
            }
        }
        server.top(&[track(1), malformed]);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            assert!(
                matches!(
                    resolve(&mut session, &cx, ARTIST).await,
                    Err(SpotifyError::Decode(_))
                ),
                "variant {variant}"
            );
        });
        assert_eq!(server.calls().len(), 1);
    }
}

#[test]
fn malformed_catalog_identities_and_page_counters_fail_without_following_links() {
    for variant in 0..4 {
        let server = Server::new();
        server.refused_top(403);
        let mut albums = page(&[album(1)], CATALOG_ALBUM_LIMIT);
        match variant {
            0 => albums["items"][0]["id"] = "invalid".into(),
            1 => albums["offset"] = 10.into(),
            2 => albums["total"] = 0.into(),
            _ => albums["items"] = (0..11).map(album).collect::<Vec<_>>().into(),
        }
        server.set(
            &server
                .fake()
                .endpoints()
                .artist_albums(ARTIST, CATALOG_ALBUM_LIMIT),
            &albums,
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, true);
            assert!(
                matches!(
                    resolve(&mut session, &cx, ARTIST).await,
                    Err(SpotifyError::Decode(_))
                ),
                "variant {variant}"
            );
        });
        assert_eq!(server.calls().len(), 2);
    }
}

#[test]
fn authentication_and_nonfallback_api_errors_are_preserved() {
    let server = Server::new();
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, false);
        assert!(matches!(
            resolve(&mut session, &cx, ARTIST).await,
            Err(SpotifyError::Auth(_))
        ));
    });
    assert!(server.calls().is_empty());
    server.refused_top(400);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        assert!(matches!(
            resolve(&mut session, &cx, ARTIST).await,
            Err(SpotifyError::Api { status: 400, .. })
        ));
    });
    assert_eq!(server.calls().len(), 1);
}

#[test]
fn a_revoked_grant_never_authorizes_catalog_fallback() {
    let server = Server::new();
    server.refused_top(401);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        "revoked-refresh".clone_into(&mut server.fake().state.lock().unwrap().refresh);
        assert!(matches!(
            resolve(&mut session, &cx, ARTIST).await,
            Err(SpotifyError::Auth(_))
        ));
    });
    let calls = server.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains("/top-tracks?market=from_token"));
    assert!(calls[1].ends_with("/api/token"));
}

#[test]
fn a_long_rate_limit_is_preserved_and_prevents_an_immediate_retry() {
    let server = Server::new();
    {
        let mut state = server.fake().state.lock().unwrap();
        state.rate_limit_artists = 1;
        state.artist_retry_after = Some(3600);
    }
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        for _ in 0..2 {
            assert!(matches!(
                resolve(&mut session, &cx, ARTIST).await,
                Err(SpotifyError::Api { status: 429, .. })
            ));
        }
    });
    assert_eq!(
        server.calls().len(),
        1,
        "the session retains Spotify's cooldown"
    );
}

#[test]
fn a_transport_error_is_preserved_without_entering_catalog_fallback() {
    let server = Server::new();
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut endpoints = server.fake().endpoints();
        // An invalid authority fails in the real HTTP client without a
        // network dependency, a retry delay or any possibility of token use.
        endpoints.api = "http://[".into();
        let mut session = server.session(&cx, true).with_endpoints(endpoints);
        assert!(matches!(
            resolve(&mut session, &cx, ARTIST).await,
            Err(SpotifyError::Http(_))
        ));
    });
    assert!(server.calls().is_empty());
}

#[test]
fn a_malformed_later_catalog_track_cannot_return_the_earlier_valid_sample() {
    let server = Server::new();
    server.refused_top(403);
    server.albums(&[album(1), album(2)]);
    server.tracks(1, &[track(1)]);
    let mut malformed = track(2);
    malformed["uri"] = format!("spotify:track:{}", track_id(3)).into();
    server.tracks(2, &[malformed]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        assert!(matches!(
            resolve(&mut session, &cx, ARTIST).await,
            Err(SpotifyError::Decode(_))
        ));
    });
    assert_eq!(server.calls().len(), 4);
}

#[test]
fn sparse_unavailable_rankings_keep_later_playable_tracks_in_provider_order() {
    let server = Server::new();
    server.top(&[
        json!({ "uri": format!("spotify:track:{}", track_id(1)), "is_playable": false }),
        track(3),
        json!({ "uri": format!("spotify:track:{}", track_id(4)),
            "restrictions": { "reason": "market" } }),
        track(2),
        json!({ "uri": format!("spotify:track:{}", track_id(5)),
            "album": { "restrictions": { "reason": "product" } } }),
    ]);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.source, SelectionSource::TopTracks);
        assert_eq!(
            selected
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(3), Some(2)]
        );
    });
    assert_eq!(server.calls().len(), 1);
}

#[test]
fn sparse_unavailable_rankings_fall_back_and_catalog_offsets_count_denied_rows() {
    let server = Server::new();
    server.top(&[
        json!({ "uri": format!("spotify:track:{}", track_id(1)), "is_playable": false }),
        json!({ "uri": format!("spotify:track:{}", track_id(2)),
            "restrictions": { "reason": "market" } }),
    ]);
    server.albums(&[album(1)]);
    server.track_page(
        1,
        0,
        4,
        &[
            json!({ "uri": format!("spotify:track:{}", track_id(10)), "is_playable": false }),
            json!({ "uri": format!("spotify:track:{}", track_id(11)),
            "restrictions": { "reason": "product" } }),
        ],
    );
    server.track_page(
        1,
        2,
        4,
        &[
            json!({ "uri": format!("spotify:track:{}", track_id(12)), "is_playable": false }),
            track(4),
        ],
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, true);
        let selected = resolve(&mut session, &cx, ARTIST).await.unwrap();
        assert_eq!(selected.source, SelectionSource::CatalogSample);
        assert_eq!(selected.albums_read, 1);
        assert_eq!(selected.tracks.len(), 1);
        assert_eq!(
            selected.tracks[0].source_uri,
            format!("spotify:track:{}", track_id(4))
        );
    });
    let calls = server.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[3].contains("offset=2"));
    assert!(calls.iter().all(|call| !call.contains("never-follow")));
}
