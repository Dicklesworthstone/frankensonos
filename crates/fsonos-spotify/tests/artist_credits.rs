//! Artist selectors retain every observed credit through JSON, library caches,
//! duplicate merging and whole-work completion. Every identity is synthetic.

use fsonos_core::store::{AlbumTrack, MemStore, Store};
use fsonos_spotify::cache::{from_entry, to_entry};
use fsonos_spotify::classical::CandidatePool;
use fsonos_spotify::client::{Album, FullTrack, SimplifiedTrack};
use fsonos_spotify::dj::{DjConfig, PickContext, Rng, WorkPool, pick_next};
use fsonos_spotify::expand::expand_work;
use fsonos_spotify::library::{LibraryItem, Origin};
use fsonos_spotify::prefs::Preferences;
use fsonos_spotify::steer::{DjConstraints, Moods, Steer, admits, haystack};
use serde_json::json;

const LEAD: &str = "0000000000000000000001";
const GUEST: &str = "0000000000000000000002";
const NAMESAKE: &str = "0000000000000000000003";
const ALBUM: &str = "spotify:album:0000000000000000000004";

fn item(n: u32, credits: &[(&str, Option<&str>)]) -> LibraryItem {
    let track: FullTrack = serde_json::from_value(json!({
        "id": format!("{n:022}"), "uri": format!("spotify:track:{n:022}"),
        "name": format!("Synthetic song {n}"),
        "artists": credits.iter().map(|(name, id)| json!({"name": name, "id": id})).collect::<Vec<_>>(),
        "album": {"id": "0000000000000000000004", "uri": ALBUM, "name": "Synthetic album"},
        "duration_ms": 180_000, "disc_number": 1, "track_number": n,
        "explicit": false
    })).unwrap();
    track.library_item(Origin::LikedTrack, Some(10)).unwrap()
}

fn reload(items: &[LibraryItem]) -> WorkPool {
    let candidates = CandidatePool::build(items);
    let entries = items
        .iter()
        .map(|item| to_entry(item, candidates.get(&item.source_uri)))
        .collect::<Vec<_>>();
    let mut store = MemStore::default();
    store.upsert_library(&entries).unwrap();
    let reloaded = store
        .library()
        .unwrap()
        .iter()
        .map(from_entry)
        .collect::<Vec<_>>();
    WorkPool::new(&CandidatePool::build(&reloaded))
}

fn request(id: &str, exclude: bool) -> DjConstraints {
    let query = vec![format!("spotify:artist:{id}")];
    DjConstraints {
        include_artists: if exclude { Vec::new() } else { query.clone() },
        exclude_artists: if exclude { query } else { Vec::new() },
        strict: true,
        ..DjConstraints::default()
    }
}

#[test]
fn full_and_album_tracks_preserve_unknown_credit_positions_and_order() {
    let credits = [
        ("Lead", None),
        ("Unidentified guest", None),
        ("Guest", Some(GUEST)),
    ];
    let full = item(1, &credits);
    assert_eq!(full.artist_id, None);
    assert_eq!(full.artist_ids, [None, None, Some(GUEST.into())]);
    assert_eq!(full.credited_artist_ids().collect::<Vec<_>>(), [GUEST]);
    let album: Album = serde_json::from_value(json!({
        "id": "0000000000000000000004", "uri": ALBUM, "name": "Synthetic album",
        "artists": [{"name": "Album credit", "id": LEAD}]
    }))
    .unwrap();
    let track: SimplifiedTrack = serde_json::from_value(json!({
        "id": "0000000000000000000001", "uri": full.source_uri,
        "name": full.title, "explicit": false,
        "artists": credits.iter().map(|(name, id)| json!({"name":name,"id":id})).collect::<Vec<_>>()
    }))
    .unwrap();
    let on_album = album.library_item(&track).unwrap();
    assert_eq!(on_album.artist_ids, full.artist_ids);
    assert_eq!(
        on_album.artist_id, None,
        "an album credit is not a track credit"
    );
    assert_eq!(on_album.artists, full.artists);
}

#[test]
fn cached_guest_ids_support_strict_include_and_exclude_without_namesake_leakage() {
    let tracks = [
        item(1, &[("Lead", Some(LEAD)), ("Same guest name", Some(GUEST))]),
        item(
            2,
            &[("Lead", Some(LEAD)), ("Same guest name", Some(NAMESAKE))],
        ),
        item(3, &[("Lead", Some(LEAD)), ("Same guest name", None)]),
    ];
    let pool = reload(&tracks);
    for (index, work) in pool.works().iter().enumerate() {
        assert_eq!(
            admits(work, &haystack(work), &request(GUEST, false), &[]),
            index == 0
        );
        assert_eq!(
            admits(work, &haystack(work), &request(GUEST, true), &[]),
            index != 0
        );
        assert_eq!(work.composer_key(), format!("spotify:artist:{LEAD}"));
    }
    let steer = Steer {
        mood: None,
        constraints: request(GUEST, false),
    };
    let context = PickContext {
        steer: Some(&steer),
        ..PickContext::default()
    };
    for seed in 0..16 {
        let pick = pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(seed)).unwrap();
        assert_eq!(pick.movements[0].track.source_uri, tracks[0].source_uri);
    }
}

#[test]
fn favor_avoid_pin_and_ban_all_reach_a_cached_guest_by_exact_id() {
    let tracks = [
        item(1, &[("Lead", Some(LEAD)), ("Same name", Some(GUEST))]),
        item(2, &[("Lead", Some(LEAD)), ("Same name", Some(NAMESAKE))]),
    ];
    let pool = reload(&tracks);
    let moods = Moods::builtin();
    for field in [
        "favor.artists",
        "avoid.artists",
        "pin.artists",
        "ban.artists",
    ] {
        let mut prefs = Preferences::default();
        prefs
            .add(field, &format!("spotify:artist:{GUEST}"), &moods)
            .unwrap();
        for (index, work) in pool.works().iter().enumerate() {
            let verdict = prefs.verdict(work, &haystack(work), &moods);
            let matched = match field {
                "favor.artists" => verdict.favored,
                "avoid.artists" => verdict.avoided,
                "pin.artists" => verdict.pinned,
                _ => verdict.banned,
            };
            assert_eq!(matched, index == 0, "{field}");
        }
    }
    let mut prefs = Preferences::default();
    prefs
        .add("ban.artists", &format!("spotify:artist:{GUEST}"), &moods)
        .unwrap();
    let pool = pool.with_preferences(prefs, &moods);
    let normal = pick_next(
        &pool,
        &PickContext::default(),
        &DjConfig::default(),
        &mut Rng::new(1),
    )
    .unwrap();
    assert_eq!(normal.movements[0].track.source_uri, tracks[1].source_uri);
    let steer = Steer {
        mood: None,
        constraints: request(GUEST, false),
    };
    let explicit = pick_next(
        &pool,
        &PickContext {
            steer: Some(&steer),
            ..PickContext::default()
        },
        &DjConfig::default(),
        &mut Rng::new(1),
    )
    .unwrap();
    assert_eq!(
        explicit.movements[0].track.source_uri, tracks[0].source_uri,
        "explicit artist steering retains its precedence"
    );
}

#[test]
fn missing_lead_id_never_promotes_a_guest_into_song_identity() {
    let song = item(1, &[("Lead without ID", None), ("Guest", Some(GUEST))]);
    let pool = reload(&[song]);
    let work = &pool.works()[0];
    assert_eq!(work.composer_key(), "lead without id");
    assert!(admits(work, &haystack(work), &request(GUEST, false), &[]));
    assert_eq!(work.movements[0].lead_artist_id, None);
}

#[test]
fn duplicate_reads_fill_only_matching_credit_slots_and_keep_stronger_metadata() {
    let complete = item(1, &[("Lead", Some(LEAD)), ("Guest", Some(GUEST))]);
    let mut partial = complete.clone();
    partial.artist_ids = vec![Some(LEAD.into()), None];
    partial.origin = Origin::SavedAlbum;
    partial.absorb(&complete);
    assert_eq!(partial.artist_ids, complete.artist_ids);
    assert_eq!(partial.origin, Origin::Both);
    let mut legacy = complete.clone();
    legacy.artist_ids.clear();
    legacy.absorb(&complete);
    assert_eq!(legacy.artist_ids, complete.artist_ids);
    let mut different = complete.clone();
    different.artist_ids[0] = Some(NAMESAKE.into());
    different.artist_id = Some(NAMESAKE.into());
    different.artist_ids[1] = None;
    different.absorb(&complete);
    assert_eq!(different.artist_ids, [Some(NAMESAKE.into()), None]);
    let mut reordered = complete.clone();
    reordered.artists.reverse();
    reordered.artist_ids.clear();
    reordered.artist_id = None;
    reordered.absorb(&complete);
    assert!(reordered.artist_ids.is_empty());
    assert_eq!(reordered.artist_id, None);
}

#[test]
fn old_private_checkpoints_and_cache_rows_keep_only_the_known_lead() {
    let full = item(1, &[("Lead", Some(LEAD)), ("Guest", Some(GUEST))]);
    let mut legacy = serde_json::to_value(&full).unwrap();
    legacy.as_object_mut().unwrap().remove("artist_ids");
    let old: LibraryItem = serde_json::from_value(legacy).unwrap();
    assert!(old.artist_ids.is_empty());
    let pool = reload(&[old]);
    let work = &pool.works()[0];
    assert!(admits(work, &haystack(work), &request(LEAD, false), &[]));
    assert!(!admits(work, &haystack(work), &request(GUEST, false), &[]));
    let named = DjConstraints {
        include_artists: vec!["Guest".into()],
        strict: true,
        ..DjConstraints::default()
    };
    assert!(admits(work, &haystack(work), &named, &[]));
}

#[test]
fn completed_movements_keep_their_own_guest_ids_without_borrowing_the_anchor() {
    let mut held = item(
        1,
        &[
            ("Ludwig van Beethoven", Some(LEAD)),
            ("Opening soloist", Some(GUEST)),
        ],
    );
    held.title = "Piano Sonata No. 1: I. Allegro".into();
    let pool = reload(&[held.clone()]);
    let tracks = vec![
        AlbumTrack {
            disc_number: 1,
            track_number: 1,
            source_uri: held.source_uri.clone(),
            title: held.title.clone(),
            duration_secs: Some(180),
            explicit: Some(false),
            artist_ids: held.artist_ids.clone(),
        },
        AlbumTrack {
            disc_number: 1,
            track_number: 2,
            source_uri: "spotify:track:0000000000000000000002".into(),
            title: "Piano Sonata No. 1: II. Adagio".into(),
            duration_secs: Some(180),
            explicit: Some(false),
            artist_ids: vec![None, Some(NAMESAKE.into())],
        },
    ];
    let mut store = MemStore::default();
    store.save_album_tracks(ALBUM, &tracks, 20).unwrap();
    let cached = store.album_tracks_many(&[ALBUM]).unwrap().pop().unwrap().1;
    let completed = expand_work(&pool.works()[0], &cached.tracks).unwrap();
    assert_eq!(completed.movements.len(), 2);
    assert_eq!(completed.movements[1].lead_artist_id, None);
    assert_eq!(completed.movements[1].artist_ids, [NAMESAKE]);
    assert!(admits(
        &completed,
        &haystack(&completed),
        &request(NAMESAKE, false),
        &[]
    ));
    assert!(!admits(
        &completed,
        &haystack(&completed),
        &request(NAMESAKE, true),
        &[]
    ));
    let mut legacy = cached.tracks;
    legacy[1].artist_ids.clear();
    let completed = expand_work(&pool.works()[0], &legacy).unwrap();
    assert!(completed.movements[1].artist_ids.is_empty());
    assert!(!admits(
        &completed,
        &haystack(&completed),
        &request(NAMESAKE, false),
        &[]
    ));
}
