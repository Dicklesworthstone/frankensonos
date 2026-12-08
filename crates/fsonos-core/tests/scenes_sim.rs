//! Scenes against `fsonos-sim` over real loopback sockets, in both
//! generations: save the house, change it, apply the scene, and get the
//! same house back.

use fsonos_core::dj_direction::DjDirection;
use fsonos_core::fade::Fader;
use fsonos_core::scenes::{
    self, ApplyOptions, PlayingDj, Scene, SceneError, SceneGroup, SceneHooks, SceneOp, SceneSource,
};
use fsonos_core::snapshot;
use fsonos_core::store::MemStore;
use fsonos_core::{HouseholdState, control, favorites, resolve_room};
use fsonos_proto::control as soap;
use fsonos_proto::didl::{SpotifyContainer, spotify_uri_from_renderer_uri};
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

fn sim() -> SimHandle {
    SimHousehold::builder()
        .s1([
            SimPlayerSpec::new("Kitchen", SimModel::Play5Gen1),
            SimPlayerSpec::new("Office", SimModel::Play5Gen1),
            SimPlayerSpec::new("Den", SimModel::Play5Gen1),
        ])
        .s2([
            SimPlayerSpec::new("Living Room", SimModel::One),
            SimPlayerSpec::new("Bedroom", SimModel::Play1),
        ])
        .spawn()
        .unwrap()
}

fn houses(sim: &SimHandle, lan: &SimLan) -> Vec<HouseholdState> {
    ["Kitchen", "Living Room"]
        .iter()
        .map(|room| {
            let mut st = HouseholdState::default();
            st.apply_topology(&get_zone_group_state(lan, sim.player(room).unwrap().ip).unwrap());
            st
        })
        .collect()
}

fn id(h: &[HouseholdState], room: &str) -> PlayerId {
    resolve_room(h, room).unwrap().player.id.clone()
}

fn play_favorite(lan: &SimLan, h: &[HouseholdState], room: &str, title: &str) {
    let coordinator = resolve_room(h, room).unwrap().coordinator.id.clone();
    let all = favorites::list(lan, h, &coordinator).unwrap();
    let favorite = favorites::find(&all, title).unwrap();
    favorites::play(lan, h, &coordinator, favorite).unwrap();
}

/// Plan and apply `scene` the way a surface does: snapshot its zones, diff,
/// run.
fn apply(
    lan: &SimLan,
    h: &[HouseholdState],
    scene: &Scene,
    options: &ApplyOptions<'_>,
) -> (Vec<SceneOp>, scenes::SceneReport) {
    let snaps: Vec<_> = scenes::zones(scene, h)
        .iter()
        .map(|z| snapshot::capture(lan, h, z, 0).unwrap())
        .collect();
    let plan = scenes::plan_apply(scene, h, &snaps).unwrap();
    let report = scenes::apply(lan, h, &plan, options);
    (plan.ops, report)
}

/// `scene` with its groups in a stable order, for comparing.
fn sorted(mut scene: Scene) -> Scene {
    scene
        .groups
        .sort_by(|a, b| a.coordinator.cmp(&b.coordinator));
    scene
}

/// What `op` does, in a word, to list a plan.
fn op_name(op: &SceneOp) -> &'static str {
    match op {
        SceneOp::Leave { .. } => "leave",
        SceneOp::Join { .. } => "join",
        SceneOp::Volume { .. } => "volume",
        SceneOp::Mute { .. } => "mute",
        SceneOp::Favorite { .. } => "favorite",
        SceneOp::SonosPlaylist { .. } => "sonos_playlist",
        SceneOp::SonosPlaylistTracks { .. } => "sonos_playlist_tracks",
        SceneOp::LineIn { .. } => "line_in",
        SceneOp::TvInput { .. } => "tv_input",
        SceneOp::Uri { .. } => "uri",
        SceneOp::Tracks { .. } => "tracks",
        SceneOp::Queue { .. } => "queue",
        SceneOp::QueueBackup { .. } => "queue_backup",
        SceneOp::Dj { .. } => "dj",
        SceneOp::Play { .. } => "play",
        SceneOp::Pause { .. } => "pause",
    }
}

#[test]
fn a_saved_scene_brings_the_house_back_in_both_generations() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    play_favorite(&lan, &h, "Kitchen", "Sim Radio");
    play_favorite(&lan, &h, "Living Room", "Aria");
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    for (room, level) in [
        ("Kitchen", 30),
        ("Office", 20),
        ("Den", 12),
        ("Living Room", 25),
    ] {
        control::set_volume(&lan, &h, &id(&h, room), level).unwrap();
    }
    control::set_mute(&lan, &h, &id(&h, "Den"), true).unwrap();

    let h = houses(&sim, &lan);
    let scene = scenes::capture(&lan, &h, " Evening ", &[], 0).unwrap();
    assert_eq!(scene.name, "Evening");
    let kitchen = scene
        .groups
        .iter()
        .find(|g| g.coordinator == "Kitchen")
        .unwrap();
    assert_eq!(kitchen.members, ["Office"]);
    assert_eq!(kitchen.playing, Some(true));
    assert!(
        matches!(&kitchen.source, SceneSource::Favorite { name, uri: Some(_) } if name == "Sim Radio"),
        "{scene:#?}"
    );
    let living = scene
        .groups
        .iter()
        .find(|g| g.coordinator == "Living Room")
        .unwrap();
    assert!(matches!(&living.source, SceneSource::Favorite { name, .. } if name == "Aria"));
    let den = scene
        .groups
        .iter()
        .find(|g| g.coordinator == "Den")
        .unwrap();
    assert_eq!(den.source, SceneSource::Keep);
    assert_eq!(den.playing, Some(false));
    // Where the DJ plays, the scene has the DJ, whatever the group is on.
    let djs = [PlayingDj {
        coordinator: id(&h, "Den"),
        mood: Some("calm".into()),
        direction: None,
    }];
    let with_dj = scenes::capture(&lan, &h, "Evening", &djs, 0).unwrap();
    let den = with_dj.groups.iter().find(|g| g.coordinator == "Den");
    assert_eq!(
        den.map(|g| &g.source),
        Some(&SceneSource::Dj {
            mood: Some("calm".into()),
            direction: None,
        })
    );
    // Kitchen+Office, Den, Living Room, Bedroom.
    assert_eq!(scene.groups.len(), 4);
    assert_eq!((scene.volumes["Den"], scene.mutes["Den"]), (12, true));

    let mut store = MemStore::default();
    scenes::save(&mut store, &scene, 1_000).unwrap();
    let scene = scenes::load(&store, "evening").unwrap();

    // Change everything the scene covers.
    control::leave(&lan, &h, &id(&h, "Office")).unwrap();
    control::join(&lan, &h, &id(&h, "Den"), &id(&h, "Kitchen")).unwrap();
    control::set_volume(&lan, &h, &id(&h, "Kitchen"), 60).unwrap();
    control::set_mute(&lan, &h, &id(&h, "Den"), false).unwrap();
    control::pause(&lan, &h, &id(&h, "Kitchen")).unwrap();
    play_favorite(&lan, &h, "Living Room", "Nocturne in E-flat");
    control::join(&lan, &h, &id(&h, "Bedroom"), &id(&h, "Living Room")).unwrap();

    let h = houses(&sim, &lan);
    let (ops, report) = apply(&lan, &h, &scene, &ApplyOptions::default());
    assert!(report.is_complete(), "{report:#?}");
    assert_eq!(report.done, ops);
    let names: Vec<&str> = ops.iter().map(op_name).collect();
    assert_eq!(
        names,
        [
            "leave", "leave", "join", "volume", "mute", "play", "pause", "favorite", "pause"
        ],
        "Den and Bedroom out and explicitly silent, Office in, Kitchen's level and Den's mute, \
         Kitchen resumes its station, Living Room gets Aria back: {ops:#?}"
    );

    // The same house again, and nothing left to do.
    let h = houses(&sim, &lan);
    let again = scenes::capture(&lan, &h, "Evening", &[], 0).unwrap();
    assert_eq!(sorted(again), sorted(scene.clone()));
    let (ops, _) = apply(&lan, &h, &scene, &ApplyOptions::default());
    assert_eq!(ops, []);
}

/// Records what the DJ was asked to do.
#[derive(Default)]
struct Dj(Mutex<Vec<(PlayerId, Option<String>)>>);

impl SceneHooks for Dj {
    fn start_dj(&self, coordinator: &PlayerId, mood: Option<&str>) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((coordinator.clone(), mood.map(str::to_string)));
        Ok(())
    }
}

#[test]
fn volumes_fade_the_dj_is_asked_and_failures_are_reported() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    let scene = Scene {
        name: "Calm".into(),
        groups: vec![
            SceneGroup {
                coordinator: "Den".into(),
                members: vec!["Office".into()],
                source: SceneSource::Dj {
                    mood: Some("calm".into()),
                    direction: None,
                },
                playing: Some(true),
            },
            SceneGroup {
                coordinator: "Kitchen".into(),
                members: Vec::new(),
                source: SceneSource::Favorite {
                    name: "No Such Station".into(),
                    uri: None,
                },
                playing: Some(true),
            },
        ],
        volumes: [("Den", 40), ("Office", 40), ("Kitchen", 5)]
            .iter()
            .map(|(r, v)| ((*r).to_string(), *v))
            .collect(),
        mutes: BTreeMap::new(),
        writer: None,
    };
    let fader = Fader::with_timing(Duration::from_millis(5), Duration::from_millis(5));
    let dj = Dj::default();
    let options = ApplyOptions {
        fade: Some((&fader, Duration::from_millis(100))),
        hooks: &dj,
    };
    let (_, report) = apply(&lan, &h, &scene, &options);
    assert_eq!(report.failed.len(), 1, "{report:#?}");
    let (op, why) = &report.failed[0];
    assert!(matches!(op, SceneOp::Favorite { name, .. } if name == "No Such Station"));
    assert!(why.contains("No Such Station"), "{why}");
    assert_eq!(
        *dj.0.lock().unwrap(),
        [(id(&h, "Den"), Some("calm".into()))]
    );
    let h = houses(&sim, &lan);
    for (room, level) in [("Den", 40), ("Office", 40), ("Kitchen", 5)] {
        let ip = resolve_room(&h, room).unwrap().player.ip;
        assert_eq!(soap::get_volume(&lan, ip).unwrap(), level, "{room}");
    }
    assert_eq!(
        resolve_room(&h, "Office").unwrap().coordinator.id,
        id(&h, "Den")
    );

    // Without a DJ, its op fails and says why; the rest still runs.
    let (_, report) = apply(&lan, &h, &scene, &ApplyOptions::default());
    let reasons: Vec<&str> = report.failed.iter().map(|(_, why)| why.as_str()).collect();
    assert!(
        reasons.contains(&"the DJ is not available here"),
        "{reasons:?}"
    );

    // An S1 room and an S2 room can never share a group.
    let mut across = scene;
    across.groups = vec![SceneGroup {
        coordinator: "Kitchen".into(),
        members: vec!["Living Room".into()],
        source: SceneSource::Keep,
        playing: Some(false),
    }];
    let err = scenes::plan_apply(&across, &h, &[]).unwrap_err();
    assert!(matches!(err, SceneError::CrossHousehold { .. }), "{err}");
}

/// A scene that requests a paused source never briefly starts it, including
/// when old music is playing. Exercise direct and queue-backed loads on S1/S2.
#[test]
fn paused_scene_sources_load_without_starting_even_while_old_music_plays() {
    const WANTED: &str = "x-rincon-mp3radio://stream.example.invalid/wanted.mp3";
    const OTHER: &str = "x-rincon-mp3radio://stream.example.invalid/other.mp3";
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    let uri = |uri: &str| SceneSource::Uri {
        uri: uri.into(),
        metadata: String::new(),
    };
    let favorite = |name: &str| SceneSource::Favorite {
        name: name.into(),
        uri: None,
    };
    let sources = [
        uri(WANTED),
        uri("spotify:track:0123456789ABCDEFabcdef"),
        uri("spotify:album:0123456789ABCDEFabcdef"),
        uri("spotify:playlist:0123456789ABCDEFabcdef"),
        uri("spotify:episode:0123456789ABCDEFabcdef"),
        favorite("Sim Radio"),
        favorite("Nocturne in E-flat"),
        favorite("Sim Symphonies"),
    ];
    for room in ["Den", "Living Room"] {
        let host = resolve_room(&h, room).unwrap().player.ip;
        let coordinator = id(&h, room);
        let catalog = favorites::list(&lan, &h, &coordinator).unwrap();
        for source in &sources {
            let (expected, container) = match source {
                SceneSource::Uri { uri, .. } => (uri.clone(), SpotifyContainer::of(uri).is_some()),
                SceneSource::Favorite { name, .. } => {
                    let favorite = favorites::find(&catalog, name).unwrap();
                    (
                        favorite.uri.clone().unwrap(),
                        favorite.kind == favorites::FavoriteKind::Container,
                    )
                }
                _ => unreachable!(),
            };
            let scene = Scene {
                name: "Quiet".into(),
                groups: vec![SceneGroup {
                    coordinator: room.into(),
                    members: Vec::new(),
                    source: source.clone(),
                    playing: Some(false),
                }],
                volumes: BTreeMap::new(),
                mutes: BTreeMap::new(),
                writer: None,
            };
            for initial in [
                TransportState::Playing,
                TransportState::Paused,
                TransportState::Stopped,
            ] {
                soap::set_av_transport_uri(&lan, host, OTHER, "").unwrap();
                soap::play(&lan, host).unwrap();
                match initial {
                    TransportState::Paused => soap::pause(&lan, host).unwrap(),
                    TransportState::Stopped => soap::stop(&lan, host).unwrap(),
                    _ => {}
                }
                let before = sim.soap_log().len();
                let (ops, report) = apply(&lan, &h, &scene, &ApplyOptions::default());
                assert!(report.is_complete(), "{room} {source:?}: {report:?}");
                assert!(
                    sim.soap_log()[before..].iter().all(|e| e.action != "Play"),
                    "{room} {initial:?}: a Play was sent ({ops:?})"
                );
                let media = soap::get_media_info(&lan, host).unwrap();
                if container {
                    assert_eq!(media.uri, format!("x-rincon-queue:{}#0", coordinator.0));
                    assert_eq!(soap::get_position_info(&lan, host).unwrap().track, 1);
                } else {
                    assert!(
                        media.uri == expected
                            || spotify_uri_from_renderer_uri(&media.uri).as_deref()
                                == Some(expected.as_str()),
                        "{room} {source:?}: loaded {:?}",
                        media.uri
                    );
                }
                let state = soap::get_transport_info(&lan, host).unwrap().state;
                assert!(
                    matches!(state, TransportState::Paused | TransportState::Stopped),
                    "{room} {initial:?} {source:?}: {state:?}"
                );
            }
        }
    }
}

fn desired(args: &[(String, String)]) -> Option<u8> {
    args.iter()
        .find(|(name, _)| name == "DesiredVolume")
        .and_then(|(_, level)| level.parse().ok())
}

#[test]
fn a_faded_scene_fades_its_rooms_together_and_fades_in_what_starts() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    // The Den plays at 10; the Kitchen is idle, already at the scene's 30.
    play_favorite(&lan, &h, "Den", "Sim Radio");
    control::set_volume(&lan, &h, &id(&h, "Den"), 10).unwrap();
    control::set_volume(&lan, &h, &id(&h, "Kitchen"), 30).unwrap();
    let group = |room: &str, source| SceneGroup {
        coordinator: room.into(),
        members: Vec::new(),
        source,
        playing: Some(true),
    };
    let scene = Scene {
        name: "Morning".into(),
        groups: vec![
            group(
                "Kitchen",
                SceneSource::Favorite {
                    name: "Sim Radio".into(),
                    uri: None,
                },
            ),
            group("Den", SceneSource::Keep),
        ],
        volumes: [("Kitchen", 30), ("Den", 40)]
            .iter()
            .map(|(r, v)| ((*r).to_string(), *v))
            .collect(),
        mutes: BTreeMap::new(),
        writer: None,
    };
    let fader = Fader::with_timing(Duration::from_millis(5), Duration::from_millis(5));
    let dj = Dj::default();
    let options = ApplyOptions {
        fade: Some((&fader, Duration::from_millis(50))),
        hooks: &dj,
    };
    let before = sim.soap_log().len();
    let (ops, report) = apply(&lan, &h, &scene, &options);
    assert!(report.is_complete(), "{report:#?}");
    assert!(
        !ops.iter()
            .any(|op| matches!(op, SceneOp::Volume { room, .. } if room == "Kitchen")),
        "the Kitchen is at its level already: {ops:?}"
    );
    assert_eq!(
        report.faded, 2,
        "the Den up and the Kitchen in: {report:#?}"
    );

    let log = sim.soap_log().split_off(before);
    // Where in the log each SetVolume a room got is, and its level.
    let levels = |room: &str| -> Vec<(usize, u8)> {
        log.iter()
            .enumerate()
            .filter(|(_, e)| e.room == room && e.action == "SetVolume")
            .filter_map(|(i, e)| Some((i, desired(&e.args)?)))
            .collect()
    };
    let (kitchen, den) = (levels("Kitchen"), levels("Den"));
    let started = log
        .iter()
        .position(|e| e.room == "Kitchen" && e.action == "SetAVTransportURI")
        .expect("the favorite was started");
    // The Kitchen starts with the scene: silenced, started, then faded in.
    assert_eq!(kitchen.first().map(|l| l.1), Some(0), "{kitchen:?}");
    assert_eq!(kitchen.last().map(|l| l.1), Some(30), "{kitchen:?}");
    assert!(
        kitchen[0].0 < started && started < kitchen[kitchen.len() - 1].0,
        "silence, the source, then the fade: {kitchen:?} around {started}"
    );
    // The Den was playing: it fades from where it is, never through silence.
    assert!(den.iter().all(|l| l.1 >= 10), "{den:?}");
    assert_eq!(den.last().map(|l| l.1), Some(40), "{den:?}");
    // One fade for both rooms: their steps interleave.
    assert!(
        den[0].0 < kitchen[kitchen.len() - 1].0 && kitchen[1].0 < den[den.len() - 1].0,
        "{kitchen:?} {den:?}"
    );
}

#[test]
fn a_quiet_scene_still_pauses_when_its_playback_snapshot_failed() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    for room in ["Den", "Living Room"] {
        play_favorite(&lan, &h, room, "Sim Radio");
        let coordinator = id(&h, room);
        let host = resolve_room(&h, room).unwrap().coordinator.ip;
        let uri = soap::get_media_info(&lan, host).unwrap().uri;
        let scene = Scene {
            name: "Quiet".into(),
            groups: vec![SceneGroup {
                coordinator: room.into(),
                members: Vec::new(),
                source: SceneSource::Keep,
                playing: Some(false),
            }],
            volumes: BTreeMap::new(),
            mutes: BTreeMap::new(),
            writer: None,
        };
        sim.upnp_fault(room, "GetTransportInfo", 501).unwrap();
        assert!(snapshot::capture(&lan, &h, &coordinator, 0).is_err());
        sim.clear_faults(room).unwrap();

        // Surfaces keep applying independent scene operations after a failed
        // snapshot. Missing proof of inactivity must not become a silent no-op.
        let plan = scenes::plan_apply(&scene, &h, &[]).unwrap();
        assert_eq!(
            plan.ops,
            [SceneOp::Pause {
                coordinator: coordinator.clone(),
            }]
        );
        let before = sim.soap_log().len();
        let report = scenes::apply(&lan, &h, &plan, &ApplyOptions::default());
        assert!(report.is_complete(), "{room}: {report:?}");
        let log = sim.soap_log();
        let writes: Vec<_> = log[before..]
            .iter()
            .filter(|entry| !entry.action.starts_with("Get"))
            .map(|entry| entry.action.as_str())
            .collect();
        assert_eq!(
            writes,
            ["Pause"],
            "{room}: the source and queue stay intact"
        );
        assert_eq!(soap::get_media_info(&lan, host).unwrap().uri, uri);
        assert_eq!(
            soap::get_transport_info(&lan, host).unwrap().state,
            TransportState::Paused
        );

        // A definite refusal must report an incomplete scene, with no replay
        // or claim that the requested quiet state was established.
        soap::play(&lan, host).unwrap();
        sim.upnp_fault(room, "Pause", 501).unwrap();
        let before = sim.soap_log().len();
        let report = scenes::apply(&lan, &h, &plan, &ApplyOptions::default());
        assert!(!report.is_complete(), "{room}: {report:?}");
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, plan.ops[0]);
        assert_eq!(
            sim.soap_log()[before..]
                .iter()
                .filter(|entry| entry.action == "Pause")
                .count(),
            1
        );
        assert_eq!(
            soap::get_transport_info(&lan, host).unwrap().state,
            TransportState::Playing
        );
        sim.clear_faults(room).unwrap();
    }
}

#[test]
fn quiet_retained_sources_are_noops_when_the_transport_is_known_inactive() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    for room in ["Den", "Living Room"] {
        play_favorite(&lan, &h, room, "Sim Radio");
        let host = resolve_room(&h, room).unwrap().coordinator.ip;
        let uri = soap::get_media_info(&lan, host).unwrap().uri;
        for state in [TransportState::Paused, TransportState::Stopped] {
            soap::play(&lan, host).unwrap();
            match state {
                TransportState::Paused => soap::pause(&lan, host).unwrap(),
                _ => soap::stop(&lan, host).unwrap(),
            }
            for source in [
                SceneSource::Keep,
                SceneSource::Uri {
                    uri: uri.clone(),
                    metadata: String::new(),
                },
                SceneSource::Favorite {
                    name: "Sim Radio".into(),
                    uri: Some(uri.clone()),
                },
            ] {
                let scene = Scene {
                    name: "Quiet".into(),
                    groups: vec![SceneGroup {
                        coordinator: room.into(),
                        members: Vec::new(),
                        source,
                        playing: Some(false),
                    }],
                    volumes: BTreeMap::new(),
                    mutes: BTreeMap::new(),
                    writer: None,
                };
                let before = sim.soap_log().len();
                let (ops, report) = apply(&lan, &h, &scene, &ApplyOptions::default());
                assert!(ops.is_empty(), "{room} {state:?}: {ops:?}");
                assert!(report.is_complete(), "{room} {state:?}: {report:?}");
                assert!(
                    sim.soap_log()[before..]
                        .iter()
                        .all(|entry| entry.action.starts_with("Get") || entry.action == "Browse"),
                    "{room} {state:?}: already quiet music must not be changed"
                );
                assert_eq!(soap::get_transport_info(&lan, host).unwrap().state, state);
            }
        }
    }
}

#[derive(Default)]
struct SilentDj(Mutex<Vec<PlayingDj>>);

impl SceneHooks for SilentDj {
    fn start_dj(&self, _: &PlayerId, _: Option<&str>) -> Result<(), String> {
        panic!("a paused scene must never call the audible DJ hook")
    }

    fn load_dj_with_direction(
        &self,
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
    ) -> Result<(), String> {
        self.0.lock().unwrap().push(PlayingDj {
            coordinator: coordinator.clone(),
            mood: mood.map(str::to_string),
            direction: direction.cloned(),
        });
        Ok(())
    }
}

#[test]
fn a_paused_dj_scene_dispatches_only_the_silent_hook_without_a_fade_in() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    for room in ["Den", "Living Room"] {
        play_favorite(&lan, &h, room, "Sim Radio");
        let coordinator = id(&h, room);
        let host = resolve_room(&h, room).unwrap().coordinator.ip;
        soap::pause(&lan, host).unwrap();
        let direction = DjDirection {
            for_secs: Some(3_600),
            ..Default::default()
        };
        let scene = Scene {
            name: "Prepare the DJ".into(),
            groups: vec![SceneGroup {
                coordinator: room.into(),
                members: Vec::new(),
                source: SceneSource::Dj {
                    mood: Some("calm".into()),
                    direction: Some(direction.clone()),
                },
                playing: Some(false),
            }],
            volumes: BTreeMap::new(),
            mutes: BTreeMap::new(),
            writer: None,
        };
        let fader = Fader::default();
        let dj = SilentDj::default();
        let options = ApplyOptions {
            fade: Some((&fader, Duration::from_millis(50))),
            hooks: &dj,
        };
        let before = sim.soap_log().len();
        let (ops, report) = apply(&lan, &h, &scene, &options);
        assert!(report.is_complete(), "{room}: {report:?}");
        assert_eq!(report.faded, 0);
        assert_eq!(
            ops,
            [SceneOp::Dj {
                coordinator: coordinator.clone(),
                mood: Some("calm".into()),
                direction: Some(direction.clone()),
                start: false,
            }]
        );
        assert_eq!(
            *dj.0.lock().unwrap(),
            [PlayingDj {
                coordinator,
                mood: Some("calm".into()),
                direction: Some(direction),
            }]
        );
        assert!(
            sim.soap_log()[before..]
                .iter()
                .all(|entry| entry.action.starts_with("Get") || entry.action == "Browse"),
            "{room}: the core must not start music, pause afterward or fade in"
        );

        // Compatibility with older hooks must be an explicit refusal, never
        // a fallback to an audible start whose later Pause could fail.
        let audible_only = Dj::default();
        let report = scenes::apply(
            &lan,
            &h,
            &scenes::ScenePlan {
                ops,
                notes: Vec::new(),
            },
            &ApplyOptions {
                fade: None,
                hooks: &audible_only,
            },
        );
        assert!(!report.is_complete(), "{room}: {report:?}");
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].1.contains("paused"));
        assert!(audible_only.0.lock().unwrap().is_empty());
        assert_eq!(
            soap::get_transport_info(&lan, host).unwrap().state,
            TransportState::Paused
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PreparedDj {
    source: PlayingDj,
    start: bool,
    members: Vec<PlayerId>,
}

#[derive(Default)]
struct GroupAwareDj(Mutex<Vec<PreparedDj>>);

impl SceneHooks for GroupAwareDj {
    fn start_dj(&self, _: &PlayerId, _: Option<&str>) -> Result<(), String> {
        panic!("the scene must provide its confirmed group layout")
    }

    fn prepare_dj(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
        start: bool,
    ) -> Result<(), String> {
        let group = households
            .iter()
            .flat_map(|household| &household.groups)
            .find(|group| group.coordinator == *coordinator)
            .ok_or_else(|| format!("missing confirmed DJ coordinator {}", coordinator.0))?;
        let mut members = group.members.clone();
        members.sort_by(|a, b| a.0.cmp(&b.0));
        self.0.lock().unwrap().push(PreparedDj {
            source: PlayingDj {
                coordinator: coordinator.clone(),
                mood: mood.map(str::to_string),
                direction: direction.cloned(),
            },
            start,
            members,
        });
        Ok(())
    }
}

#[test]
fn dj_hooks_receive_the_confirmed_group_after_promoting_a_member_in_both_generations() {
    for start in [false, true] {
        let sim = sim();
        let lan = sim.lan();
        let h = houses(&sim, &lan);
        let groups = [("Kitchen", "Office"), ("Living Room", "Bedroom")];
        for (previous, next) in groups {
            control::join(&lan, &h, &id(&h, next), &id(&h, previous)).unwrap();
        }
        let initial = houses(&sim, &lan);
        for (previous, next) in groups {
            assert_eq!(
                resolve_room(&initial, next).unwrap().coordinator.id,
                id(&initial, previous)
            );
        }
        let direction = DjDirection {
            for_secs: Some(3_600),
            ..Default::default()
        };
        let scene = Scene {
            name: "Move the DJ coordinator".into(),
            groups: groups
                .iter()
                .map(|(previous, next)| SceneGroup {
                    coordinator: (*next).into(),
                    members: vec![(*previous).into()],
                    source: SceneSource::Dj {
                        mood: Some("calm".into()),
                        direction: Some(direction.clone()),
                    },
                    playing: Some(start),
                })
                .collect(),
            volumes: BTreeMap::new(),
            mutes: BTreeMap::new(),
            writer: None,
        };
        let dj = GroupAwareDj::default();
        let (_, report) = apply(
            &lan,
            &initial,
            &scene,
            &ApplyOptions {
                fade: None,
                hooks: &dj,
            },
        );
        assert!(report.is_complete(), "start={start}: {report:?}");
        let final_houses = houses(&sim, &lan);
        let calls = dj.0.lock().unwrap();
        assert_eq!(calls.len(), groups.len());
        for (previous, next) in groups {
            let coordinator = id(&initial, next);
            let call = calls
                .iter()
                .find(|call| call.source.coordinator == coordinator)
                .unwrap();
            let mut members = vec![id(&initial, previous), coordinator.clone()];
            members.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                *call,
                PreparedDj {
                    source: PlayingDj {
                        coordinator: coordinator.clone(),
                        mood: Some("calm".into()),
                        direction: Some(direction.clone()),
                    },
                    start,
                    members,
                }
            );
            for room in [previous, next] {
                assert_eq!(
                    resolve_room(&final_houses, room).unwrap().coordinator.id,
                    coordinator
                );
            }
            // The planning snapshot is still the original layout; the hook
            // received the separately confirmed state after the scene's joins.
            assert_eq!(
                resolve_room(&initial, next).unwrap().coordinator.id,
                id(&initial, previous)
            );
        }
    }
}
