//! Songs keep their artist's identity through selection, cache rebuilds and
//! feedback, while old name-based records and explicit name preferences work.

use std::collections::HashSet;

use fsonos_core::store::{MemStore, Store};

use crate::cache::{apply_library_read, pool_from_store};
use crate::classical::CandidatePool;
use crate::dj::{DjConfig, Factor, PickContext, PlannedWork, PlayRecord, Rng, WorkPool, pick_next};
use crate::feedback::{EXCLUSION_SECS, FeedbackModel, FeedbackSignal, Signal};
use crate::library::LibraryItem;
use crate::prefs::{Items, Preferences};
use crate::steer::{DjConstraints, Moods, Steer};
use crate::test_shelf::{MIDNIGHT, works_of};

fn song(track: &str, title: &str, artist: &str, id: Option<&str>) -> LibraryItem {
    LibraryItem {
        source_uri: format!("spotify:track:{track}"),
        title: title.into(),
        artists: vec![artist.into()],
        artist_id: id.map(str::to_owned),
        album: Some(format!("Synthetic album {track}")),
        album_uri: Some(format!("spotify:album:{track}")),
        duration_secs: Some(180),
        ..LibraryItem::default()
    }
}

fn namesakes() -> Vec<LibraryItem> {
    vec![
        song(
            "first",
            "Harbor Lights",
            "Synthetic Namesake",
            Some("first"),
        ),
        song(
            "second",
            "Harbor Lights",
            "Synthetic Namesake",
            Some("second"),
        ),
    ]
}

fn chosen<'p>(pool: &'p WorkPool, context: &PickContext<'_>, seed: u64) -> PlannedWork<'p> {
    pick_next(pool, context, &DjConfig::default(), &mut Rng::new(seed)).unwrap()
}

#[test]
fn song_identity_distinguishes_namesakes_but_survives_artist_renames_and_editions() {
    let mut tracks = namesakes();
    tracks.extend([
        song(
            "remaster",
            "Harbor Lights - Remastered 2011",
            "Synthetic Namesake",
            Some("first"),
        ),
        song(
            "renamed",
            "Harbor Lights",
            "Synthetic New Name",
            Some("first"),
        ),
        song("unknown", "Harbor Lights", "Synthetic Namesake", None),
        song("blank", "Harbor Lights", "Synthetic Namesake", Some(" ")),
    ]);
    let candidates = CandidatePool::build(&tracks);
    assert_eq!(candidates.composer_size("spotify:artist:first"), 3);
    assert_eq!(candidates.composer_size("spotify:artist:second"), 1);
    assert_eq!(candidates.composer_size("synthetic namesake"), 2);
    let pool = works_of(&tracks);
    let works = pool.works();
    assert_eq!(works[0].composer, "Synthetic Namesake");
    assert_eq!(works[0].work_key, "spotify:artist:first|harbor lights");
    assert_ne!(works[0].work_key, works[1].work_key);
    assert_eq!(works[0].work_key, works[2].work_key);
    assert_eq!(works[0].work_key, works[3].work_key);
    assert_eq!(works[4].work_key, "synthetic namesake|harbor lights");
    assert_eq!(works[4].work_key, works[5].work_key);
    assert!(works[0].matches_work_key(&works[4].work_key));
    assert!(!works[0].matches_work_key(&works[1].work_key));
}

#[test]
fn classical_composer_and_work_identity_do_not_follow_spotify_performer_ids() {
    let tracks: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|id| {
            song(
                id,
                "Piano Sonata No. 1: I. Allegro",
                "Ludwig van Beethoven",
                Some(id),
            )
        })
        .collect();
    let pool = works_of(&tracks);
    assert_eq!(pool.len(), 2);
    assert!(pool.works().iter().all(|work| work.is_classical()));
    assert_eq!(pool.works()[0].composer_key(), "ludwig van beethoven");
    assert_eq!(pool.works()[0].work_key, pool.works()[1].work_key);
    assert!(pool.works()[0].legacy_song_keys().is_none());
}

#[test]
fn namesake_songs_do_not_inherit_another_artists_local_or_household_cooldown() {
    let mut tracks = namesakes();
    tracks.extend([
        song(
            "edition",
            "Harbor Lights - Remastered 2011",
            "Synthetic Namesake",
            Some("first"),
        ),
        song("other", "Another Song", "Synthetic Namesake", Some("first")),
    ]);
    let pool = works_of(&tracks);
    let local = [PlayRecord::at(&tracks[0].source_uri, MIDNIGHT)];
    let elsewhere = [
        local[0].clone(),
        PlayRecord::at(&tracks[3].source_uri, MIDNIGHT),
    ];
    let contexts = [
        PickContext {
            history: &local,
            now: Some(MIDNIGHT + 1),
            ..PickContext::default()
        },
        PickContext {
            elsewhere: &elsewhere,
            now: Some(MIDNIGHT + 1),
            ..PickContext::default()
        },
    ];
    for context in contexts {
        for seed in 0..64 {
            let picked =
                pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(seed)).unwrap();
            assert_eq!(picked.movements[0].track.source_uri, tracks[1].source_uri);
            assert!(!picked.reason.has(Factor::Rotation));
            assert!(!picked.reason.has(Factor::ArtistSpacing));
            assert!(!picked.reason.has(Factor::Recency));
        }
    }
}

#[test]
fn extra_editions_do_not_take_a_namesake_songs_share_of_selection() {
    let mut tracks = namesakes();
    let base = works_of(&tracks);
    for edition in 0..31 {
        tracks.push(song(
            &format!("edition{edition}"),
            "Harbor Lights",
            "Synthetic Namesake",
            Some("first"),
        ));
    }
    let expanded = works_of(&tracks);
    let mut selected = HashSet::new();
    for seed in 0..256 {
        let expected = chosen(&base, &PickContext::default(), seed);
        let actual = chosen(&expanded, &PickContext::default(), seed);
        let second_artist =
            |pick: &PlannedWork<'_>| pick.movements[0].track.source_uri == "spotify:track:second";
        assert_eq!(
            second_artist(&actual),
            second_artist(&expected),
            "seed {seed}"
        );
        assert!(
            !actual.reason.has(Factor::ArtistBalance),
            "one distinct song each"
        );
        selected.insert(second_artist(&actual));
    }
    assert_eq!(
        selected.len(),
        2,
        "both namesakes have their own selection vote"
    );
}

#[test]
fn manual_name_preferences_and_steering_keep_their_existing_meaning() {
    let mut tracks = namesakes();
    tracks.push(song(
        "unrelated",
        "Other Music",
        "Synthetic Stranger",
        Some("third"),
    ));
    let pool = works_of(&tracks);
    let moods = Moods::builtin();
    let banned = pool.clone().with_preferences(
        Preferences {
            ban: Items {
                artists: vec!["Synthetic Namesake".into()],
                ..Items::default()
            },
            ..Preferences::default()
        },
        &moods,
    );
    let precise = pool.clone().with_preferences(
        Preferences {
            ban: Items {
                tracks: vec![tracks[0].source_uri.clone()],
                ..Items::default()
            },
            ..Preferences::default()
        },
        &moods,
    );
    let steer = Steer {
        mood: None,
        constraints: DjConstraints {
            include_artists: vec!["Synthetic Namesake".into()],
            strict: true,
            ..DjConstraints::default()
        },
    };
    let context = PickContext {
        steer: Some(&steer),
        ..PickContext::default()
    };
    let mut steered = HashSet::new();
    let mut precise_choices = HashSet::new();
    for seed in 0..64 {
        assert_eq!(
            chosen(&banned, &PickContext::default(), seed)
                .work
                .composer_key(),
            "spotify:artist:third"
        );
        steered.insert(chosen(&pool, &context, seed).work.composer_key());
        let precise_pick = chosen(&precise, &PickContext::default(), seed);
        assert_ne!(precise_pick.work.composer_key(), "spotify:artist:first");
        precise_choices.insert(precise_pick.work.composer_key());
    }
    assert_eq!(
        steered.len(),
        2,
        "an explicit name request still matches both namesakes"
    );
    assert_eq!(
        precise_choices.len(),
        2,
        "a track URI ban leaves the namesake and unrelated artist selectable"
    );
}

#[test]
fn new_feedback_follows_artist_ids_without_reaching_namesakes_or_unknown_ids() {
    let mut tracks = namesakes();
    tracks.extend([
        song("unknown", "Harbor Lights", "Synthetic Namesake", None),
        song(
            "renamed",
            "Harbor Lights",
            "Synthetic New Name",
            Some("first"),
        ),
        song("other", "Another Song", "Synthetic New Name", Some("first")),
    ]);
    let pool = works_of(&tracks);
    let works = pool.works();
    let liked = FeedbackSignal::about(&works[0], Signal::Like, MIDNIGHT);
    let model = FeedbackModel::from_signals(std::slice::from_ref(&liked), MIDNIGHT);
    assert_eq!(model.multiplier_pm(&works[0]), 1600);
    assert_eq!(model.multiplier_pm(&works[1]), 1000);
    assert_eq!(model.multiplier_pm(&works[2]), 1000);
    assert_eq!(
        model.multiplier_pm(&works[3]),
        1600,
        "renamed artist, same song"
    );
    assert_eq!(
        model.multiplier_pm(&works[4]),
        1414,
        "renamed artist, another song"
    );
    assert_eq!(liked.artist_key.as_deref(), Some("spotify:artist:first"));
    assert_eq!(liked.composer_key, None);
    assert_eq!(FeedbackSignal::from_store(&liked.to_store()), Some(liked));
}

fn work_signal(key: &str, signal: Signal, at: i64) -> FeedbackSignal {
    FeedbackSignal {
        at,
        work_key: Some(key.into()),
        composer_key: None,
        performer: None,
        artist_key: None,
        album_key: None,
        genres: Vec::new(),
        signal,
    }
}

#[test]
fn legacy_feedback_combines_with_new_evidence_before_each_factor_is_clamped() {
    let pool = works_of(&namesakes());
    let first = &pool.works()[0];
    let second = &pool.works()[1];
    let (legacy_artist, legacy_work) = first.legacy_song_keys().unwrap();
    // Exercise the work, modern artist-name and oldest composer-name song
    // formats. Three old likes and three new dislikes should cancel exactly.
    for dimension in ["work", "artist", "old-composer"] {
        let mut old = work_signal(&legacy_work, Signal::Like, MIDNIGHT);
        let mut new = work_signal(&first.work_key, Signal::Dislike, MIDNIGHT);
        if dimension != "work" {
            old.work_key = None;
            new.work_key = None;
            new.artist_key = Some(first.composer_key().into());
            if dimension == "artist" {
                old.artist_key = Some(legacy_artist.clone());
            } else {
                old.composer_key = Some(legacy_artist.clone());
            }
        }
        let signals = [old.clone(), old.clone(), old, new.clone(), new.clone(), new];
        let model = FeedbackModel::from_signals(&signals, MIDNIGHT);
        assert_eq!(model.multiplier_pm(first), 1000, "{dimension}");
        assert_eq!(
            model.multiplier_pm(second),
            1600,
            "old name-only evidence retains its original broad meaning: {dimension}"
        );
    }
    // Unchanged name keys must be looked up only once, not treated as both
    // canonical and legacy evidence.
    let unknown = works_of(&[song("unknown", "Harbor Lights", "Synthetic Namesake", None)]);
    let work = &unknown.works()[0];
    let model = FeedbackModel::from_signals(
        &[work_signal(&work.work_key, Signal::Like, MIDNIGHT)],
        MIDNIGHT,
    );
    assert_eq!(model.multiplier_pm(work), 1414);
}

#[test]
fn dislike_exclusions_combine_old_and_new_keys_only_for_the_applicable_identity() {
    let pool = works_of(&namesakes());
    let first = &pool.works()[0];
    let second = &pool.works()[1];
    let (_, legacy) = first.legacy_song_keys().unwrap();
    let dislike = |key: &str, at| work_signal(key, Signal::Dislike, MIDNIGHT + at);
    for reverse in [false, true] {
        let mut signals = vec![dislike(&legacy, 0), dislike(&first.work_key, 10)];
        if reverse {
            signals.reverse();
        }
        let model = FeedbackModel::from_signals(&signals, MIDNIGHT + 10);
        assert!(model.excludes(first));
        assert!(
            !model.excludes(second),
            "the namesake has only one old dislike"
        );
        assert!(
            !FeedbackModel::from_signals(&signals, MIDNIGHT + 10 + EXCLUSION_SECS).excludes(first)
        );
    }
    let twice_new = FeedbackModel::from_signals(
        &[dislike(&first.work_key, 0), dislike(&first.work_key, 10)],
        MIDNIGHT + 10,
    );
    assert!(twice_new.excludes(first));
    assert!(!twice_new.excludes(second));
    let twice_old =
        FeedbackModel::from_signals(&[dislike(&legacy, 0), dislike(&legacy, 10)], MIDNIGHT + 10);
    assert!(
        twice_old.excludes(first) && twice_old.excludes(second),
        "preserve existing name-only exclusions"
    );
    let apart = FeedbackModel::from_signals(
        &[
            dislike(&legacy, 0),
            dislike(&first.work_key, EXCLUSION_SECS),
        ],
        MIDNIGHT + EXCLUSION_SECS,
    );
    assert!(
        !apart.excludes(first),
        "exactly 180 days apart never forms a pair"
    );
}

#[test]
fn cached_artist_ids_rebuild_distinct_songs_even_with_old_stored_work_keys() {
    let tracks = namesakes();
    let mut store = MemStore::default();
    apply_library_read(&mut store, &tracks).unwrap();
    let mut rows = store.library().unwrap();
    assert_ne!(rows[0].artist_id, rows[1].artist_id);
    assert_ne!(rows[0].work_key, rows[1].work_key);
    for row in &mut rows {
        row.work_key = Some("synthetic namesake|harbor lights".into());
    }
    store.upsert_library(&rows).unwrap();
    let rebuilt = pool_from_store(&store).unwrap();
    let fresh = CandidatePool::build(&tracks);
    for track in fresh.tracks() {
        assert_eq!(rebuilt.get(&track.track.source_uri).unwrap(), track);
    }
}

#[test]
fn an_artist_uri_steers_one_namesake_and_overrides_only_its_ban() {
    let mut tracks = namesakes();
    tracks.push(song("renamed", "New music", "New credit", Some("first")));
    tracks.push(song("legacy", "Old music", "Synthetic Namesake", None));
    let mut prefs = Preferences::default();
    let moods = Moods::builtin();
    prefs
        .add("ban.artists", "Synthetic Namesake", &moods)
        .unwrap();
    prefs
        .add("favor.artists", "spotify:artist:first", &moods)
        .unwrap();
    let pool = works_of(&tracks).with_preferences(prefs, &moods);
    assert!(pool.verdict(0).favored && pool.verdict(0).banned);
    assert!(!pool.verdict(1).favored && pool.verdict(1).banned);
    assert!(pool.verdict(2).favored && !pool.verdict(2).banned);
    assert!(!pool.verdict(3).favored && pool.verdict(3).banned);

    let mut select = Steer {
        mood: None,
        constraints: DjConstraints {
            include_artists: vec!["spotify:artist:first".into()],
            strict: true,
            ..DjConstraints::default()
        },
    };
    let picked: HashSet<_> = (0..64)
        .map(|seed| {
            let ctx = PickContext {
                steer: Some(&select),
                ..PickContext::default()
            };
            chosen(&pool, &ctx, seed).movements[0]
                .track
                .source_uri
                .as_str()
        })
        .collect();
    assert_eq!(
        picked,
        HashSet::from(["spotify:track:first", "spotify:track:renamed"])
    );
    select.constraints.exclude_artists = select.constraints.include_artists.clone();
    let ctx = PickContext {
        steer: Some(&select),
        ..PickContext::default()
    };
    assert!(pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(7)).is_none());
}

#[test]
fn exact_artist_selectors_follow_classical_credits_across_movements() {
    let mut movements = [
        song(
            "first",
            "Piano Sonata No. 1: I. Allegro",
            "Ludwig van Beethoven",
            Some("First"),
        ),
        song(
            "second",
            "Piano Sonata No. 1: II. Adagio",
            "Ludwig van Beethoven",
            Some("Second"),
        ),
    ];
    for (index, item) in movements.iter_mut().enumerate() {
        item.album_uri = Some("spotify:album:one".into());
        item.track_number = Some(u32::try_from(index + 1).unwrap());
    }
    let pool = works_of(&movements);
    assert_eq!(pool.len(), 1);
    let work = &pool.works()[0];
    assert_eq!(work.composer_key(), "ludwig van beethoven");
    assert_eq!(work.movements.len(), 2);
    for id in ["First", "Second", "second", "absent"] {
        let mut prefs = Preferences::default();
        prefs
            .add(
                "avoid.artists",
                &format!("spotify:artist:{id}"),
                &Moods::builtin(),
            )
            .unwrap();
        assert_eq!(
            prefs.verdict(work, "", &Moods::builtin()).avoided,
            matches!(id, "First" | "Second")
        );
    }
}

#[test]
fn exact_spotify_preferences_preserve_case_on_save_conflict_and_remove() {
    let moods = Moods::builtin();
    for (field, kind) in [
        ("artists", "artist"),
        ("albums", "album"),
        ("tracks", "track"),
    ] {
        let pin = format!("pin.{field}");
        let ban = format!("ban.{field}");
        let upper = format!("spotify:{kind}:AbC");
        let lower = format!("spotify:{kind}:abc");
        let mut prefs = Preferences::default();
        prefs.add(&pin, &upper, &moods).unwrap();
        prefs.add(&pin, &lower, &moods).unwrap();
        assert!(prefs.remove(&pin, Some(&lower)).unwrap());
        assert!(!prefs.remove(&pin, Some(&lower)).unwrap());
        prefs.add(&ban, &lower, &moods).unwrap();
        assert!(prefs.add(&ban, &upper, &moods).is_err());
        let accepted = Preferences::parse(&prefs.to_toml().unwrap(), "prefs", &moods).unwrap();
        assert_eq!(accepted, prefs);
    }
}
