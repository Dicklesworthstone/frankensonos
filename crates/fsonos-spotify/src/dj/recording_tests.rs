//! Repeat avoidance follows the music across recordings, while each pick
//! still contains one intact recording and all permitted versions can play.

use std::collections::HashSet;

use super::{
    DjConfig, Factor, PickContext, PlayRecord, Recency, Rng, UnavailableTrack, WorkPool, pick_next,
    plan,
};
use crate::library::{LibraryItem, Origin};
use crate::test_shelf::{item, works_of};

fn recording(album: &str, work: u8) -> Vec<LibraryItem> {
    ["I. Allegro", "II. Andante"]
        .into_iter()
        .enumerate()
        .map(|(index, movement)| {
            let mut track = item(
                format!("spotify:track:{album}{index}"),
                format!("Sonata No. {work}: {movement}"),
                "Ludwig van Beethoven",
                (
                    format!("Recording {album}"),
                    format!("spotify:album:{album}"),
                ),
                300,
                Origin::SavedAlbum,
            );
            track.disc_number = Some(1);
            track.track_number = Some(u32::try_from(index + 1).unwrap());
            track
        })
        .collect()
}

fn shelf() -> WorkPool {
    let tracks: Vec<_> = [("first", 1), ("second", 1), ("third", 2), ("fourth", 3)]
        .into_iter()
        .flat_map(|(album, work)| recording(album, work))
        .collect();
    let pool = works_of(&tracks);
    assert_eq!(
        pool.len(),
        4,
        "recordings stay independent queue selections"
    );
    assert_eq!(pool.works()[0].work_key, pool.works()[1].work_key);
    pool
}

fn without_artist_spacing() -> DjConfig {
    DjConfig {
        artist_cooldown_works: 0,
        ..DjConfig::default()
    }
}

#[test]
fn work_recency_counts_restarts_and_repeated_movements_as_separate_plays() {
    let pool = shelf();
    let prior = &pool.works()[3];
    let repeated = &pool.works()[0];
    for (movements, expected) in [
        (vec![0], 1),
        (vec![0, 1], 1),
        (vec![0, 0], 2),
        (vec![0, 1, 0, 1], 2),
        (vec![1, 0, 1], 2),
        (vec![0, 0, 1], 2),
        (vec![0, 1, 1], 2),
    ] {
        let mut history = vec![PlayRecord::at(&prior.movements[0].track.source_uri, 100)];
        history.extend(movements.iter().enumerate().map(|(index, &movement)| {
            PlayRecord::at(
                &repeated.movements[movement].track.source_uri,
                200 + i64::try_from(index).unwrap(),
            )
        }));
        let recency = Recency::scan(&pool, &history, &DjConfig::default());
        assert_eq!(
            recency.work_ago[prior.work_key.as_str()],
            expected,
            "movement history {movements:?}"
        );
        assert_eq!(recency.work_ago[repeated.work_key.as_str()], 0);
        assert_eq!(
            recency.work_at[repeated.work_key.as_str()],
            history.last().unwrap().played_at.unwrap(),
            "counting repeats retains the latest actual listening time"
        );
    }
}

#[test]
fn forward_skips_stay_one_play_and_other_recordings_or_tracks_start_another() {
    let pool = works_of(&crate::test_shelf::shelf_items(1));
    let prior = &pool.works()[0];
    let symphony = pool.work_of("spotify:track:5-1-0").unwrap();
    assert_eq!(symphony.movements.len(), 4);
    let mut history = vec![PlayRecord::new(&prior.movements[0].track.source_uri)];
    history.extend(
        [0, 2, 3].map(|movement| PlayRecord::new(&symphony.movements[movement].track.source_uri)),
    );
    let recency = Recency::scan(&pool, &history, &DjConfig::default());
    assert_eq!(recency.work_ago[prior.work_key.as_str()], 1);

    let pool = shelf();
    let prior = &pool.works()[3];
    for middle in [
        pool.works()[1].movements[0].track.source_uri.as_str(),
        "spotify:track:outside-the-pool",
    ] {
        let history = [
            PlayRecord::new(&prior.movements[0].track.source_uri),
            PlayRecord::new(&pool.works()[0].movements[0].track.source_uri),
            PlayRecord::new(middle),
            PlayRecord::new(&pool.works()[0].movements[1].track.source_uri),
        ];
        let recency = Recency::scan(&pool, &history, &DjConfig::default());
        assert_eq!(recency.work_ago[prior.work_key.as_str()], 3, "{middle}");
    }
}

fn repeated_play_shelf(classical: bool) -> WorkPool {
    let mut items = Vec::new();
    for (id, composer) in [
        ("previous", "Ludwig van Beethoven"),
        ("repeated", "Wolfgang Amadeus Mozart"),
        ("unheard", "Joseph Haydn"),
    ] {
        if classical {
            let mut movements = recording(id, 1);
            for movement in &mut movements {
                movement.artists[0] = composer.into();
            }
            items.extend(movements);
        } else {
            items.push(LibraryItem {
                source_uri: format!("spotify:track:{id}"),
                title: format!("Song {id}"),
                artists: vec![format!("Synthetic {id} Artist")],
                album_uri: Some(format!("spotify:album:{id}")),
                genres: vec!["pop".into()],
                duration_secs: Some(180),
                ..LibraryItem::default()
            });
        }
    }
    let pool = works_of(&items);
    assert_eq!(pool.len(), 3);
    pool
}

#[test]
fn repeated_songs_and_restarted_works_advance_work_and_artist_cooldowns() {
    for classical in [false, true] {
        let pool = repeated_play_shelf(classical);
        let prior = &pool.works()[0];
        let repeated = &pool.works()[1];
        let unheard = &pool.works()[2];
        for (work_cooldown_plays, artist_cooldown_works) in [(2, 0), (0, 2)] {
            let config = DjConfig {
                work_cooldown_plays,
                artist_cooldown_works,
                work_cooldown_secs: 0,
                ..DjConfig::default()
            };
            let mut history = vec![PlayRecord::new(&prior.movements[0].track.source_uri)];
            for plays in 1..=2 {
                history.extend(
                    repeated
                        .movements
                        .iter()
                        .map(|movement| PlayRecord::new(&movement.track.source_uri)),
                );
                let context = PickContext {
                    history: &history,
                    ..PickContext::default()
                };
                let selected: HashSet<_> = (0..128)
                    .map(|seed| {
                        pick_next(&pool, &context, &config, &mut Rng::new(seed))
                            .unwrap()
                            .work
                            .work_key
                            .as_str()
                    })
                    .collect();
                assert!(selected.contains(unheard.work_key.as_str()));
                assert!(!selected.contains(repeated.work_key.as_str()));
                assert_eq!(
                    selected.contains(prior.work_key.as_str()),
                    plays == 2,
                    "classical={classical}, performances={plays}, \
                     work cooldown={work_cooldown_plays}, artist cooldown={artist_cooldown_works}"
                );
            }
        }
    }
}

#[test]
fn a_failed_movement_excludes_its_whole_recording_without_excluding_another_performance() {
    let all = shelf();
    let pool = WorkPool::from_works(all.works()[..2].to_vec());
    let failed = &pool.works()[0];
    let healthy = &pool.works()[1];
    let unavailable = [UnavailableTrack {
        source_uri: failed.movements[1].track.source_uri.clone(),
        retry_at: 2_000,
    }];
    let history = [PlayRecord::at(
        &healthy.movements[0].track.source_uri,
        1_000,
    )];
    let context = PickContext {
        history: &history,
        unavailable: &unavailable,
        now: Some(1_001),
        ..PickContext::default()
    };
    for seed in 0..32 {
        let selected = pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(seed))
            .expect("another complete recording can still rotate");
        assert_eq!(selected.work.album_key, healthy.album_key);
        assert_eq!(selected.movements, healthy.movements.as_slice());
        assert!(selected.reason.has(Factor::Rotation));
    }
}

#[test]
fn soft_avoids_relax_only_over_healthy_recordings_and_hard_bans_remain() {
    let all = shelf();
    let mut works = all.works()[..2].to_vec();
    for movement in &mut works[1].movements {
        movement.genres = vec!["test-fallback".into()];
    }
    let preferences = crate::prefs::Preferences {
        avoid: crate::prefs::Taste {
            genres: vec!["test-fallback".into()],
            ..crate::prefs::Taste::default()
        },
        ..crate::prefs::Preferences::default()
    };
    let unavailable = [UnavailableTrack {
        source_uri: works[0].movements[0].track.source_uri.clone(),
        retry_at: 2_000,
    }];
    let context = PickContext {
        unavailable: &unavailable,
        now: Some(1_000),
        ..PickContext::default()
    };
    let moods = crate::steer::Moods::builtin();
    let pool = WorkPool::from_works(works.clone()).with_preferences(preferences.clone(), &moods);
    let selected = pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(7))
        .expect("the existing adaptive avoid policy still has healthy music");
    assert_eq!(selected.work.album_key, works[1].album_key);
    assert!(selected.reason.has(Factor::Avoided));

    let mut banned = preferences.clone();
    banned.ban.albums.push(works[1].album_uri.clone().unwrap());
    let pool = WorkPool::from_works(works.clone()).with_preferences(banned, &moods);
    assert!(pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(7)).is_none());

    works[1].movements[0].explicit = true;
    let pool = WorkPool::from_works(works).with_preferences(preferences, &moods);
    assert!(pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(7)).is_none());
}

#[test]
fn unavailable_music_never_returns_through_filter_relaxation_or_an_unknown_clock() {
    let all = shelf();
    let pool = WorkPool::from_works(all.works()[..1].to_vec());
    let unavailable = [UnavailableTrack {
        source_uri: pool.works()[0].movements[0].track.source_uri.clone(),
        retry_at: 2_000,
    }];
    for strict in [false, true] {
        let steer = crate::steer::Steer {
            mood: None,
            constraints: crate::steer::DjConstraints {
                include_keywords: vec!["sonata".into()],
                strict,
                ..crate::steer::DjConstraints::default()
            },
        };
        for now in [None, Some(0), Some(1_999)] {
            let context = PickContext {
                unavailable: &unavailable,
                now,
                steer: Some(&steer),
                ..PickContext::default()
            };
            assert!(pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(7)).is_none());
        }
    }
    let context = PickContext {
        unavailable: &unavailable,
        now: Some(2_000),
        ..PickContext::default()
    };
    assert!(pick_next(&pool, &context, &DjConfig::default(), &mut Rng::new(7)).is_some());
}

#[test]
fn rehearsals_apply_renderer_exclusions_until_each_picks_own_time() {
    let all = shelf();
    let pool = WorkPool::from_works(vec![all.works()[0].clone(), all.works()[2].clone()]);
    let failed = &pool.works()[0];
    let healthy = &pool.works()[1];
    let start = chrono::DateTime::from_timestamp(1_000, 0)
        .unwrap()
        .fixed_offset();
    let unavailable = [UnavailableTrack {
        source_uri: failed.movements[1].track.source_uri.clone(),
        retry_at: 1_000 + i64::from(healthy.total_secs),
    }];
    let context = PickContext {
        unavailable: &unavailable,
        ..PickContext::default()
    };
    let set = crate::rehearse::rehearse(
        &pool,
        &context,
        &DjConfig::default(),
        start,
        crate::rehearse::Span::Works(2),
        &|_| None,
        &mut Rng::new(7),
    );
    assert_eq!(set.len(), 2);
    assert_eq!(set[0].planned.work.work_key, healthy.work_key);
    assert_eq!(set[1].planned.work.work_key, failed.work_key);
    assert_eq!(set[1].at.timestamp(), unavailable[0].retry_at);
}

#[test]
fn a_movement_cools_every_recording_by_play_count_and_time() {
    let pool = shelf();
    let first = &pool.works()[0];
    // Only the second movement was heard; the other album is still the same
    // music. Check each cooldown independently so spacing cannot hide it.
    let history = [PlayRecord::at(&first.movements[1].track.source_uri, 1_000)];
    let ctx = PickContext {
        history: &history,
        now: Some(1_060),
        ..PickContext::default()
    };
    for config in [
        DjConfig {
            work_cooldown_secs: 0,
            ..without_artist_spacing()
        },
        DjConfig {
            work_cooldown_plays: 0,
            ..without_artist_spacing()
        },
    ] {
        for seed in 0..64 {
            let next = pick_next(&pool, &ctx, &config, &mut Rng::new(seed)).unwrap();
            assert_ne!(next.work.work_key, first.work_key);
        }
    }
}

#[test]
fn queued_or_heard_elsewhere_cools_all_recordings_until_expiry() {
    let pool = shelf();
    let first = &pool.works()[0];
    let config = without_artist_spacing();
    let elsewhere = [PlayRecord::at(&first.movements[0].track.source_uri, 1_000)];
    let ctx = PickContext {
        elsewhere: &elsewhere,
        now: Some(1_000),
        ..PickContext::default()
    };
    for seed in 0..64 {
        let next = pick_next(&pool, &ctx, &config, &mut Rng::new(seed)).unwrap();
        assert_ne!(next.work.work_key, first.work_key);
    }
    let expired = PickContext {
        now: Some(1_000 + config.work_cooldown_secs),
        ..ctx
    };
    let after: HashSet<_> = (0..64)
        .map(|seed| {
            pick_next(&pool, &expired, &config, &mut Rng::new(seed))
                .unwrap()
                .work
                .album_key
                .as_str()
        })
        .collect();
    assert!(after.contains(first.album_key.as_str()));
    assert!(after.contains(pool.works()[1].album_key.as_str()));
}

#[test]
fn remastered_songs_share_cooldown_without_merging_their_recordings() {
    let mut tracks = Vec::new();
    for (id, title) in [
        ("original", "Evening Lights"),
        ("remaster", "Evening Lights - Remastered 2011"),
        ("other", "A Different Day"),
    ] {
        let mut track = item(
            format!("spotify:track:{id}"),
            title.into(),
            "Synthetic Pop Artist",
            (id.into(), format!("spotify:album:{id}")),
            180,
            Origin::SavedAlbum,
        );
        track.genres = vec!["pop".into()];
        tracks.push(track);
    }
    let pool = works_of(&tracks);
    assert_eq!(pool.len(), 3);
    assert_eq!(pool.works()[0].work_key, pool.works()[1].work_key);
    assert!(pool.works().iter().all(|work| !work.is_classical()));
    let history = [PlayRecord::new("spotify:track:original")];
    let ctx = PickContext {
        history: &history,
        ..PickContext::default()
    };
    for seed in 0..32 {
        let next = pick_next(&pool, &ctx, &without_artist_spacing(), &mut Rng::new(seed)).unwrap();
        assert_eq!(next.movements.len(), 1);
        assert_eq!(next.movements[0].track.source_uri, "spotify:track:other");
    }
}

#[test]
fn many_editions_cannot_force_rotation_while_a_different_work_is_fresh() {
    let mut tracks: Vec<_> = (0..32)
        .flat_map(|version| recording(&format!("edition{version}"), 1))
        .collect();
    tracks.extend(recording("fresh", 2));
    let pool = works_of(&tracks);
    let history = [PlayRecord::new("spotify:track:edition00")];
    let ctx = PickContext {
        history: &history,
        ..PickContext::default()
    };
    for seed in 0..64 {
        let next = pick_next(&pool, &ctx, &without_artist_spacing(), &mut Rng::new(seed)).unwrap();
        assert_eq!(next.work.album_key, "spotify:album:fresh");
        assert!(!next.reason.has(Factor::Rotation));
    }
}

#[test]
fn exhausted_small_shelves_rotate_works_and_retain_recording_choices() {
    let pool = shelf();
    let config = without_artist_spacing();
    let history: Vec<_> = [0, 2, 3]
        .into_iter()
        .map(|index| PlayRecord::new(&pool.works()[index].movements[0].track.source_uri))
        .collect();
    let ctx = PickContext {
        history: &history,
        ..PickContext::default()
    };
    let mut recordings = HashSet::new();
    for seed in 0..64 {
        let next = pick_next(&pool, &ctx, &config, &mut Rng::new(seed)).unwrap();
        assert_eq!(next.work.work_key, pool.works()[0].work_key);
        assert!(next.reason.has(Factor::Rotation));
        recordings.insert(next.work.album_key.as_str());
    }
    assert_eq!(
        recordings.len(),
        2,
        "either recording of the oldest work can play"
    );

    let picks = plan(&pool, &ctx, &config, 24, &mut Rng::new(7));
    for cycle in picks.chunks_exact(3) {
        let keys: HashSet<_> = cycle.iter().map(|pick| &pick.work.work_key).collect();
        assert_eq!(keys.len(), 3, "hear every work before repeating one");
    }
    for pick in picks {
        assert_eq!(pick.movements.len(), 2);
        assert_eq!(pick.movements[0].track_number, Some(1));
        assert_eq!(pick.movements[1].track_number, Some(2));
        assert!(
            pick.movements
                .iter()
                .all(|track| track.album_key == pick.work.album_key)
        );
    }
}

/// A common uneven library: several works by one artist, one by another.
/// Keep both the song and intact classical-recording paths under test.
fn uneven_shelf(classical: bool) -> WorkPool {
    let mut tracks = Vec::new();
    for (prefix, count, artist) in [
        ("many", 6, "Ludwig van Beethoven"),
        ("single", 1, "Johann Sebastian Bach"),
    ] {
        for number in 1..=count {
            let album = format!("{prefix}{number}");
            if classical {
                let mut movements = recording(&album, number);
                for movement in &mut movements {
                    movement.artists[0] = artist.into();
                }
                tracks.extend(movements);
            } else {
                let mut song = item(
                    format!("spotify:track:{album}"),
                    format!("Song {number}"),
                    &format!("Synthetic {prefix} Artist"),
                    (album.clone(), format!("spotify:album:{album}")),
                    180,
                    Origin::SavedAlbum,
                );
                song.genres = vec!["pop".into()];
                tracks.push(song);
            }
        }
    }
    let pool = works_of(&tracks);
    assert_eq!(pool.len(), 7);
    pool
}

#[test]
fn artist_spacing_still_chooses_a_fresh_different_artist() {
    for classical in [false, true] {
        let pool = uneven_shelf(classical);
        let history = [PlayRecord::at(
            &pool.works()[0].movements[0].track.source_uri,
            1_000,
        )];
        let ctx = PickContext {
            history: &history,
            now: Some(1_060),
            ..PickContext::default()
        };
        for seed in 0..64 {
            let next = pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(seed)).unwrap();
            assert_eq!(next.work.work_key, pool.works()[6].work_key);
            assert!(!next.reason.has(Factor::Rotation));
        }
    }
}

#[test]
fn artist_spacing_does_not_repeat_a_work_while_unheard_music_remains() {
    for classical in [false, true] {
        let pool = uneven_shelf(classical);
        let history: Vec<_> = [6, 0, 1]
            .into_iter()
            .map(|index| PlayRecord::at(&pool.works()[index].movements[0].track.source_uri, 1_000))
            .collect();
        let ctx = PickContext {
            history: &history,
            now: Some(1_060),
            ..PickContext::default()
        };
        for seed in 0..64 {
            let next = pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(seed)).unwrap();
            assert!(
                pool.works()[2..6]
                    .iter()
                    .any(|work| work.work_key == next.work.work_key),
                "artist spacing must yield to unheard music, not repeat {}",
                next.work.title
            );
            assert!(!next.reason.has(Factor::Rotation));
            assert_eq!(next.movements.len(), if classical { 2 } else { 1 });
        }
    }
}

#[test]
fn artist_spacing_does_not_repeat_a_work_queued_in_another_room() {
    for classical in [false, true] {
        let pool = uneven_shelf(classical);
        let history: Vec<_> = [0, 1]
            .into_iter()
            .map(|index| PlayRecord::at(&pool.works()[index].movements[0].track.source_uri, 1_000))
            .collect();
        let elsewhere = [PlayRecord::at(
            &pool.works()[6].movements[0].track.source_uri,
            1_060,
        )];
        let ctx = PickContext {
            history: &history,
            elsewhere: &elsewhere,
            now: Some(1_060),
            ..PickContext::default()
        };
        for seed in 0..64 {
            let next = pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(seed)).unwrap();
            assert_ne!(next.work.work_key, pool.works()[6].work_key);
            assert!(!next.reason.has(Factor::Rotation));
        }
    }
}

#[test]
fn artist_spacing_does_not_skip_older_works_when_an_uneven_shelf_rotates() {
    for classical in [false, true] {
        let pool = uneven_shelf(classical);
        let history: Vec<_> = [0, 1, 2, 3, 6, 4, 5]
            .into_iter()
            .map(|index| PlayRecord::new(&pool.works()[index].movements[0].track.source_uri))
            .collect();
        let ctx = PickContext {
            history: &history,
            ..PickContext::default()
        };
        let picks = plan(&pool, &ctx, &DjConfig::default(), 21, &mut Rng::new(7));
        assert_eq!(picks[0].work.work_key, pool.works()[0].work_key);
        for cycle in picks.chunks_exact(pool.len()) {
            let keys: HashSet<_> = cycle.iter().map(|pick| &pick.work.work_key).collect();
            assert_eq!(
                keys.len(),
                pool.len(),
                "hear every work before repeating one"
            );
        }
        for pick in picks {
            assert!(pick.reason.has(Factor::Rotation));
            assert_eq!(pick.movements.len(), if classical { 2 } else { 1 });
        }
    }
}

#[test]
fn exhausted_household_rotates_by_the_latest_listen_across_rooms_and_recordings() {
    let pool = shelf();
    let track = |index: usize| pool.works()[index].movements[0].track.source_uri.as_str();
    // The first two recordings are of the same work. The later occurrence
    // in another room keeps both recordings out of the oldest slot.
    let elsewhere = [
        PlayRecord::at(track(1), 999),
        PlayRecord::at(track(0), 100),
        PlayRecord::at(track(2), 300),
        PlayRecord::at(track(3), 200),
    ];
    let ctx = PickContext {
        elsewhere: &elsewhere,
        now: Some(1_000),
        ..PickContext::default()
    };
    let pick = |context: &PickContext<'_>| {
        let picked =
            pick_next(&pool, context, &without_artist_spacing(), &mut Rng::new(3)).unwrap();
        assert!(picked.reason.has(Factor::Rotation));
        picked.work.work_key.as_str()
    };
    assert_eq!(pick(&ctx), pool.works()[3].work_key);

    // Replaying (or queuing) the oldest work here makes the next oldest
    // eligible. Catalogue order and external observation order differ.
    let history = [PlayRecord::at(track(3), 1_000)];
    let ctx = PickContext {
        history: &history,
        ..ctx
    };
    assert_eq!(pick(&ctx), pool.works()[2].work_key);
}

#[test]
fn local_repeats_cannot_starve_older_music_heard_in_another_room() {
    let pool = shelf();
    let track = |index: usize| pool.works()[index].movements[0].track.source_uri.as_str();
    let history = [PlayRecord::at(track(0), 900)];
    let elsewhere = [
        PlayRecord::at(track(3), 1_000),
        PlayRecord::at(track(2), 100),
    ];
    let ctx = PickContext {
        history: &history,
        elsewhere: &elsewhere,
        now: Some(1_000),
        ..PickContext::default()
    };
    let picks = plan(&pool, &ctx, &without_artist_spacing(), 3, &mut Rng::new(7));
    assert_eq!(picks[0].work.work_key, pool.works()[2].work_key);
    assert_eq!(picks[1].work.work_key, pool.works()[0].work_key);
    // The other room's current selection still waits when timestamps tie.
    assert_ne!(picks[2].work.work_key, pool.works()[3].work_key);
}

#[test]
fn a_shared_stream_cools_every_work_that_would_replay_it() {
    let mut works = shelf().works().to_vec();
    let shared = works[0].movements[1].track.source_uri.clone();
    works[2].movements[0].track.source_uri.clone_from(&shared);
    let pool = WorkPool::from_works(works);
    let heard = [PlayRecord::at(shared, 100)];
    let config = without_artist_spacing();
    let local = Recency::scan(&pool, &heard, &config);
    let elsewhere = Recency::default().heard_elsewhere(&pool, &heard);

    // Work 1 includes a second recording; work 2 has a different title but
    // contains the same stream. Work 3 has no association with the listen.
    for work in &pool.works()[..3] {
        let key = work.work_key.as_str();
        assert_eq!(local.work_ago.get(key), Some(&0));
        assert_eq!(local.work_at.get(key), Some(&100));
        assert_eq!(elsewhere.elsewhere_at.get(key), Some(&100));
    }
    let fresh = &pool.works()[3];
    for ctx in [
        PickContext {
            history: &heard,
            now: Some(101),
            ..PickContext::default()
        },
        PickContext {
            elsewhere: &heard,
            now: Some(101),
            ..PickContext::default()
        },
    ] {
        let pick = pick_next(&pool, &ctx, &config, &mut Rng::new(0)).unwrap();
        assert_eq!(pick.work.work_key, fresh.work_key);
    }
}
