//! Reusable exact-input scenes and routines over S1/S2 loopback speakers.

use chrono::{DateTime, Utc};
use fsonos_api::surface::scenes::{SceneDefinition, SceneSaveRequest};
use fsonos_api::surface::schedules::{Ran, ScheduleRequest, Scheduler};
use fsonos_api::{NoteCode, Surface};
use fsonos_core::HouseholdState;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::MemStore;
use fsonos_proto::content::{QUEUE, browse_snapshot};
use fsonos_proto::control as soap;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{HouseholdId, PlayerId, TransportState};
use serde_json::json;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const OLD: &str = "x-rincon-mp3radio://example.invalid/old.mp3";

struct Inputs {
    lan: SimLan,
    fault: Arc<AtomicU8>,
}

impl Transport for Inputs {
    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        let response = self.lan.http_get(url)?;
        if self.fault.load(Ordering::SeqCst) == 1 {
            return Ok(response.replace(
                "urn:schemas-upnp-org:service:AudioIn:1",
                "urn:schemas-upnp-org:service:RemovedAudioIn:1",
            ));
        }
        Ok(response)
    }

    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let response = self.lan.soap_post(host, path, action, body)?;
        if action.contains("#SetAVTransportURI") && body.contains("x-rincon:") {
            // Capability disappears after successful preflight and grouping.
            let _ = self
                .fault
                .compare_exchange(2, 1, Ordering::SeqCst, Ordering::SeqCst);
        }
        Ok(response)
    }
}

fn fixture(policy: Policy) -> (SimHandle, Arc<Surface>, Arc<AtomicU8>) {
    let sim = SimHousehold::builder()
        .s1([
            SimPlayerSpec::new("Listening S1", SimModel::Play1),
            SimPlayerSpec::new("Peer S1", SimModel::Play1),
            SimPlayerSpec::pair("Turntable S1", SimModel::Play5Gen1),
        ])
        .s2([
            SimPlayerSpec::new("Listening S2", SimModel::One),
            SimPlayerSpec::new("Peer S2", SimModel::One),
            SimPlayerSpec::pair("Turntable S2", SimModel::Play5Gen2),
        ])
        .spawn()
        .unwrap();
    let witnesses: Vec<_> = ["Listening S1", "Listening S2"]
        .iter()
        .map(|name| {
            let player = sim.player(name).unwrap();
            (player.ip, player.household.clone())
        })
        .collect();
    let fault = Arc::new(AtomicU8::new(0));
    let surface = Surface::new(
        Box::new(Inputs {
            lan: sim.lan(),
            fault: Arc::clone(&fault),
        }),
        Box::new(move |transport| {
            witnesses
                .iter()
                .map(|(host, id)| {
                    let mut house = HouseholdState {
                        id: Some(HouseholdId(id.clone())),
                        ..HouseholdState::default()
                    };
                    house.apply_topology(
                        &get_zone_group_state(transport, *host)
                            .map_err(fsonos_core::CoreError::from)?,
                    );
                    Ok(house)
                })
                .collect()
        }),
        policy,
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(MemStore::default()), "test");
    (sim, Arc::new(surface), fault)
}

fn source(sim: &SimHandle, generation: u8) -> String {
    sim.players()
        .iter()
        .find(|player| player.hidden && player.room == format!("Turntable S{generation}"))
        .unwrap()
        .uuid
        .clone()
}

fn definition(sim: &SimHandle, generation: u8, playing: bool) -> SceneDefinition {
    serde_json::from_value(json!({
        "groups": [{
            "coordinator": format!("Listening S{generation}"),
            "source": {"kind": "line_in", "name": source(sim, generation)},
            "playing": playing
        }]
    }))
    .unwrap()
}

fn seed(sim: &SimHandle, room: &str) {
    let host = sim.player(room).unwrap().ip;
    soap::add_uri_to_queue(
        &sim.lan(),
        host,
        "x-file-cifs://example.invalid/retained.flac",
        "",
        false,
    )
    .unwrap();
    soap::set_av_transport_uri(&sim.lan(), host, OLD, "").unwrap();
    soap::play(&sim.lan(), host).unwrap();
}

fn writes(sim: &SimHandle, from: usize) -> Vec<String> {
    sim.soap_log()[from..]
        .iter()
        .filter(|call| !call.action.starts_with("Get") && call.action != "Browse")
        .map(|call| call.action.clone())
        .collect()
}

#[test]
fn authored_scenes_recall_exact_bonded_inputs_after_regrouping_in_both_generations() {
    for generation in [1, 2] {
        for playing in [true, false] {
            let (sim, surface, _) = fixture(Policy::default());
            let room = format!("Listening S{generation}");
            let peer = format!("Peer S{generation}");
            let input_room = format!("Turntable S{generation}");
            let host = sim.player(&room).unwrap().ip;
            let input_host = sim.player(&input_room).unwrap().ip;
            seed(&sim, &room);
            seed(&sim, &input_room);
            let before_queue = browse_snapshot(&sim.lan(), host, QUEUE).unwrap();
            let before_input = browse_snapshot(&sim.lan(), input_host, QUEUE).unwrap();
            soap::join_group(
                &sim.lan(),
                host,
                &PlayerId(sim.player(&peer).unwrap().uuid.clone()),
            )
            .unwrap();
            let mut definition = definition(&sim, generation, playing);
            definition.groups[0].members.push(peer.clone());
            definition.volumes.insert(room.clone(), 18);
            let before_save = sim.soap_log().len();
            let saved = surface
                .save_scene_from(&Client::Cli, "Vinyl", &definition)
                .unwrap();
            assert!(
                writes(&sim, before_save).is_empty(),
                "saving only reads inputs"
            );
            let input = saved.groups[0].source.line_in.as_ref().unwrap();
            assert_eq!(saved.groups[0].source.kind, "line_in");
            assert_eq!(
                saved.groups[0].source.name.as_deref(),
                Some(input.player.as_str())
            );
            assert_eq!(input.player, source(&sim, generation));
            assert_eq!(input.household, sim.player(&room).unwrap().household);
            assert_eq!(input.room, input_room);
            let before_apply = sim.soap_log().len();
            let applied = surface.apply_scene(&Client::Cli, "Vinyl").unwrap();
            assert!(applied.complete && applied.changed, "{applied:?}");
            let calls = writes(&sim, before_apply);
            assert!(
                !calls.iter().any(|name| name.contains("Queue")),
                "{calls:?}"
            );
            if !playing {
                assert!(!calls.iter().any(|name| name == "Play"), "{calls:?}");
            }
            assert_eq!(
                soap::get_media_info(&sim.lan(), host).unwrap().uri,
                format!("x-rincon-stream:{}", input.player)
            );
            assert_eq!(
                soap::get_transport_info(&sim.lan(), host).unwrap().state
                    == TransportState::Playing,
                playing
            );
            assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 18);
            assert_eq!(
                browse_snapshot(&sim.lan(), host, QUEUE).unwrap(),
                before_queue
            );
            assert_eq!(
                browse_snapshot(&sim.lan(), input_host, QUEUE).unwrap(),
                before_input
            );
            assert_eq!(
                soap::get_media_info(&sim.lan(), input_host).unwrap().uri,
                OLD
            );
            let topology = get_zone_group_state(&sim.lan(), host).unwrap();
            let group = topology
                .groups
                .iter()
                .find(|group| group.coordinator.0 == sim.player(&room).unwrap().uuid)
                .unwrap();
            assert_eq!(group.members.len(), 2);
            let from = sim.soap_log().len();
            let again = surface.apply_scene(&Client::Cli, "Vinyl").unwrap();
            assert!(again.complete && !again.changed, "{again:?}");
            assert!(
                writes(&sim, from).is_empty(),
                "an already-correct input is not reselected"
            );
        }
    }
}

#[test]
fn capturing_a_live_input_stores_its_exact_identity_and_can_be_recalled() {
    let (sim, surface, _) = fixture(Policy::default());
    for generation in [1, 2] {
        let room = format!("Listening S{generation}");
        let host = sim.player(&room).unwrap().ip;
        let input = source(&sim, generation);
        soap::set_av_transport_uri(&sim.lan(), host, &format!("x-rincon-stream:{input}"), "")
            .unwrap();
        soap::play(&sim.lan(), host).unwrap();
        let scene = surface
            .save_scene_with(&Client::Cli, "Captured input", &SceneSaveRequest::default())
            .unwrap();
        let group = scene
            .groups
            .iter()
            .find(|group| group.coordinator == room)
            .unwrap();
        assert_eq!(group.source.kind, "line_in");
        assert_eq!(group.source.line_in.as_ref().unwrap().player, input);
        soap::set_av_transport_uri(&sim.lan(), host, OLD, "").unwrap();
        let applied = surface.apply_scene(&Client::Cli, "Captured input").unwrap();
        assert!(applied.complete, "{applied:?}");
        assert_eq!(
            soap::get_media_info(&sim.lan(), host).unwrap().uri,
            format!("x-rincon-stream:{input}")
        );
    }
}

#[test]
fn unavailable_input_readiness_precedes_grouping_and_cap_writes() {
    let (sim, surface, fault) = fixture(Policy::default());
    seed(&sim, "Listening S2");
    let mut definition = definition(&sim, 2, true);
    definition.groups[0].members.push("Peer S2".into());
    surface
        .save_scene_from(
            &Client::Tailnet("tag:agent".into()),
            "Ready first",
            &definition,
        )
        .unwrap();
    let host = sim.player("Listening S2").unwrap().ip;
    soap::set_volume(&sim.lan(), host, 95).unwrap();
    fault.store(1, Ordering::SeqCst);
    let before = sim.soap_log().len();
    assert!(surface.apply_scene(&Client::Cli, "Ready first").is_err());
    assert!(writes(&sim, before).is_empty());
    assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 95);
    assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, OLD);
}

#[test]
fn an_input_lost_after_regrouping_is_not_played_or_replayed() {
    let (sim, surface, fault) = fixture(Policy::default());
    let mut definition = definition(&sim, 2, true);
    definition.groups[0].members.push("Peer S2".into());
    surface
        .save_scene_from(&Client::Cli, "Recheck", &definition)
        .unwrap();
    fault.store(2, Ordering::SeqCst);
    let before = sim.soap_log().len();
    let applied = surface.apply_scene(&Client::Cli, "Recheck").unwrap();
    assert!(
        !applied.complete && applied.failed.len() == 1,
        "{applied:?}"
    );
    assert!(applied.failed[0].step.contains("line-in"));
    let log = sim.soap_log();
    assert!(log[before..].iter().all(|call| call.action != "Play"));
    assert_eq!(
        writes(&sim, before),
        ["SetAVTransportURI"],
        "only the requested grouping took place"
    );
}

#[test]
fn household_binding_and_advertised_capability_are_required_when_authoring() {
    let (sim, surface, _) = fixture(Policy::default());
    let mut definition = definition(&sim, 1, true);
    for input in [
        source(&sim, 2),
        sim.player("Listening S1").unwrap().uuid.clone(),
        "RINCON_UNKNOWN".into(),
    ] {
        definition.groups[0].source.as_mut().unwrap().name = Some(input);
        let before = sim.soap_log().len();
        assert!(
            surface
                .save_scene_from(&Client::Cli, "Refused", &definition)
                .is_err()
        );
        assert!(writes(&sim, before).is_empty());
    }
    assert!(surface.scenes(&Client::Cli).unwrap().is_empty());
}

#[test]
fn writer_and_caller_playback_caps_and_undo_are_retained() {
    let policy = Policy::from_toml("[clients.\"tag:writer\"]\nmax_volume = 22\n").unwrap();
    let (sim, surface, _) = fixture(policy);
    seed(&sim, "Listening S2");
    let host = sim.player("Listening S2").unwrap().ip;
    soap::set_volume(&sim.lan(), host, 90).unwrap();
    let before_queue = browse_snapshot(&sim.lan(), host, QUEUE).unwrap();
    surface
        .save_scene_from(
            &Client::Tailnet("tag:writer".into()),
            "Capped",
            &definition(&sim, 2, true),
        )
        .unwrap();
    let applied = surface.apply_scene(&Client::Cli, "Capped").unwrap();
    assert!(applied.complete, "{applied:?}");
    assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 22);
    let undone = surface.undo(&Client::Cli, true).unwrap().unwrap();
    assert!(undone.failures.is_empty(), "{undone:?}");
    assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, OLD);
    assert_eq!(
        browse_snapshot(&sim.lan(), host, QUEUE).unwrap(),
        before_queue
    );
}

#[test]
fn play_and_pause_permissions_cover_audible_and_silent_line_in_scenes() {
    for (tool, playing) in [("play", true), ("pause", false)] {
        for writer_denied in [false, true] {
            let policy =
                Policy::from_toml(&format!("[clients.\"tag:limited\"]\ndeny = [\"{tool}\"]\n"))
                    .unwrap();
            let (sim, surface, fault) = fixture(policy);
            let limited = Client::Tailnet("tag:limited".into());
            let cli = Client::Cli;
            let (writer, caller) = if writer_denied {
                (&limited, &cli)
            } else {
                (&cli, &limited)
            };
            surface
                .save_scene_from(writer, "Policy", &definition(&sim, 2, playing))
                .unwrap();
            fault.store(1, Ordering::SeqCst);
            let before = sim.soap_log().len();
            let applied = surface.apply_scene(caller, "Policy").unwrap();
            assert!(applied.complete && !applied.changed, "{applied:?}");
            assert!(
                applied
                    .notes
                    .iter()
                    .any(|note| note.code == NoteCode::Skipped && note.detail.contains(tool))
            );
            assert!(writes(&sim, before).is_empty());
        }
    }
}

#[test]
fn scheduled_line_in_scenes_wait_for_the_input_then_fire_once() {
    let (sim, surface, fault) = fixture(Policy::default());
    surface
        .save_scene_from(&Client::Cli, "Morning vinyl", &definition(&sim, 2, true))
        .unwrap();
    let schedule = surface
        .add_schedule(
            &Client::Cli,
            &ScheduleRequest {
                when: "in 1m".into(),
                action: "apply_scene".into(),
                scene: Some("Morning vinyl".into()),
                ..ScheduleRequest::default()
            },
        )
        .unwrap();
    let at = DateTime::parse_from_rfc3339(schedule.next.as_deref().unwrap())
        .unwrap()
        .to_utc();
    let scheduler = Scheduler::new(&surface);
    fault.store(1, Ordering::SeqCst);
    let before = sim.soap_log().len();
    assert_eq!(
        scheduler.tick_at(at, &Utc),
        [Ran::Fired {
            id: schedule.id,
            at
        }]
    );
    assert!(scheduler.wait(Duration::from_secs(10)));
    assert!(writes(&sim, before).is_empty());
    assert!(
        surface.schedules(&Client::Cli).unwrap()[0]
            .last_fired
            .is_none()
    );
    fault.store(0, Ordering::SeqCst);
    let next = at + chrono::TimeDelta::seconds(31);
    assert_eq!(
        scheduler.tick_at(next, &Utc),
        [Ran::Fired {
            id: schedule.id,
            at
        }]
    );
    assert!(scheduler.wait(Duration::from_secs(10)));
    assert!(
        surface.schedules(&Client::Cli).unwrap()[0]
            .last_fired
            .is_some()
    );
    assert!(
        scheduler
            .tick_at(next + chrono::TimeDelta::minutes(1), &Utc)
            .is_empty()
    );
    assert_eq!(
        writes(&sim, before)
            .iter()
            .filter(|action| action.as_str() == "Play")
            .count(),
        1
    );
    let host = sim.player("Listening S2").unwrap().ip;
    assert_eq!(
        soap::get_media_info(&sim.lan(), host).unwrap().uri,
        format!("x-rincon-stream:{}", source(&sim, 2))
    );
}
