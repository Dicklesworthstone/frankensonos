//! Faded pauses retain current limits through successful and interrupted cleanup.

use super::*;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::TransportState;
use std::cell::Cell;

struct Group {
    sim: SimHandle,
    houses: Vec<HouseholdState>,
    coordinator: PlayerId,
    host: IpAddr,
    members: Vec<PlayerId>,
}

impl Group {
    fn playing(s2: bool) -> Self {
        let model = if s2 {
            SimModel::One
        } else {
            SimModel::Play5Gen1
        };
        let specs = [
            SimPlayerSpec::new("Lead", model),
            SimPlayerSpec::new("Member", model),
        ];
        let builder = SimHousehold::builder();
        let sim = if s2 {
            builder.s2(specs)
        } else {
            builder.s1(specs)
        }
        .spawn()
        .unwrap();
        let lan = sim.lan();
        let host = sim.player("Lead").unwrap().ip;
        let coordinator = PlayerId(sim.player("Lead").unwrap().uuid.clone());
        soap::join_group(&lan, sim.player("Member").unwrap().ip, &coordinator).unwrap();
        soap::set_av_transport_uri(
            &lan,
            host,
            "x-rincon-mp3radio://stream.example.invalid/fade-policy.mp3",
            "",
        )
        .unwrap();
        soap::play(&lan, host).unwrap();
        for player in sim.players() {
            soap::set_volume(&lan, player.ip, 40).unwrap();
        }
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        let members = member_rooms(&house, &coordinator);
        Self {
            sim,
            houses: vec![house],
            coordinator,
            host,
            members,
        }
    }

    fn level(&self, player: &PlayerId) -> u8 {
        soap::get_volume(&self.sim.lan(), ip(&self.houses, player).unwrap()).unwrap()
    }

    fn state(&self) -> TransportState {
        soap::get_transport_info(&self.sim.lan(), self.host)
            .unwrap()
            .state
    }
}

#[test]
fn capped_pause_bounds_every_step_and_restores_after_a_refused_pause() {
    for s2 in [false, true] {
        for refuse in [false, true] {
            let group = Group::playing(s2);
            if refuse {
                group
                    .sim
                    .upnp_fault(&group.coordinator.0, "Pause", 500)
                    .unwrap();
            }
            let fader = Fader::with_timing(Duration::from_millis(5), Duration::from_millis(5));
            let mark = group.sim.soap_log().len();
            let result = fader.fade_out_and_pause_capped(
                &group.sim.lan(),
                &group.houses,
                &group.coordinator,
                Duration::from_millis(20),
                &|_, requested| Ok(requested.min(9)),
            );
            if refuse {
                assert!(matches!(
                    result,
                    Err(CoreError::Proto(ProtoError::SoapFault { code: 500, .. }))
                ));
                assert_eq!(group.state(), TransportState::Playing);
            } else {
                assert_eq!(result.unwrap(), FadeOutcome::Reached);
                assert!(matches!(
                    group.state(),
                    TransportState::Paused | TransportState::Stopped
                ));
            }
            for player in &group.members {
                assert_eq!(group.level(player), 9);
            }
            let writes = group.sim.soap_log();
            let levels: Vec<u8> = writes[mark..]
                .iter()
                .filter(|entry| entry.action == "SetVolume")
                .map(|entry| {
                    entry
                        .args
                        .iter()
                        .find(|(name, _)| name == "DesiredVolume")
                        .unwrap()
                        .1
                        .parse()
                        .unwrap()
                })
                .collect();
            assert!(!levels.is_empty());
            assert!(levels.iter().all(|level| *level <= 9), "{levels:?}");
        }
    }
}

struct NewCapAfterPause<'a> {
    lan: SimLan,
    cap: &'a Cell<u8>,
}

impl Transport for NewCapAfterPause<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let answer = self.lan.soap_post(host, path, action, body);
        if action.trim_matches('"').ends_with("#Pause") {
            self.cap.set(6);
        }
        answer
    }
}

#[test]
fn restoration_uses_a_limit_changed_while_pause_was_in_flight() {
    for s2 in [false, true] {
        for refuse in [false, true] {
            let group = Group::playing(s2);
            if refuse {
                group
                    .sim
                    .upnp_fault(&group.coordinator.0, "Pause", 500)
                    .unwrap();
            }
            let limit = Cell::new(30);
            let transport = NewCapAfterPause {
                lan: group.sim.lan(),
                cap: &limit,
            };
            let result = Fader::default().fade_out_and_pause_capped(
                &transport,
                &group.houses,
                &group.coordinator,
                Duration::ZERO,
                &|_, requested| Ok(requested.min(limit.get())),
            );
            assert_eq!(result.is_err(), refuse);
            for player in &group.members {
                assert_eq!(group.level(player), 6);
            }
        }
    }
}

#[test]
fn a_relaxed_limit_cannot_turn_an_incomplete_fade_back_up() {
    for s2 in [false, true] {
        let group = Group::playing(s2);
        let fader = Fader::with_timing(Duration::from_millis(5), Duration::from_millis(5));
        let calls = Cell::new(0);
        let first = &group.members[0];
        let mark = group.sim.soap_log().len();
        let outcome = fader
            .fade_out_and_pause_capped(
                &group.sim.lan(),
                &group.houses,
                &group.coordinator,
                Duration::from_secs(10),
                &|player, requested| {
                    if player != first {
                        return Ok(requested);
                    }
                    let call = calls.get() + 1;
                    calls.set(call);
                    if call >= 3 {
                        let _ = fader.finish_all(Duration::ZERO);
                    }
                    // Deliberately return the ceiling, not min(requested, ceiling):
                    // the core contract itself must prevent an upward fade step.
                    Ok(if call == 1 { 3 } else { 40 })
                },
            )
            .unwrap();
        assert_eq!(outcome, FadeOutcome::Reached);
        let log = group.sim.soap_log();
        let levels: Vec<u8> = log[mark..]
            .iter()
            .take_while(|entry| entry.action != "Pause")
            .filter(|entry| entry.player == first.0 && entry.action == "SetVolume")
            .map(|entry| {
                entry
                    .args
                    .iter()
                    .find(|(name, _)| name == "DesiredVolume")
                    .unwrap()
                    .1
                    .parse()
                    .unwrap()
            })
            .collect();
        assert!(
            levels.len() >= 3,
            "the fade must reach the relaxed limit before finishing: {levels:?}"
        );
        assert_eq!(levels[0], 3);
        assert!(
            levels.windows(2).all(|pair| pair[1] <= pair[0]),
            "{levels:?}"
        );
        assert_eq!(
            group.level(first),
            40,
            "restoration can use the relaxed current cap"
        );
    }
}

struct OverrideDuringLastStep<'a> {
    lan: SimLan,
    fader: &'a Fader,
    group: &'a Group,
    changed: Cell<bool>,
}

impl Transport for OverrideDuringLastStep<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if host == ip(&self.group.houses, &self.group.members[1]).unwrap()
            && action.trim_matches('"').ends_with("#SetVolume")
            && !self.changed.replace(true)
        {
            self.fader
                .set_volume(&self.lan, &self.group.houses, &self.group.members[0], 55)
                .unwrap();
        }
        self.lan.soap_post(host, path, action, body)
    }
}

#[test]
fn an_interrupted_pause_caps_its_owned_rooms_and_preserves_the_new_manual_level() {
    for s2 in [false, true] {
        let group = Group::playing(s2);
        let fader = Fader::default();
        let transport = OverrideDuringLastStep {
            lan: group.sim.lan(),
            fader: &fader,
            group: &group,
            changed: Cell::new(false),
        };
        let result = fader
            .fade_out_and_pause_capped(
                &transport,
                &group.houses,
                &group.coordinator,
                Duration::ZERO,
                &|_, requested| Ok(requested.min(7)),
            )
            .unwrap();
        assert!(matches!(result, FadeOutcome::Superseded { .. }));
        assert_eq!(group.level(&group.members[0]), 55);
        assert_eq!(group.level(&group.members[1]), 7);
        assert_eq!(group.state(), TransportState::Playing);
        assert!(
            group
                .sim
                .soap_log()
                .iter()
                .all(|entry| entry.action != "Pause")
        );
    }
}
