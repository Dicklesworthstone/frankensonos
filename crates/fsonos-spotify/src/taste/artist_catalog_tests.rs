//! Artist discovery uses the production Session and a real loopback server.

use super::*;
use crate::cache::{sync_library_detailed, works_from_store};
use crate::client::Artist;
use crate::taste::ARTIST_PM;
use fsonos_core::store::LibraryOrigin;

const ARTIST: &str = "CatalogArtistA";
const NAME: &str = "Lantern Coast";
const ALBUM: &str = "CatalogAlbumA";

fn artist(id: &str, name: &str) -> Value {
    json!({ "id": id, "name": name, "genres": ["dream pop"] })
}

fn album(id: &str, artist_id: &str, artist_name: &str) -> Value {
    json!({
        "id": id, "uri": format!("spotify:album:{id}"),
        "name": "Lights Along the Shore", "album_type": "album",
        "artists": [{ "id": artist_id, "name": artist_name }],
        "release_date": "1994-05-17", "total_tracks": 6
    })
}

fn song(number: usize, artist_id: &str, artist_name: &str) -> Value {
    json!({
        "id": format!("CatalogTrack{number}"),
        "uri": format!("spotify:track:CatalogTrack{number}"),
        "name": format!("Song {number}"),
        "artists": [{ "id": artist_id, "name": artist_name }],
        "duration_ms": 210_000, "disc_number": 1, "track_number": number,
        "is_playable": true, "explicit": false
    })
}

fn followed(server: &Server, artists: Vec<Value>) {
    server.set(
        "/v1/me/following",
        json!({ "artists": { "items": artists, "next": null } }),
    );
}

fn catalog(server: &Server, artist_id: &str, artist_name: &str, album_id: &str) {
    server.set(
        &format!("/v1/artists/{artist_id}/albums"),
        page(vec![album(album_id, artist_id, artist_name)], 0, None),
    );
    server.set(
        &format!("/v1/albums/{album_id}/tracks"),
        page(
            (1..=6).map(|n| song(n, artist_id, artist_name)).collect(),
            0,
            None,
        ),
    );
}

fn catalog_page(items: Vec<Value>, offset: u32, total: u32) -> Value {
    json!({
        "items": items, "offset": offset, "limit": 50, "total": total,
        "next": "https://example.invalid/never-request-this-link"
    })
}

fn unavailable_songs(start: usize, count: usize) -> Vec<Value> {
    (start..start + count)
        .map(|number| {
            let mut track = song(number, ARTIST, NAME);
            track["is_playable"] = false.into();
            track
        })
        .collect()
}

#[test]
fn continued_catalog_samples_reach_full_and_background_taste_in_provider_order() {
    for background in [false, true] {
        let server = Server::new();
        followed(&server, vec![artist(ARTIST, NAME)]);
        catalog(&server, ARTIST, NAME, ALBUM);
        let mut first = unavailable_songs(1, 50);
        first[48] = song(50, "SomeoneElse", NAME);
        first[49] = song(50, ARTIST, NAME);
        let mut first = catalog_page(first, 0, 53);
        if !background {
            first["next"] = Value::Null;
        }
        server.set(&format!("/v1/albums/{ALBUM}/tracks?offset=0"), first);
        server.set(
            &format!("/v1/albums/{ALBUM}/tracks?offset=50"),
            catalog_page(
                vec![
                    song(50, ARTIST, NAME),
                    song(51, ARTIST, NAME),
                    song(52, ARTIST, NAME),
                ],
                50,
                53,
            ),
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-follow-read");
            let mut store = MemStore::default();
            let (tracks, read) = if background {
                store.adopt_spotify_library_owner("test-owner").unwrap();
                let owner = store.spotify_library_owner().unwrap().unwrap();
                let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
                let (samples, read) =
                    crate::taste::read_pending_artist_samples(&mut session, &cx, &owner, &artists)
                        .await;
                assert_eq!(samples.successful, [ARTIST]);
                assert!(samples.unread_ids.is_empty());
                (samples.tracks, read)
            } else {
                let (taste, read) = read_taste(&mut session, &cx, &mut store, &[], 0).await;
                assert!(taste.artists_unread.is_empty());
                (taste.tracks, read)
            };
            assert_eq!(read.artist_tracks, 3);
            assert_eq!(
                tracks
                    .iter()
                    .map(|track| track.track_number)
                    .collect::<Vec<_>>(),
                [Some(50), Some(51), Some(52)],
            );
            assert!(read.unavailable.contains("spotify:track:CatalogTrack1"));
            assert!(read.available.contains("spotify:track:CatalogTrack52"));
        });
        let calls = server.calls("/v1/albums/");
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(parameter(&calls[0], "offset").unwrap(), "0");
        assert_eq!(parameter(&calls[1], "offset").unwrap(), "50");
        assert!(calls.iter().all(|call| call.contains("limit=50")
            && call.contains("market=from_token")
            && path(call) == format!("/v1/albums/{ALBUM}/tracks")));
    }
}

#[test]
fn catalog_continuation_reserves_later_albums_within_four_track_pages() {
    let server = Server::new();
    followed(&server, vec![artist(ARTIST, NAME)]);
    server.set(
        &format!("/v1/artists/{ARTIST}/albums"),
        page(
            (1..=4)
                .map(|number| album(&format!("FairAlbum{number}"), ARTIST, NAME))
                .collect(),
            0,
            None,
        ),
    );
    for offset in [0, 50, 100] {
        server.set(
            &format!("/v1/albums/FairAlbum1/tracks?offset={offset}"),
            catalog_page(unavailable_songs(offset as usize + 1, 50), offset, 150),
        );
    }
    server.set(
        "/v1/albums/FairAlbum2/tracks",
        catalog_page(vec![song(151, ARTIST, NAME)], 0, 1),
    );
    server.set(
        "/v1/albums/FairAlbum3/tracks",
        catalog_page(vec![song(152, ARTIST, NAME), song(153, ARTIST, NAME)], 0, 2),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let (taste, read) = read_taste(&mut session, &cx, &mut MemStore::default(), &[], 0).await;
        assert_eq!(read.artist_tracks, 3);
        assert!(taste.artists_unread.is_empty());
        assert_eq!(
            taste
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(151), Some(152), Some(153)],
        );
    });
    let calls = server.calls("/v1/albums/");
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[1].contains("FairAlbum1") && calls[1].contains("offset=50"));
    assert!(calls[2].contains("FairAlbum2") && calls[3].contains("FairAlbum3"));
    assert!(server.calls("/v1/albums/FairAlbum4").is_empty());
}

#[test]
fn invalid_or_failed_catalog_continuations_keep_previous_music_without_partial_samples() {
    for defect in [
        "offset",
        "missing offset",
        "total",
        "limit",
        "oversized",
        "empty",
        "refusal",
    ] {
        let server = Server::new();
        followed(&server, vec![artist(ARTIST, NAME)]);
        catalog(&server, ARTIST, NAME, ALBUM);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut store = MemStore::default();
            let mut session = server.session(&cx, "user-follow-read");
            sync_library_detailed(&mut session, &cx, &mut store)
                .await
                .unwrap();
            let before = store.library().unwrap();
            assert_eq!(before.len(), 3);
            server.set(
                &format!("/v1/albums/{ALBUM}/tracks?offset=0"),
                catalog_page(vec![song(99, ARTIST, NAME)], 0, 3),
            );
            let mut second =
                catalog_page(vec![song(100, ARTIST, NAME), song(101, ARTIST, NAME)], 1, 3);
            match defect {
                "offset" => second["offset"] = json!(0),
                "missing offset" => {
                    second.as_object_mut().unwrap().remove("offset");
                }
                "total" => second["total"] = json!(4),
                "limit" => second["limit"] = json!(1),
                "oversized" => second["items"] = json!(vec![song(100, ARTIST, NAME); 51]),
                "empty" => second["items"] = json!([]),
                "refusal" => {
                    server
                        .state
                        .lock()
                        .unwrap()
                        .refused
                        .insert(format!("/v1/albums/{ALBUM}/tracks?offset=1"), 404);
                }
                _ => unreachable!(),
            }
            server.set(&format!("/v1/albums/{ALBUM}/tracks?offset=1"), second);
            let mut session = server.session(&cx, "user-follow-read");
            let result = sync_library_detailed(&mut session, &cx, &mut store)
                .await
                .unwrap();
            assert_eq!(store.library().unwrap(), before, "{defect}");
            assert_eq!(result.library.retired, 0, "{defect}");
            assert!(!result.notes.is_empty(), "{defect}");
            assert_eq!(
                result.artist_samples.pending, 1,
                "artist must remain retryable: {defect}"
            );
            assert_eq!(result.artist_samples.completed, 0, "{defect}");
        });
        let calls = server.calls("/v1/albums/");
        assert_eq!(calls.len(), 3, "{defect}: {calls:?}");
        assert_eq!(parameter(&calls[2], "offset").unwrap(), "1");
    }
}

#[test]
fn unavailable_top_tracks_use_catalog_for_the_pass_with_full_metadata_and_taste() {
    for status in [403, 404] {
        let server = Server::new();
        let other = "CatalogArtistB";
        followed(
            &server,
            vec![artist(ARTIST, NAME), artist(other, "Dawn Harbor")],
        );
        // The same artist is followed and top: its catalog is read once.
        server.set(
            "/v1/me/top/artists",
            page(vec![artist(ARTIST, NAME)], 0, None),
        );
        server.set("/v1/me/top/tracks", page(Vec::new(), 0, None));
        catalog(&server, ARTIST, NAME, ALBUM);
        catalog(&server, other, "Dawn Harbor", "CatalogAlbumB");
        server
            .state
            .lock()
            .unwrap()
            .refused
            .insert(format!("/v1/artists/{ARTIST}/top-tracks"), status);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-follow-read user-top-read");
            let (taste, read) =
                read_taste(&mut session, &cx, &mut MemStore::default(), &[], 0).await;
            assert!(!read.incomplete(), "{read:?}");
            assert_eq!(read.artist_tracks, 6);
            assert!(read.artist_tracks_unread.is_none());
            assert!(taste.artists_unread.is_empty());
            let mut items = taste.tracks.clone();
            taste.weigh(&mut items);
            let first = &items[0];
            assert_eq!(first.source_uri, "spotify:track:CatalogTrack1");
            assert_eq!(first.artists, [NAME]);
            assert_eq!(first.artist_id.as_deref(), Some(ARTIST));
            assert_eq!(first.album.as_deref(), Some("Lights Along the Shore"));
            assert_eq!(
                first.album_uri.as_deref(),
                Some("spotify:album:CatalogAlbumA")
            );
            assert_eq!(first.album_artists, [NAME]);
            assert_eq!((first.disc_number, first.track_number), (Some(1), Some(1)));
            assert_eq!(first.release_year, Some(1994));
            assert_eq!(first.duration_secs, Some(210));
            assert_eq!(first.origin, Origin::Taste);
            assert_eq!(first.taste_pm, Some(ARTIST_PM * ARTIST_PM / 1000));
        });
        let artist_calls = server.calls("/v1/artists/");
        assert_eq!(artist_calls.len(), 3, "{artist_calls:?}");
        assert_eq!(server.calls("/v1/albums/").len(), 2);
        assert!(
            artist_calls
                .iter()
                .filter(|call| path(call).ends_with("/albums"))
                .all(|call| call.contains("include_groups=album,single")
                    && call.contains("limit=10"))
        );
    }
}

#[test]
fn catalog_sampling_deduplicates_and_skips_unplayable_local_and_other_artists_tracks() {
    let server = Server::new();
    followed(&server, vec![artist(ARTIST, NAME)]);
    catalog(&server, ARTIST, NAME, ALBUM);
    let mut albums: Vec<_> = (0..3)
        .map(|number| {
            let mut restricted = album(&format!("RestrictedAlbum{number}"), ARTIST, NAME);
            restricted["restrictions"] = json!({ "reason": "product" });
            restricted
        })
        .collect();
    albums.push(album(ALBUM, ARTIST, NAME));
    server.set(
        &format!("/v1/artists/{ARTIST}/albums"),
        page(albums, 0, None),
    );
    let mut unavailable = song(1, ARTIST, NAME);
    unavailable["is_playable"] = false.into();
    let mut local = song(2, ARTIST, NAME);
    local["is_local"] = true.into();
    let mut explicit = song(3, ARTIST, NAME);
    explicit["explicit"] = true.into();
    server.set(
        &format!("/v1/albums/{ALBUM}/tracks"),
        page(
            vec![
                unavailable,
                local,
                song(9, "SomeoneElse", "Another Artist"),
                explicit.clone(),
                explicit,
                song(4, ARTIST, NAME),
                song(5, ARTIST, NAME),
                song(6, ARTIST, NAME),
            ],
            0,
            Some("https://example.invalid/do-not-follow".into()),
        ),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let (taste, read) = read_taste(&mut session, &cx, &mut MemStore::default(), &[], 0).await;
        assert_eq!(read.artist_tracks, 3);
        assert!(
            taste.tracks[0].explicit,
            "preferences decide explicit music later"
        );
        assert_eq!(
            taste
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(3), Some(4), Some(5)]
        );
    });
    assert_eq!(server.calls("/v1/albums/").len(), 1);
}

#[test]
fn catalog_reads_at_most_three_unique_credited_albums_without_paging_the_directory() {
    let server = Server::new();
    followed(&server, vec![artist(ARTIST, NAME)]);
    let mut wrong_uri = album("WrongUri", ARTIST, NAME);
    wrong_uri["uri"] = "spotify:album:SomeoneElsesAlbum".into();
    let mut compilation = album("Compilation", ARTIST, NAME);
    compilation["album_type"] = "compilation".into();
    let mut albums = vec![
        album("Uncredited", "OtherArtist", "Other"),
        wrong_uri,
        compilation,
    ];
    for number in 1..=4 {
        let id = format!("BoundedAlbum{number}");
        albums.push(album(&id, ARTIST, NAME));
        if number == 1 {
            albums.push(album(&id, ARTIST, NAME));
        }
        let mut track = song(number, ARTIST, NAME);
        track["is_playable"] = false.into();
        server.set(
            &format!("/v1/albums/{id}/tracks"),
            page(vec![track], 0, None),
        );
    }
    server.set(
        &format!("/v1/artists/{ARTIST}/albums"),
        page(
            albums,
            0,
            Some(format!("{API}/artists/{ARTIST}/albums?offset=10")),
        ),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let (taste, read) = read_taste(&mut session, &cx, &mut MemStore::default(), &[], 0).await;
        assert!(taste.tracks.is_empty());
        assert_eq!(taste.artists_unread, [NAME.to_lowercase()]);
        assert!(read.artist_tracks_unread.is_some());
    });
    assert_eq!(server.calls("/v1/artists/").len(), 2);
    assert_eq!(server.calls("/v1/albums/").len(), 3);
    assert!(server.calls("/v1/albums/BoundedAlbum4").is_empty());
}

#[test]
fn top_tracks_stay_preferred_when_available_and_fill_three_playable_distinct_slots() {
    let server = Server::new();
    let mut unavailable = ranked_song(0, ARTIST, NAME);
    unavailable["is_playable"] = false.into();
    let mut restricted_album = ranked_song(8, ARTIST, NAME);
    restricted_album["album"]["restrictions"] = json!({ "reason": "market" });
    let mut missing_credit = ranked_song(9, ARTIST, NAME);
    missing_credit["artists"][0]
        .as_object_mut()
        .unwrap()
        .remove("id");
    let mut guest = ranked_song(2, ARTIST, NAME);
    guest["artists"] = json!([
        { "id": "GuestLead", "name": "Harbor Guest" },
        { "id": ARTIST, "name": NAME }
    ]);
    server.set(
        &format!("/v1/artists/{ARTIST}/top-tracks"),
        json!({ "tracks": [
            unavailable, restricted_album, missing_credit,
            ranked_song(1, "NamesakeArtist", NAME),
            ranked_song(1, ARTIST, NAME), ranked_song(1, ARTIST, NAME),
            guest, ranked_song(3, ARTIST, NAME), ranked_song(4, ARTIST, NAME)
        ] }),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let mut read = TasteRead::default();
        let artist: Artist = serde_json::from_value(artist(ARTIST, NAME)).unwrap();
        let mut reader = Reader {
            session: &mut session,
            cx: &cx,
            read: &mut read,
            owner: None,
            receipt: None,
            cache_genres: true,
        };
        let samples = reader.artist_tracks(&[&artist]).await;
        assert_eq!(samples.tracks.len(), 3);
        assert!(samples.unread_names.is_empty() && samples.unread_ids.is_empty());
        assert_eq!(samples.last_attempted.as_deref(), Some(ARTIST));
        assert_eq!(
            samples
                .tracks
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3)]
        );
        assert_eq!(samples.tracks[0].artist_id.as_deref(), Some(ARTIST));
        assert_eq!(samples.tracks[1].artist_id.as_deref(), Some("GuestLead"));
        assert_eq!(samples.tracks[1].artists, ["Harbor Guest", NAME]);
        assert_eq!(samples.successful, [ARTIST]);
        assert_eq!(read.artist_reads, 1);
        assert!(read.artist_tracks_unread.is_none());
        assert_eq!(read.available.len(), 3);
        assert!(!read.available.contains("spotify:track:CatalogTrack9"));
        assert!(read.unavailable.contains("spotify:track:CatalogTrack0"));
        assert!(read.unavailable.contains("spotify:track:CatalogTrack8"));
    });
    assert_eq!(server.calls("/v1/").len(), 1);
}

#[test]
fn one_missing_artist_does_not_starve_later_followed_artists() {
    let server = Server::new();
    followed(
        &server,
        vec![
            artist("MissingArtist", "Missing Artist"),
            artist(ARTIST, NAME),
        ],
    );
    catalog(&server, ARTIST, NAME, ALBUM);
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let (taste, read) = read_taste(&mut session, &cx, &mut MemStore::default(), &[], 0).await;
        assert_eq!(read.artist_tracks, 3);
        assert_eq!(taste.artists_unread, ["missing artist"]);
        assert!(read.artist_tracks_unread.is_some());
        assert!(
            taste
                .tracks
                .iter()
                .all(|track| track.artist_id.as_deref() == Some(ARTIST))
        );
    });
    assert!(
        server
            .calls("/v1/artists/")
            .iter()
            .any(|call| call.contains(&format!("/{ARTIST}/albums")))
    );
}

#[test]
fn failed_catalog_refreshes_retain_previous_artist_music_and_rate_limits_stop_requests() {
    for status in [403, 404, 429, 503] {
        let server = Server::new();
        followed(&server, vec![artist(ARTIST, NAME)]);
        catalog(&server, ARTIST, NAME, ALBUM);
        let lead = "CatalogCollaborator";
        let lead_name = "Harbor Guest";
        server.set(&format!("/v1/artists/{lead}"), artist(lead, lead_name));
        let mut tracks: Vec<Value> = (1..=6).map(|n| song(n, ARTIST, NAME)).collect();
        tracks[0]["artists"] = json!([
            { "id": lead, "name": lead_name },
            { "id": ARTIST, "name": NAME }
        ]);
        server.set(&format!("/v1/albums/{ALBUM}/tracks"), page(tracks, 0, None));
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut store = MemStore::default();
            let mut session = server.session(&cx, "user-follow-read");
            sync_library_detailed(&mut session, &cx, &mut store)
                .await
                .unwrap();
            let before = store.library().unwrap();
            assert_eq!(before.len(), 3);
            for entry in &before {
                let credits = crate::library::split_artists(entry.track.artist.as_deref().unwrap());
                if entry.track.source_uri == "spotify:track:CatalogTrack1" {
                    assert_eq!(credits, [lead_name, NAME], "preserve the lead and guest");
                } else {
                    assert_eq!(credits, [NAME], "single-artist music also stays");
                }
            }
            assert!(
                before
                    .iter()
                    .all(|entry| entry.origin == LibraryOrigin::Taste)
            );
            let calls = server.calls("/v1/").len();
            server
                .state
                .lock()
                .unwrap()
                .refused
                .insert(format!("/v1/albums/{ALBUM}/tracks"), status);
            let mut session = server.session(&cx, "user-follow-read");
            let result = sync_library_detailed(&mut session, &cx, &mut store)
                .await
                .unwrap();
            assert_eq!(store.library().unwrap(), before, "status {status}");
            assert_eq!(result.library.retired, 0);
            assert!(!result.notes.is_empty());
            if status == 429 {
                assert!(result.playlists.retry_after_secs > 0);
                let observed = server.calls("/v1/");
                let attempted: Vec<_> = observed[calls..].iter().map(|call| path(call)).collect();
                // Account proof precedes the library and taste reads. The
                // catalog's refused track page must still be the final request.
                let top = format!("/v1/artists/{ARTIST}/top-tracks");
                let albums = format!("/v1/artists/{ARTIST}/albums");
                let limited = format!("/v1/albums/{ALBUM}/tracks");
                assert_eq!(
                    attempted,
                    [
                        "/v1/me",
                        "/v1/me/albums",
                        "/v1/me/tracks",
                        "/v1/me/following",
                        top.as_str(),
                        albums.as_str(),
                        limited.as_str(),
                    ]
                );
                assert!(matches!(
                    session.read_owner(&cx).await,
                    Err(crate::SpotifyError::Api { status: 429, .. })
                ));
                assert_eq!(
                    server.calls("/v1/"),
                    observed,
                    "even a fresh identity check must honor the existing cooldown"
                );
            }
        });
    }
}

#[test]
fn a_catalog_movement_enters_the_normal_whole_work_completion_path() {
    let server = Server::new();
    let name = "Ludwig van Beethoven";
    let mut composer = artist(ARTIST, name);
    composer["genres"] = json!(["classical"]);
    followed(&server, vec![composer]);
    let mut recording = album(ALBUM, ARTIST, name);
    recording["name"] = "Beethoven: Symphony No. 5".into();
    recording["total_tracks"] = 4.into();
    server.set(
        &format!("/v1/artists/{ARTIST}/albums"),
        page(vec![recording], 0, None),
    );
    let movements = [
        "I. Allegro con brio",
        "II. Andante con moto",
        "III. Allegro",
        "IV. Allegro",
    ];
    let tracks = movements
        .iter()
        .enumerate()
        .map(|(index, movement)| {
            let mut track = song(index + 1, ARTIST, name);
            track["name"] = format!("Symphony No. 5 in C Minor, Op. 67: {movement}").into();
            track
        })
        .collect::<Vec<_>>();
    server.set(
        &format!("/v1/albums/{ALBUM}/tracks"),
        json!({ "items": tracks, "offset": 0, "total": 4, "next": null }),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let mut store = MemStore::default();
        let result = sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert_eq!(
            result.library.tracks, 3,
            "the catalog contribution is bounded"
        );
        let works = works_from_store(&store).unwrap();
        assert_eq!(works.works().len(), 1);
        let work = &works.works()[0];
        assert_eq!(
            work.movements.len(),
            4,
            "all movements of the recording play together"
        );
        assert_eq!(
            work.movements
                .iter()
                .map(|track| track.track_number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3), Some(4)]
        );
        assert!(work.movements[3].expanded);
    });
}

fn ranked_song(number: usize, artist_id: &str, artist_name: &str) -> Value {
    let mut track = song(number, artist_id, artist_name);
    track["album"] = album(ALBUM, artist_id, artist_name);
    track
}

#[test]
fn empty_or_unusable_rankings_sample_catalog_in_full_and_background_reads() {
    for background in [false, true] {
        for kind in [
            "empty",
            "unplayable",
            "track restriction",
            "album restriction",
            "local",
            "namesake",
            "missing artist id",
            "album credit only",
        ] {
            let server = Server::new();
            followed(&server, vec![artist(ARTIST, NAME)]);
            catalog(&server, ARTIST, NAME, ALBUM);
            let mut unavailable = ranked_song(99, ARTIST, NAME);
            match kind {
                "unplayable" => unavailable["is_playable"] = json!(false),
                "track restriction" => {
                    unavailable["restrictions"] = json!({ "reason": "market" });
                }
                "album restriction" => {
                    unavailable["album"]["restrictions"] = json!({ "reason": "product" });
                }
                "local" => unavailable["is_local"] = json!(true),
                "namesake" => unavailable["artists"][0]["id"] = json!("NamesakeArtist"),
                "missing artist id" => {
                    unavailable["artists"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("id");
                }
                "album credit only" => unavailable["artists"] = json!([]),
                _ => {}
            }
            let ranking = if kind == "empty" {
                Vec::new()
            } else {
                vec![unavailable]
            };
            server.set(
                &format!("/v1/artists/{ARTIST}/top-tracks"),
                json!({ "tracks": ranking }),
            );
            runtime().block_on(async {
                let cx = Cx::current().unwrap();
                let mut session = server.session(&cx, "user-follow-read");
                let mut store = MemStore::default();
                let (tracks, read) = if background {
                    store.adopt_spotify_library_owner("test-owner").unwrap();
                    let owner = store.spotify_library_owner().unwrap().unwrap();
                    let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
                    let (samples, read) = crate::taste::read_pending_artist_samples(
                        &mut session,
                        &cx,
                        &owner,
                        &artists,
                    )
                    .await;
                    assert_eq!(samples.successful, [ARTIST]);
                    assert!(samples.unread_ids.is_empty());
                    (samples.tracks, read)
                } else {
                    let (taste, read) = read_taste(&mut session, &cx, &mut store, &[], 0).await;
                    assert!(taste.artists_unread.is_empty(), "{kind}: {read:?}");
                    (taste.tracks, read)
                };
                assert_eq!(read.artist_tracks, 3, "{kind}");
                assert_eq!(read.artist_reads, 1);
                assert!(read.artist_tracks_unread.is_none());
                assert_eq!(
                    tracks
                        .iter()
                        .map(|track| track.track_number)
                        .collect::<Vec<_>>(),
                    [Some(1), Some(2), Some(3)],
                    "{kind}"
                );
                assert!(
                    tracks
                        .iter()
                        .all(|track| track.artist_id.as_deref() == Some(ARTIST))
                );
                assert_eq!(
                    read.unavailable.contains("spotify:track:CatalogTrack99"),
                    matches!(
                        kind,
                        "unplayable" | "track restriction" | "album restriction"
                    ),
                    "the catalog sample must retain the ranking's denial: {kind}"
                );
                assert!(!read.available.contains("spotify:track:CatalogTrack99"));
            });
            assert_eq!(server.calls("/v1/artists/").len(), 2, "{kind}");
            assert_eq!(server.calls("/v1/albums/").len(), 1, "{kind}");
        }
    }
}

#[test]
fn one_empty_ranking_does_not_disable_later_artists_rankings() {
    let server = Server::new();
    let other = "CatalogArtistB";
    followed(
        &server,
        vec![artist(ARTIST, NAME), artist(other, "Dawn Harbor")],
    );
    catalog(&server, ARTIST, NAME, ALBUM);
    server.set(
        &format!("/v1/artists/{ARTIST}/top-tracks"),
        json!({ "tracks": [] }),
    );
    server.set(
        &format!("/v1/artists/{other}/top-tracks"),
        json!({ "tracks": [
            ranked_song(11, other, "Dawn Harbor"),
            ranked_song(12, other, "Dawn Harbor"),
            ranked_song(13, other, "Dawn Harbor"),
        ] }),
    );
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut session = server.session(&cx, "user-follow-read");
        let mut store = MemStore::default();
        let result = sync_library_detailed(&mut session, &cx, &mut store)
            .await
            .unwrap();
        assert_eq!(result.library.candidates, 6);
        assert_eq!(result.artist_samples.completed, 2);
        assert_eq!(result.artist_samples.pending, 0);
        assert!(
            !result
                .notes
                .iter()
                .any(|note| note.contains("artist tracks not read")),
            "{:?}",
            result.notes
        );
        let rows = store.library().unwrap();
        assert_eq!(
            rows.iter()
                .filter(|row| row.artist_id.as_deref() == Some(other))
                .count(),
            3
        );
        assert!(rows.iter().all(|row| row.taste_weight == Some(ARTIST_PM)));
    });
    let calls = server.calls("/v1/artists/");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].contains(&format!("/{ARTIST}/top-tracks")));
    assert!(calls[1].contains(&format!("/{ARTIST}/albums")));
    assert!(calls[2].contains(&format!("/{other}/top-tracks")));
    assert!(
        server
            .calls(&format!("/v1/artists/{other}/albums"))
            .is_empty()
    );
}

#[test]
fn malformed_rankings_remain_unread_without_catalog_fallback() {
    let mut missing_explicit = ranked_song(99, ARTIST, NAME);
    missing_explicit.as_object_mut().unwrap().remove("explicit");
    let mut invalid_uri = ranked_song(99, ARTIST, NAME);
    invalid_uri["uri"] = json!("spotify:track:");
    let mut wrong_kind = ranked_song(99, ARTIST, NAME);
    wrong_kind["uri"] = json!("spotify:episode:NotAMusicTrack");
    let mut oversized = ranked_song(99, ARTIST, NAME);
    oversized["name"] = json!("x".repeat(16 * 1024 + 1));
    for ranking in [
        json!({}),
        json!({ "tracks": null }),
        json!({ "tracks": {} }),
        json!({ "tracks": [missing_explicit] }),
        json!({ "tracks": [invalid_uri] }),
        json!({ "tracks": [wrong_kind] }),
        json!({ "tracks": [ranked_song(1, ARTIST, NAME), oversized] }),
    ] {
        let server = Server::new();
        catalog(&server, ARTIST, NAME, ALBUM);
        server.set(&format!("/v1/artists/{ARTIST}/top-tracks"), ranking);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-follow-read");
            let mut store = MemStore::default();
            store.adopt_spotify_library_owner("test-owner").unwrap();
            let owner = store.spotify_library_owner().unwrap().unwrap();
            let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
            let (samples, read) =
                crate::taste::read_pending_artist_samples(&mut session, &cx, &owner, &artists)
                    .await;
            assert!(samples.tracks.is_empty());
            assert!(samples.successful.is_empty());
            assert_eq!(samples.unread_ids, [ARTIST]);
            assert_eq!(read.artist_tracks, 0);
            assert!(read.artist_tracks_unread.is_some());
        });
        assert_eq!(server.calls("/v1/artists/").len(), 1);
        assert!(server.calls("/v1/albums/").is_empty());
    }
}

#[test]
fn server_failures_and_cooldowns_do_not_authorize_an_artist_catalog_fallback() {
    for status in [429, 503] {
        let server = Server::new();
        catalog(&server, ARTIST, NAME, ALBUM);
        server
            .state
            .lock()
            .unwrap()
            .refused
            .insert(format!("/v1/artists/{ARTIST}/top-tracks"), status);
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-follow-read");
            let mut store = MemStore::default();
            store.adopt_spotify_library_owner("test-owner").unwrap();
            let owner = store.spotify_library_owner().unwrap().unwrap();
            let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
            let (samples, read) =
                crate::taste::read_pending_artist_samples(&mut session, &cx, &owner, &artists)
                    .await;
            assert!(samples.tracks.is_empty() && samples.successful.is_empty());
            assert_eq!(samples.unread_ids, [ARTIST]);
            assert!(read.artist_tracks_unread.is_some() || read.halted.is_some());
            if status == 429 {
                assert!(session.retry_after_secs() > 0);
                let before = server.calls("/v1/");
                assert!(matches!(
                    session.read_owner(&cx).await,
                    Err(SpotifyError::Api { status: 429, .. })
                ));
                assert_eq!(server.calls("/v1/"), before);
            }
        });
        assert!(
            server
                .calls(&format!("/v1/artists/{ARTIST}/albums"))
                .is_empty()
        );
        assert!(server.calls("/v1/albums/").is_empty());
    }
}

fn sparse_denial(number: usize) -> Value {
    json!({ "uri": format!("spotify:track:CatalogTrack{number}"), "is_playable": false })
}

#[test]
fn sparse_artist_rankings_keep_usable_music_and_denials_in_full_and_background_reads() {
    for background in [false, true] {
        let server = Server::new();
        followed(&server, vec![artist(ARTIST, NAME)]);
        server.set(
            &format!("/v1/artists/{ARTIST}/top-tracks"),
            json!({ "tracks": [
                sparse_denial(99), ranked_song(3, "NamesakeArtist", NAME),
                ranked_song(1, ARTIST, NAME), sparse_denial(98), ranked_song(2, ARTIST, NAME)
            ] }),
        );
        runtime().block_on(async {
            let cx = Cx::current().unwrap();
            let mut session = server.session(&cx, "user-follow-read");
            let mut store = MemStore::default();
            let (tracks, read) = if background {
                store.adopt_spotify_library_owner("test-owner").unwrap();
                let owner = store.spotify_library_owner().unwrap().unwrap();
                let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
                let (samples, read) =
                    crate::taste::read_pending_artist_samples(&mut session, &cx, &owner, &artists)
                        .await;
                assert_eq!(samples.successful, [ARTIST]);
                assert!(samples.unread_ids.is_empty());
                (samples.tracks, read)
            } else {
                let (taste, read) = read_taste(&mut session, &cx, &mut store, &[], 0).await;
                assert!(taste.artists_unread.is_empty(), "{read:?}");
                (taste.tracks, read)
            };
            assert_eq!(read.artist_tracks, 2);
            assert!(read.artist_tracks_unread.is_none(), "{read:?}");
            assert!(!read.available.contains("spotify:track:CatalogTrack3"));
            assert_eq!(
                tracks
                    .iter()
                    .map(|track| track.track_number)
                    .collect::<Vec<_>>(),
                [Some(1), Some(2)]
            );
            for number in [98, 99] {
                assert!(
                    read.unavailable
                        .contains(&format!("spotify:track:CatalogTrack{number}"))
                );
            }
        });
        assert_eq!(server.calls("/v1/artists/").len(), 1);
        assert!(server.calls("/v1/albums/").is_empty());
    }
}

#[test]
fn sparse_artist_denials_allow_catalog_continuation_without_losing_raw_coverage() {
    for background in [false, true] {
        for playable in [false, true] {
            let server = Server::new();
            followed(&server, vec![artist(ARTIST, NAME)]);
            catalog(&server, ARTIST, NAME, ALBUM);
            server.set(
                &format!("/v1/artists/{ARTIST}/top-tracks"),
                json!({ "tracks": [sparse_denial(100)] }),
            );
            server.set(
                &format!("/v1/albums/{ALBUM}/tracks?offset=0"),
                catalog_page(vec![sparse_denial(99), sparse_denial(98)], 0, 5),
            );
            server.set(
                &format!("/v1/albums/{ALBUM}/tracks?offset=2"),
                catalog_page(
                    if playable {
                        vec![
                            song(1, ARTIST, NAME),
                            sparse_denial(97),
                            song(2, ARTIST, NAME),
                        ]
                    } else {
                        vec![sparse_denial(96), sparse_denial(97), sparse_denial(95)]
                    },
                    2,
                    5,
                ),
            );
            runtime().block_on(async {
                let cx = Cx::current().unwrap();
                let mut session = server.session(&cx, "user-follow-read");
                let mut store = MemStore::default();
                let (tracks, read) = if background {
                    store.adopt_spotify_library_owner("test-owner").unwrap();
                    let owner = store.spotify_library_owner().unwrap().unwrap();
                    let artists = [serde_json::from_value::<Artist>(artist(ARTIST, NAME)).unwrap()];
                    let (samples, read) = crate::taste::read_pending_artist_samples(
                        &mut session,
                        &cx,
                        &owner,
                        &artists,
                    )
                    .await;
                    assert_eq!(samples.successful.is_empty(), !playable);
                    assert_eq!(samples.unread_ids.is_empty(), playable);
                    (samples.tracks, read)
                } else {
                    let (taste, read) = read_taste(&mut session, &cx, &mut store, &[], 0).await;
                    assert_eq!(taste.artists_unread.is_empty(), playable);
                    (taste.tracks, read)
                };
                assert_eq!(read.artist_tracks, if playable { 2 } else { 0 });
                assert_eq!(read.artist_tracks_unread.is_some(), !playable);
                if playable {
                    assert_eq!(
                        tracks
                            .iter()
                            .map(|track| track.track_number)
                            .collect::<Vec<_>>(),
                        [Some(1), Some(2)]
                    );
                } else {
                    assert!(tracks.is_empty());
                }
                for number in [97, 98, 99, 100] {
                    assert!(
                        read.unavailable
                            .contains(&format!("spotify:track:CatalogTrack{number}"))
                    );
                }
            });
            let calls = server.calls("/v1/albums/");
            assert_eq!(calls.len(), 2, "{calls:?}");
            assert!(calls[1].contains("offset=2"));
            assert!(server.calls("/never-request-this-link").is_empty());
        }
    }
}
