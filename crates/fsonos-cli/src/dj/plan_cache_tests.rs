//! Live plans, read-only rehearsals and feedback share current cache inputs.

use super::{PLAN_CHECK, SpotifyDj, State, sync};
use fsonos_api::dj::{DjEngine, DjSpeakers, DjSteer, SteerConstraints};
use fsonos_api::plan::DjAction;
use fsonos_api::surface::dj_feedback::DjFeedback;
use fsonos_api::surface::dj_rehearse::{DjRehearsal, RehearsalLength, RehearsalSteering};
use fsonos_core::HouseholdState;
use fsonos_core::clock::{Clock, FakeClock};
use fsonos_core::playback::PlayerPlayback;
use fsonos_core::store::{MemStore, SqliteStore, Store};
use fsonos_proto::control;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_spotify::cache::apply_library_read;
use fsonos_spotify::client::SpotifyConfig;
use fsonos_spotify::feedback::{FeedbackSignal, Signal};
use fsonos_spotify::library::{LibraryItem, Origin};
use fsonos_spotify::steer::Moods;
use fsonos_types::{PlayerId, TransportState};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A song of `artist`'s, saved on its own album.
fn song(n: usize, artist: &str) -> LibraryItem {
    LibraryItem {
        source_uri: format!("spotify:track:{n:022}"),
        title: format!("Song {n}"),
        artists: vec![artist.into()],
        artist_id: None,
        artist_ids: Vec::new(),
        album: Some(format!("Album {n}")),
        album_uri: Some(format!("spotify:album:{n:022}")),
        album_artists: vec![artist.into()],
        disc_number: Some(1),
        track_number: Some(1),
        added_at: None,
        genres: vec!["pop".into()],
        release_year: Some(2015),
        taste_pm: None,
        label: None,
        duration_secs: Some(200),
        explicit: false,
        origin: Origin::SavedAlbum,
    }
}

/// A fresh data directory's moods.toml path (the file itself absent).
fn data_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fsonos-plan-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("moods.toml")
}

#[test]
fn the_pool_follows_catalog_publication_without_an_in_process_sync_notice() {
    let moods_file = data_dir();
    let moods = Some(&moods_file);
    let mut store = MemStore::default();
    let mut items = vec![song(1, "Artist One"), song(2, "Artist Two")];
    apply_library_read(&mut store, &items).unwrap();
    let mut state = State {
        moods: Moods::builtin(),
        ..State::default()
    };
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(state.pool.len(), 2, "the first refresh builds the pool");

    // Another connection can publish without sending this DJ a notice.
    items.push(song(3, "Artist Three"));
    apply_library_read(&mut store, &items).unwrap();
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(
        state.pool.len(),
        3,
        "the catalog receipt changes even without a sync notice"
    );

    // A library sync (its freshness notice) rebuilds it.
    state.planned = false;
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(state.pool.len(), 3, "rebuilt after a sync");

    // So does an edit to preferences.toml beside moods.toml...
    items.push(song(4, "Artist Four"));
    apply_library_read(&mut store, &items).unwrap();
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "explicit = true\n",
    )
    .unwrap();
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(state.pool.len(), 4, "rebuilt after a preferences edit");

    // ...and to moods.toml.
    items.push(song(5, "Artist Five"));
    apply_library_read(&mut store, &items).unwrap();
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(state.pool.len(), 5, "external publication is visible again");
    std::fs::write(&moods_file, "# the owner's moods\n").unwrap();
    state.refresh(&store, moods, 0).unwrap();
    assert_eq!(state.pool.len(), 5, "rebuilt after a moods edit");
}

#[test]
fn automatic_file_checks_are_shared_bounded_and_keep_failed_rebuilds_pending() {
    let moods_file = data_dir();
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One")]).unwrap();
    let mut state = State::default();
    state.reload(&store, Some(&moods_file), 0).unwrap();
    let due = state.plan_check_at.unwrap();
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 12\n",
    )
    .unwrap();
    for _ in 0..100 {
        state.check_plan_inputs(
            Some(&moods_file),
            due.checked_sub(Duration::from_secs(1)).unwrap(),
        );
        assert!(
            state.planned,
            "ordinary event churn does not re-read the files"
        );
        assert_eq!(state.plan_check_at, Some(due));
    }
    state.check_plan_inputs(Some(&moods_file), due);
    assert!(!state.planned);
    assert!(state.reload_due(due));
    state.reload(&store, Some(&moods_file), 0).unwrap();
    assert_eq!(state.pool.preferences().energy, Some(12));

    let old_moods = state.moods.get("focus").unwrap().clone();
    std::fs::write(&moods_file, "[moods.focus]\ninclude_keywords = ['jazz']\n").unwrap();
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 'broken'\n",
    )
    .unwrap();
    state.check_plan_inputs(Some(&moods_file), state.plan_check_at.unwrap());
    assert!(state.reload(&store, Some(&moods_file), 0).is_err());
    let retry_at = state.plan_retry_at.unwrap();
    for _ in 0..100 {
        state.check_plan_inputs(
            Some(&moods_file),
            retry_at.checked_sub(Duration::from_secs(1)).unwrap(),
        );
        assert!(!state.reload_due(retry_at.checked_sub(Duration::from_secs(1)).unwrap()));
        assert_eq!(state.plan_retry_at, Some(retry_at));
    }
    assert_eq!(state.pool.preferences().energy, Some(12));
    assert_eq!(state.moods.get("focus"), Some(&old_moods));

    // Read-only inspection must not publish half of a rejected pair.
    assert!(super::prefs::show(Some(&moods_file)).is_err());
    assert_eq!(state.moods.get("focus"), Some(&old_moods));
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 70\n",
    )
    .unwrap();
    assert!(state.reload_due(retry_at));
    state.reload(&store, Some(&moods_file), 0).unwrap();
    assert_eq!(state.pool.preferences().energy, Some(70));
    assert_eq!(state.moods.get("focus").unwrap().include_keywords, ["jazz"]);
}

struct House {
    sim: SimHandle,
    households: Vec<HouseholdState>,
    coordinator: PlayerId,
}

impl House {
    fn new() -> Self {
        Self::for_generation(false)
    }

    fn for_generation(s1: bool) -> Self {
        let builder = SimHousehold::builder();
        let builder = if s1 {
            builder.s1([SimPlayerSpec::new("Den", SimModel::Play5Gen1)])
        } else {
            builder.s2([SimPlayerSpec::new("Den", SimModel::One)])
        };
        let sim = builder.spawn().unwrap();
        let player = sim.player("Den").unwrap();
        let coordinator = PlayerId(player.uuid.clone());
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&sim.lan(), player.ip).unwrap());
        Self {
            sim,
            households: vec![house],
            coordinator,
        }
    }

    fn speakers<'a>(&'a self, lan: &'a SimLan) -> DjSpeakers<'a> {
        DjSpeakers {
            transport: lan,
            households: &self.households,
            coordinator: &self.coordinator,
        }
    }
}

fn clock() -> FakeClock {
    FakeClock::new(chrono::DateTime::parse_from_rfc3339("2026-10-22T12:00:00+00:00").unwrap())
}

fn rehearsal(clock: &dyn Clock) -> DjRehearsal {
    DjRehearsal {
        start: clock.now(),
        length: RehearsalLength::Works(12),
        steer: RehearsalSteering::Saved,
        seed: 1,
    }
}

fn library(moods_file: &std::path::Path) -> Arc<sync::LibrarySync> {
    Arc::new(
        sync::LibrarySync::new(
            SpotifyConfig {
                client_id: "0123456789abcdef0123456789abcdef".into(),
                redirect_uri: "http://127.0.0.1:8888/callback".into(),
            },
            moods_file.parent().unwrap().to_owned(),
        )
        .unwrap(),
    )
}

#[test]
#[allow(clippy::field_reassign_with_default)] // The interpolation clock is private to core.
fn automatic_top_up_uses_external_preferences_without_replacing_queued_music() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let dj = SpotifyDj::new(Some(moods_file.clone()));
    let mut store = MemStore::default();
    apply_library_read(
        &mut store,
        &[
            song(1, "Artist One"),
            song(2, "Artist Two"),
            song(3, "Artist Three"),
        ],
    )
    .unwrap();
    let clock = clock();
    dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
    let before = dj
        .state()
        .feeds
        .get(&house.coordinator)
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(before.queued.len(), 2);
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "[ban]\nartists = ['Artist One', 'Artist Two']\n",
    )
    .unwrap();
    dj.state().plan_check_at = Some(Instant::now().checked_sub(PLAN_CHECK).unwrap());
    let host = house.sim.player("Den").unwrap().ip;
    control::next(&lan, host).unwrap();
    let position = control::get_position_info(&lan, host).unwrap();
    let mut playback = PlayerPlayback::default();
    playback.transport = Some(TransportState::Playing);
    playback.media_uri = Some(control::get_media_info(&lan, host).unwrap().uri);
    playback.queue_position = Some(position.track);
    playback.track_uri = Some(position.uri);
    playback.queue_length = Some(2);
    dj.on_playback(at, &mut store, &playback, &clock);
    let after = dj
        .state()
        .feeds
        .get(&house.coordinator)
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(after.played, before.queued[..1]);
    assert_eq!(after.queued[0], before.queued[1]);
    assert_eq!(after.queued[1].composer, "Artist Three");
    assert_eq!(after.queued[1].movements[0].position, Some(3));
    assert_eq!(
        control::get_position_info(&lan, host).unwrap().track,
        2,
        "a refreshed plan must not restart the current track"
    );
}

#[test]
fn rehearsal_consumes_a_completed_sync_without_touching_speakers_feeds_or_history() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let library = library(&moods_file);
    let dj = SpotifyDj::new(Some(moods_file)).with_library(Some(Arc::clone(&library)));
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One"), song(2, "Artist Two")]).unwrap();
    let clock = clock();
    dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
    let before = dj.state().feeds.get(&house.coordinator).unwrap().snapshot();
    let history = store.recent_plays(None, 100).unwrap();
    let rows = store.feedback_between(0..i64::MAX).unwrap();
    let calls = house.sim.soap_log().len();
    apply_library_read(&mut store, &[song(3, "Fresh Artist")]).unwrap();
    library.mark_fresh_for_test();
    let rehearsed = dj.rehearse(at, &store, &rehearsal(&clock), &clock).unwrap();
    assert_eq!(rehearsed.works.len(), 12);
    assert!(
        rehearsed
            .works
            .iter()
            .all(|w| w.work.composer == "Fresh Artist")
    );
    assert!(
        !library.take_fresh(),
        "rehearsal consumed the sync notification"
    );
    assert_eq!(
        house.sim.soap_log().len(),
        calls,
        "no speaker reads or writes"
    );
    assert_eq!(
        dj.state().feeds.get(&house.coordinator).unwrap().snapshot(),
        before
    );
    assert_eq!(store.recent_plays(None, 100).unwrap(), history);
    assert_eq!(store.feedback_between(0..i64::MAX).unwrap(), rows);
}

#[test]
fn room_set_rehearsal_is_read_only_for_running_s1_and_s2_feeds_and_sync_notices() {
    for s1 in [true, false] {
        let rooms = [
            SimPlayerSpec::new(
                "Den",
                if s1 {
                    SimModel::Play5Gen1
                } else {
                    SimModel::One
                },
            ),
            SimPlayerSpec::new(
                "Study",
                if s1 {
                    SimModel::Play5Gen1
                } else {
                    SimModel::One
                },
            ),
        ];
        let builder = SimHousehold::builder();
        let sim = if s1 {
            builder.s1(rooms)
        } else {
            builder.s2(rooms)
        }
        .spawn()
        .unwrap();
        let lan = sim.lan();
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, sim.player("Den").unwrap().ip).unwrap());
        let households = vec![house];
        let coordinators: Vec<_> = ["Den", "Study"]
            .iter()
            .map(|name| PlayerId(sim.player(name).unwrap().uuid.clone()))
            .collect();
        let groups: Vec<_> = coordinators
            .iter()
            .map(|coordinator| DjSpeakers {
                transport: &lan,
                households: &households,
                coordinator,
            })
            .collect();
        let moods_file = data_dir();
        let library = library(&moods_file);
        let dj = SpotifyDj::new(Some(moods_file.clone())).with_library(Some(Arc::clone(&library)));
        let mut store = MemStore::default();
        let songs: Vec<_> = (1..=40).map(|n| song(n, &format!("Artist {n}"))).collect();
        apply_library_read(&mut store, &songs).unwrap();
        let clock = clock();
        for group in &groups {
            dj.act(*group, &mut store, DjAction::Start, &clock).unwrap();
        }
        let before: Vec<_> = coordinators
            .iter()
            .map(|id| dj.state().feeds.get(id).unwrap().snapshot())
            .collect();
        let history = store.recent_plays(None, 100).unwrap();
        let feedback = store.feedback_between(0..i64::MAX).unwrap();
        let sessions = store.dj_sessions().unwrap();
        let calls = sim.soap_log().len();
        std::fs::write(
            moods_file.with_file_name("preferences.toml"),
            "energy = 17\n",
        )
        .unwrap();
        library.mark_fresh_for_test();
        let result = dj.rehearse_set(&groups, &store, &rehearsal(&clock), &clock);
        assert_eq!(result.len(), 2);
        for group in &result {
            assert!(group.error.is_none(), "{:?}", group.error);
            let preview = group.rehearsal.as_ref().unwrap();
            assert_eq!(preview.works.len(), 12);
            assert!(
                preview
                    .works
                    .iter()
                    .all(|work| work.energy_target == Some(17))
            );
        }
        assert_ne!(
            result[0].rehearsal.as_ref().unwrap().works[0].work.title,
            result[1].rehearsal.as_ref().unwrap().works[0].work.title
        );
        assert!(
            library.take_fresh(),
            "preview cannot consume the live feed's sync notice"
        );
        assert_eq!(
            sim.soap_log().len(),
            calls,
            "no speaker read or write for a preview"
        );
        assert_eq!(store.recent_plays(None, 100).unwrap(), history);
        assert_eq!(store.feedback_between(0..i64::MAX).unwrap(), feedback);
        assert_eq!(store.dj_sessions().unwrap(), sessions);
        for (id, snapshot) in coordinators.iter().zip(before) {
            assert_eq!(dj.state().feeds.get(id).unwrap().snapshot(), snapshot);
        }
        assert_eq!(
            dj.state().pool.preferences().energy,
            None,
            "the accepted live plan was not replaced"
        );
    }
}

#[test]
fn room_set_rehearsal_retains_a_failed_groups_prefix_and_the_other_groups_complete_preview() {
    let house = House::new();
    let lan = house.sim.lan();
    let mut other = house.coordinator.clone();
    other.0.push_str("_virtual_second_group");
    let groups = [
        house.speakers(&lan),
        DjSpeakers {
            transport: &lan,
            households: &house.households,
            coordinator: &other,
        },
    ];
    let dj = SpotifyDj::new(None);
    let clock =
        FakeClock::new(chrono::DateTime::parse_from_rfc3339("2026-10-22T17:30:00Z").unwrap());
    let mut store = MemStore::default();
    let mut long_song = song(1, "Artist One");
    long_song.duration_secs = Some(3600);
    apply_library_read(&mut store, &[long_song]).unwrap();
    store
        .save_dj_session(
            &fsonos_spotify::steer::DjSession {
                zone: house.coordinator.0.clone(),
                mood: None,
                constraints: fsonos_spotify::steer::DjConstraints {
                    min_work_minutes: Some(40),
                    strict: true,
                    ..Default::default()
                },
                expires_at: None,
            }
            .to_store()
            .unwrap(),
        )
        .unwrap();
    let calls = house.sim.soap_log().len();
    let result = dj.rehearse_set(&groups, &store, &rehearsal(&clock), &clock);
    assert_eq!(result[0].rehearsal.as_ref().unwrap().works.len(), 1);
    assert_eq!(
        result[0].error.as_ref().unwrap().code,
        fsonos_api::ErrorCode::InvalidArgument
    );
    assert!(result[1].error.is_none());
    assert_eq!(result[1].rehearsal.as_ref().unwrap().works.len(), 12);
    assert_eq!(house.sim.soap_log().len(), calls);
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
}

#[test]
fn rehearsal_refreshes_external_preferences_and_new_feedback_without_a_start() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let dj = SpotifyDj::new(Some(moods_file.clone()));
    let mut store = MemStore::default();
    apply_library_read(
        &mut store,
        &[
            song(1, "Artist One"),
            song(2, "Artist Two"),
            song(3, "Artist Three"),
        ],
    )
    .unwrap();
    let clock = clock();
    let preview = DjRehearsal {
        length: RehearsalLength::Works(1),
        ..rehearsal(&clock)
    };
    dj.rehearse(at, &store, &preview, &clock).unwrap();
    let work = dj
        .state()
        .pool
        .work_of(&song(1, "Artist One").source_uri)
        .unwrap()
        .clone();
    for seconds_ago in [1, 2] {
        store
            .record_feedback(
                &FeedbackSignal::about(
                    &work,
                    Signal::Dislike,
                    clock.now().timestamp() - seconds_ago,
                )
                .to_store(),
            )
            .unwrap();
    }
    let rehearsed = dj.rehearse(at, &store, &preview, &clock).unwrap();
    assert!(dj.state().feedback.as_ref().unwrap().excludes(&work));
    assert!(
        rehearsed
            .works
            .iter()
            .all(|w| w.work.composer != "Artist One")
    );
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "[ban]\nartists = ['Artist Two']\n",
    )
    .unwrap();
    let rehearsed = dj.rehearse(at, &store, &preview, &clock).unwrap();
    assert!(
        rehearsed
            .works
            .iter()
            .all(|w| w.work.composer == "Artist Three")
    );
    assert!(dj.state().feeds.is_empty());
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
}

#[test]
fn feedback_uses_newly_synced_music_and_rejects_invalid_edits_before_any_io() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let library = library(&moods_file);
    let dj = SpotifyDj::new(Some(moods_file.clone())).with_library(Some(Arc::clone(&library)));
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One")]).unwrap();
    let clock = clock();
    dj.rehearse(at, &store, &rehearsal(&clock), &clock).unwrap();
    let fresh = song(2, "Fresh Artist");
    apply_library_read(&mut store, std::slice::from_ref(&fresh)).unwrap();
    library.mark_fresh_for_test();
    fsonos_core::control::play_spotify_track(
        &lan,
        &house.households,
        &house.coordinator,
        &fresh.source_uri,
        &fresh.title,
    )
    .unwrap();
    let liked = dj
        .feedback(at, &mut store, DjFeedback::Like, &clock)
        .unwrap();
    assert_eq!(liked.composer, "Fresh Artist");
    assert!(!library.take_fresh());
    let rows = store.feedback_between(0..i64::MAX).unwrap();
    assert_eq!(rows.len(), 1);

    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "explicit = 'bad'\n",
    )
    .unwrap();
    let calls = house.sim.soap_log().len();
    assert!(
        dj.feedback(at, &mut store, DjFeedback::Dislike, &clock)
            .is_err()
    );
    assert!(dj.rehearse(at, &store, &rehearsal(&clock), &clock).is_err());
    assert_eq!(house.sim.soap_log().len(), calls);
    assert_eq!(store.feedback_between(0..i64::MAX).unwrap(), rows);
    assert_eq!(dj.state().pool.len(), 1);
    assert_eq!(dj.state().pool.works()[0].composer, "Fresh Artist");
}

#[test]
fn steering_accepts_new_moods_only_with_their_validated_preferences_and_library() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let library = library(&moods_file);
    let dj = SpotifyDj::new(Some(moods_file.clone())).with_library(Some(Arc::clone(&library)));
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One")]).unwrap();
    let clock = clock();
    dj.steer(
        at,
        &mut store,
        &DjSteer::Set {
            mood: Some("focus".into()),
            constraints: SteerConstraints::default(),
            for_secs: None,
        },
        &clock,
    )
    .unwrap();
    let previous = store.dj_session(&house.coordinator.0).unwrap();
    let calls = house.sim.soap_log().len();
    std::fs::write(
        &moods_file,
        "[moods.afterhours]\ninclude_keywords = ['pop']\n",
    )
    .unwrap();
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 'broken'\n",
    )
    .unwrap();
    apply_library_read(&mut store, &[song(2, "Fresh Artist")]).unwrap();
    library.mark_fresh_for_test();
    let steering = DjSteer::Set {
        mood: Some("afterhours".into()),
        constraints: SteerConstraints::default(),
        for_secs: None,
    };
    assert!(dj.steer(at, &mut store, &steering, &clock).is_err());
    assert_eq!(store.dj_session(&house.coordinator.0).unwrap(), previous);
    assert!(dj.state().moods.get("afterhours").is_none());
    assert!(
        dj.state().pool.is_empty(),
        "a changed catalog cannot fall back to retired music after a failed rebuild"
    );
    assert!(!dj.state().planned);
    assert!(!library.take_fresh(), "the failed rebuild remains pending");

    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 12\n",
    )
    .unwrap();
    dj.steer(at, &mut store, &steering, &clock).unwrap();
    let session = store.dj_session(&house.coordinator.0).unwrap().unwrap();
    assert_eq!(session.mood.as_deref(), Some("afterhours"));
    let state = dj.state();
    assert!(state.planned);
    assert_eq!(state.pool.works()[0].composer, "Fresh Artist");
    assert_eq!(state.pool.preferences().energy, Some(12));
    assert!(state.context(&store, &house.coordinator, &clock).is_ok());
    assert_eq!(house.sim.soap_log().len(), calls);
    assert!(state.feeds.is_empty());
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
}

#[test]
fn clearing_steering_works_without_a_library_or_valid_files_and_keeps_sync_pending() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let moods_file = data_dir();
    let library = library(&moods_file);
    let dj = SpotifyDj::new(Some(moods_file.clone())).with_library(Some(Arc::clone(&library)));
    let mut store = MemStore::default();
    let clock = clock();
    dj.steer(
        at,
        &mut store,
        &DjSteer::Set {
            mood: Some("focus".into()),
            constraints: SteerConstraints::default(),
            for_secs: None,
        },
        &clock,
    )
    .unwrap();
    assert!(dj.state().pool.is_empty(), "steering needs no synced music");
    let inputs = dj.state().plan_inputs;
    let focus = dj.state().moods.get("focus").unwrap().clone();
    std::fs::write(&moods_file, "not valid moods = [\n").unwrap();
    std::fs::write(
        moods_file.with_file_name("preferences.toml"),
        "energy = 'broken'\n",
    )
    .unwrap();
    library.mark_fresh_for_test();
    let calls = house.sim.soap_log().len();
    let cleared = dj.steer(at, &mut store, &DjSteer::Clear, &clock).unwrap();
    assert!(cleared.changed);
    assert!(store.dj_session(&house.coordinator.0).unwrap().is_none());
    assert_eq!(dj.state().plan_inputs, inputs);
    assert_eq!(dj.state().moods.get("focus"), Some(&focus));
    assert!(dj.state().planned, "the valid plan was not disturbed");
    assert!(
        library.take_fresh(),
        "automatic processing still owns this notice"
    );
    assert!(
        !dj.steer(at, &mut store, &DjSteer::Clear, &clock)
            .unwrap()
            .changed,
        "clearing again is still a no-op while files are invalid"
    );
    assert_eq!(house.sim.soap_log().len(), calls);
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
}

#[test]
fn strict_empty_selection_has_the_same_typed_error_in_readiness_start_and_rehearsal() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let dj = SpotifyDj::new(None);
    let clock = clock();
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One")]).unwrap();
    let direction = DjSteer::Set {
        mood: None,
        constraints: SteerConstraints {
            include_genres: vec!["jazz".into()],
            strict: true,
            ..SteerConstraints::default()
        },
        for_secs: Some(600),
    };
    let calls = house.sim.soap_log().len();
    let ready = dj
        .start_ready(at, &store, Some(&direction), &clock)
        .unwrap_err();
    assert!(store.dj_session(&house.coordinator.0).unwrap().is_none());
    assert!(dj.state().feeds.is_empty());
    dj.steer(at, &mut store, &direction, &clock).unwrap();
    let preview = dj
        .rehearse(at, &store, &rehearsal(&clock), &clock)
        .unwrap_err();
    let started = dj.act(at, &mut store, DjAction::Start, &clock).unwrap_err();
    for error in [ready, preview, started] {
        assert_eq!(error.code, fsonos_api::ErrorCode::DjPoolEmpty, "{error:?}");
        assert!(
            error.detail.contains("no music matches strict steering"),
            "{error:?}"
        );
    }
    assert!(dj.state().feeds.is_empty());
    assert!(
        house.sim.soap_log()[calls..]
            .iter()
            .all(|call| call.action == "Browse" || call.action.starts_with("Get"))
    );
    clock.advance(chrono::TimeDelta::seconds(600));
    dj.start_ready(at, &store, None, &clock).unwrap();
    dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
    assert!(
        dj.feeds(&house.coordinator),
        "the strict session expired normally"
    );
}

#[test]
fn strict_avoids_refuse_an_empty_pool_without_changing_playback_and_unset_recovers() {
    use fsonos_api::surface::dj_prefs::PrefChange;
    use fsonos_proto::content::{QUEUE, browse_snapshot};

    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let host = house.sim.player("Den").unwrap().ip;
    let dj = SpotifyDj::new(Some(data_dir()));
    let clock = clock();
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Fixture Artist")]).unwrap();
    control::set_av_transport_uri(
        &lan,
        host,
        "x-rincon-mp3radio://example.invalid/strict-avoids.mp3",
        "",
    )
    .unwrap();
    control::play(&lan, host).unwrap();
    control::set_volume(&lan, host, 67).unwrap();
    let queue = browse_snapshot(&lan, host, QUEUE).unwrap();
    let playback =
        fsonos_core::control::playback(&lan, &house.households, &house.coordinator).unwrap();
    let calls = house.sim.soap_log().len();
    dj.prefer(&PrefChange::Set {
        key: "avoid.artists".into(),
        value: "Fixture Artist".into(),
    })
    .unwrap();
    dj.start_ready(at, &store, None, &clock).unwrap();
    dj.prefer(&PrefChange::Set {
        key: "strict_avoids".into(),
        value: "true".into(),
    })
    .unwrap();

    let ready = dj.start_ready(at, &store, None, &clock).unwrap_err();
    let preview = dj
        .rehearse(at, &store, &rehearsal(&clock), &clock)
        .unwrap_err();
    let started = dj.act(at, &mut store, DjAction::Start, &clock).unwrap_err();
    for error in [ready, preview, started] {
        assert_eq!(error.code, fsonos_api::ErrorCode::DjPoolEmpty, "{error:?}");
        assert!(error.detail.contains("strict avoids"), "{error:?}");
    }
    assert!(dj.state().feeds.is_empty());
    assert!(store.dj_session(&house.coordinator.0).unwrap().is_none());
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
    assert!(
        house.sim.soap_log()[calls..]
            .iter()
            .all(|call| call.action == "Browse" || call.action.starts_with("Get"))
    );
    assert_eq!(browse_snapshot(&lan, host, QUEUE).unwrap(), queue);
    assert_eq!(
        fsonos_core::control::playback(&lan, &house.households, &house.coordinator).unwrap(),
        playback
    );
    assert_eq!(control::get_volume(&lan, host).unwrap(), 67);

    let reset = dj
        .prefer(&PrefChange::Unset {
            key: "strict_avoids".into(),
            value: None,
        })
        .unwrap();
    assert!(reset.changed && !reset.preferences.strict_avoids);
    assert_eq!(reset.preferences.avoid.artists, ["Fixture Artist"]);
    dj.start_ready(at, &store, None, &clock).unwrap();
    dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
    assert!(dj.feeds(&house.coordinator));
}

#[test]
#[allow(clippy::field_reassign_with_default)] // Core keeps its interpolation clock private.
fn invalid_steering_defers_refills_without_touching_the_queue_and_clear_recovers() {
    for malformed in [false, true] {
        let house = House::new();
        let lan = house.sim.lan();
        let at = house.speakers(&lan);
        let dj = SpotifyDj::new(None);
        let clock = clock();
        let mut store = MemStore::default();
        apply_library_read(&mut store, &[song(1, "Artist One"), song(2, "Artist Two")]).unwrap();
        dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
        let before = dj.state().feeds[&house.coordinator].snapshot();
        let host = house.sim.player("Den").unwrap().ip;
        control::next(&lan, host).unwrap();
        let position = control::get_position_info(&lan, host).unwrap();
        let mut playback = PlayerPlayback::default();
        playback.transport = Some(TransportState::Playing);
        playback.media_uri = Some(control::get_media_info(&lan, host).unwrap().uri);
        playback.queue_position = Some(position.track);
        playback.track_uri = Some(position.uri.clone());
        playback.queue_length = Some(2);
        store
            .save_dj_session(&fsonos_core::store::DjSession {
                coordinator: house.coordinator.0.clone(),
                mood: (!malformed).then(|| "deleted-synthetic-mood".into()),
                constraints: Some(if malformed {
                    "{".into()
                } else {
                    r#"{"strict":true}"#.into()
                }),
                expires: i64::MAX,
            })
            .unwrap();
        let calls = house.sim.soap_log().len();
        dj.on_playback(at, &mut store, &playback, &clock);
        assert_eq!(
            house.sim.soap_log().len(),
            calls,
            "no speaker reads or writes after an unavailable steer"
        );
        assert_eq!(dj.state().feeds[&house.coordinator].snapshot(), before);
        assert!(dj.state().refill_retries.contains_key(&house.coordinator));
        let status = dj.status(at, &store, Some(position.track), &clock).unwrap();
        assert!(status.running);
        assert_eq!(status.steering.source, "unavailable");
        assert!(
            status
                .problem
                .unwrap()
                .contains("New selections are deferred")
        );
        assert_eq!(
            control::get_position_info(&lan, host).unwrap().uri,
            position.uri
        );
        dj.steer(at, &mut store, &DjSteer::Clear, &clock).unwrap();
        dj.on_playback(at, &mut store, &playback, &clock);
        assert!(!dj.state().refill_retries.contains_key(&house.coordinator));
        let after = dj.state().feeds[&house.coordinator].snapshot().unwrap();
        assert_eq!(after.queued.len(), 2, "normal feeding resumes after repair");
        assert!(
            dj.status(at, &store, Some(position.track), &clock)
                .unwrap()
                .problem
                .is_none()
        );
    }
}

#[test]
fn a_future_program_conflict_rejects_the_rehearsal_instead_of_dropping_strict_steering() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let dj = SpotifyDj::new(None);
    let clock =
        FakeClock::new(chrono::DateTime::parse_from_rfc3339("2026-10-22T17:30:00Z").unwrap());
    let mut store = MemStore::default();
    let mut long_song = song(1, "Artist One");
    long_song.duration_secs = Some(3600);
    apply_library_read(&mut store, &[long_song]).unwrap();
    dj.steer(
        at,
        &mut store,
        &DjSteer::Set {
            mood: None,
            constraints: SteerConstraints {
                min_work_minutes: Some(40),
                strict: true,
                ..SteerConstraints::default()
            },
            for_secs: None,
        },
        &clock,
    )
    .unwrap();
    let calls = house.sim.soap_log().len();
    let error = dj
        .rehearse(at, &store, &rehearsal(&clock), &clock)
        .unwrap_err();
    assert_eq!(error.code, fsonos_api::ErrorCode::InvalidArgument);
    assert!(
        error
            .detail
            .contains("min_work_minutes 40 exceeds max_work_minutes 30"),
        "{error:?}"
    );
    assert_eq!(house.sim.soap_log().len(), calls, "preview remains offline");
    assert!(store.recent_plays(None, 100).unwrap().is_empty());
}

#[test]
#[allow(clippy::field_reassign_with_default)] // Core keeps its interpolation clock private.
fn strict_top_up_keeps_playing_the_retained_work_when_no_new_work_matches() {
    let house = House::new();
    let lan = house.sim.lan();
    let at = house.speakers(&lan);
    let dj = SpotifyDj::new(None);
    let clock = clock();
    let mut store = MemStore::default();
    apply_library_read(&mut store, &[song(1, "Artist One"), song(2, "Artist Two")]).unwrap();
    dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
    let queued = dj.state().feeds[&house.coordinator]
        .snapshot()
        .unwrap()
        .queued;
    dj.steer(
        at,
        &mut store,
        &DjSteer::Set {
            mood: None,
            constraints: SteerConstraints {
                exclude_genres: vec!["pop".into()],
                strict: true,
                ..SteerConstraints::default()
            },
            for_secs: None,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(
        dj.state().feeds[&house.coordinator]
            .snapshot()
            .unwrap()
            .queued,
        queued
    );
    let host = house.sim.player("Den").unwrap().ip;
    control::next(&lan, host).unwrap();
    let position = control::get_position_info(&lan, host).unwrap();
    let mut playback = PlayerPlayback::default();
    playback.transport = Some(TransportState::Playing);
    playback.media_uri = Some(control::get_media_info(&lan, host).unwrap().uri);
    playback.queue_position = Some(position.track);
    playback.track_uri = Some(position.uri.clone());
    playback.queue_length = Some(2);
    let calls = house.sim.soap_log().len();
    dj.on_playback(at, &mut store, &playback, &clock);
    let status = dj.status(at, &store, Some(position.track), &clock).unwrap();
    assert!(status.running);
    assert!(status.steering.constraints.strict);
    assert!(
        status
            .problem
            .unwrap()
            .contains("no music matches strict steering")
    );
    assert_eq!(
        control::get_position_info(&lan, host).unwrap().uri,
        position.uri
    );
    assert!(house.sim.soap_log()[calls..].iter().all(|call| {
        !call.action.starts_with("Add")
            && !matches!(call.action.as_str(), "Play" | "Seek" | "SetAVTransportURI")
    }));
    assert_eq!(
        dj.state().feeds[&house.coordinator].queued()[0].work_key,
        queued[1].work_key
    );
}

#[test]
fn another_database_connection_publishes_music_and_retires_an_adopted_account() {
    let database = data_dir().with_file_name("catalog.db");
    let mut writer = SqliteStore::open(&database).unwrap();
    writer
        .adopt_spotify_library_owner("original-owner")
        .unwrap();
    apply_library_read(&mut writer, &[song(1, "Artist One")]).unwrap();
    let reader = SqliteStore::open(&database).unwrap();
    let mut state = State::default();
    state.refresh(&reader, None, 0).unwrap();
    assert_eq!(state.pool.works()[0].composer, "Artist One");

    apply_library_read(&mut writer, &[song(2, "Artist Two")]).unwrap();
    state.refresh(&reader, None, 1).unwrap();
    assert_eq!(state.pool.works()[0].composer, "Artist Two");

    writer
        .adopt_spotify_library_owner("replacement-owner")
        .unwrap();
    state.refresh(&reader, None, 2).unwrap();
    assert!(
        state.pool.is_empty(),
        "adoption retires the previous account before new music is published"
    );
    apply_library_read(&mut writer, &[song(3, "Artist Three")]).unwrap();
    state.refresh(&reader, None, 3).unwrap();
    assert_eq!(state.pool.works()[0].composer, "Artist Three");
}

#[test]
#[allow(clippy::field_reassign_with_default)] // Core keeps its interpolation clock private.
fn automatic_refill_observes_publication_without_a_sync_notice_on_s1_and_s2() {
    for s1 in [true, false] {
        let house = House::for_generation(s1);
        let lan = house.sim.lan();
        let at = house.speakers(&lan);
        let dj = SpotifyDj::new(None);
        let mut store = MemStore::default();
        store.adopt_spotify_library_owner("original-owner").unwrap();
        apply_library_read(&mut store, &[song(1, "Artist One"), song(2, "Artist Two")]).unwrap();
        let clock = clock();
        dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
        let before = dj.state().feeds[&house.coordinator].snapshot().unwrap();
        assert_eq!(before.queued.len(), 2);
        apply_library_read(&mut store, &[song(3, "Fresh Artist")]).unwrap();

        let host = house.sim.player("Den").unwrap().ip;
        control::next(&lan, host).unwrap();
        let position = control::get_position_info(&lan, host).unwrap();
        let mut playback = PlayerPlayback::default();
        playback.transport = Some(TransportState::Playing);
        playback.media_uri = Some(control::get_media_info(&lan, host).unwrap().uri);
        playback.queue_position = Some(position.track);
        playback.track_uri = Some(position.uri.clone());
        playback.queue_length = Some(2);
        dj.on_playback(at, &mut store, &playback, &clock);
        let after = dj.state().feeds[&house.coordinator].snapshot().unwrap();
        assert_eq!(after.played, before.queued[..1]);
        assert_eq!(after.queued[0], before.queued[1]);
        assert_eq!(after.queued[1].composer, "Fresh Artist");
        assert_eq!(after.queued[1].movements[0].position, Some(3));
        assert_eq!(
            control::get_position_info(&lan, host).unwrap().uri,
            position.uri,
            "publication changes future picks without replacing queued playback"
        );
    }
}

#[test]
#[allow(clippy::field_reassign_with_default)] // Core keeps its interpolation clock private.
fn failed_rebuild_after_account_adoption_blocks_skip_and_stale_refill_on_s1_and_s2() {
    for s1 in [true, false] {
        let house = House::for_generation(s1);
        let lan = house.sim.lan();
        let at = house.speakers(&lan);
        let moods_file = data_dir();
        let dj = SpotifyDj::new(Some(moods_file.clone()));
        let mut store = MemStore::default();
        store.adopt_spotify_library_owner("original-owner").unwrap();
        apply_library_read(&mut store, &[song(1, "Artist One"), song(2, "Artist Two")]).unwrap();
        let clock = clock();
        dj.act(at, &mut store, DjAction::Start, &clock).unwrap();
        let before = dj.state().feeds[&house.coordinator].snapshot().unwrap();

        // A sync has adopted a verified replacement account, but publication
        // has not completed. A separate bad preference edit blocks rebuilding.
        store
            .adopt_spotify_library_owner("replacement-owner")
            .unwrap();
        let preferences = moods_file.with_file_name("preferences.toml");
        std::fs::write(&preferences, "energy = 'broken'\n").unwrap();
        let calls = house.sim.soap_log().len();
        assert!(dj.act(at, &mut store, DjAction::Skip, &clock).is_err());
        assert_eq!(house.sim.soap_log().len(), calls);
        assert_eq!(
            dj.state().feeds[&house.coordinator].snapshot().unwrap(),
            before
        );
        assert!(dj.state().pool.is_empty());

        let host = house.sim.player("Den").unwrap().ip;
        control::next(&lan, host).unwrap();
        let position = control::get_position_info(&lan, host).unwrap();
        let mut playback = PlayerPlayback::default();
        playback.transport = Some(TransportState::Playing);
        playback.media_uri = Some(control::get_media_info(&lan, host).unwrap().uri);
        playback.queue_position = Some(position.track);
        playback.track_uri = Some(position.uri.clone());
        playback.queue_length = Some(2);
        let calls = house.sim.soap_log().len();
        dj.on_playback(at, &mut store, &playback, &clock);
        assert!(
            house.sim.soap_log()[calls..].iter().all(|call| !matches!(
                call.action.as_str(),
                "AddURIToQueue" | "AddMultipleURIsToQueue" | "Seek" | "Play"
            )),
            "automatic refill cannot select the retired account during rebuild backoff"
        );
        let held = dj.state().feeds[&house.coordinator].snapshot().unwrap();
        assert_eq!(held.queued, before.queued[1..]);
        assert_eq!(
            control::get_position_info(&lan, host).unwrap().uri,
            position.uri
        );

        std::fs::write(&preferences, "# repaired\n").unwrap();
        apply_library_read(&mut store, &[song(3, "Fresh Artist")]).unwrap();
        // Advance the maintenance retry boundary without a wall-clock sleep.
        {
            let mut state = dj.state();
            state.plan_retry_at = Some(Instant::now());
            state.refill_retries.clear();
        }
        dj.on_playback(at, &mut store, &playback, &clock);
        let resumed = dj.state().feeds[&house.coordinator].snapshot().unwrap();
        assert_eq!(resumed.queued[0], before.queued[1]);
        assert_eq!(resumed.queued[1].composer, "Fresh Artist");
        assert_eq!(
            control::get_position_info(&lan, host).unwrap().uri,
            position.uri,
            "automatic recovery appends fresh music without restarting playback"
        );
        dj.act(at, &mut store, DjAction::Skip, &clock).unwrap();
        assert_eq!(control::get_position_info(&lan, host).unwrap().track, 3);
    }
}
