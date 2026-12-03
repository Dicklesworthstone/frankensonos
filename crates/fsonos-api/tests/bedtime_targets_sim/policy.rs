//! Interactive and scheduled faded pauses share current caller and room caps.

use super::*;
use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use fsonos_api::surface::schedules::{ScheduleRequest, Scheduler};
use fsonos_core::clock::{Clock, FakeClock};

const POLICY: &str = "[defaults]\nmax_volume = 50\n[rooms.Lead]\nmax_volume = 31\n[rooms.Member]\nmax_volume = 17\n[clients.\"mcp-stdio\"]\nmax_volume = 23\n[quiet_hours]\nstart = \"22:00\"\nend = \"07:00\"\nmax_volume = 11\n";
const LOWER_POLICY: &str = "[defaults]\nmax_volume = 50\n[rooms.Member]\nmax_volume = 5\n[clients.\"mcp-stdio\"]\nmax_volume = 7\n[quiet_hours]\nstart = \"22:00\"\nend = \"07:00\"\nmax_volume = 11\n";

struct SharedClock(Arc<FakeClock>);

impl Clock for SharedClock {
    fn now(&self) -> DateTime<FixedOffset> {
        self.0.now()
    }
}

fn clock(at: &str) -> Arc<FakeClock> {
    Arc::new(FakeClock::new(DateTime::parse_from_rfc3339(at).unwrap()))
}

fn surface(
    house: &House,
    transport: Box<dyn Transport + Send + Sync>,
    clock: &Arc<FakeClock>,
) -> Arc<Surface> {
    std::fs::write(
        house.directory.path().join(fsonos_core::policy::FILE_NAME),
        POLICY,
    )
    .unwrap();
    let known = house.households.clone();
    Arc::new(
        Surface::new(
            transport,
            Box::new(move |_| Ok(known.clone())),
            Policy::from_toml(POLICY).unwrap(),
            Box::new(SharedClock(Arc::clone(clock))),
        )
        .with_policy_file(house.directory.path().to_path_buf())
        .with_sleep(Sleep::default())
        .with_action_log(Box::new(MemStore::default()), "faded-pause-policy"),
    )
}

fn playing(house: &House) {
    for zone in GROUPS {
        house.play(zone);
    }
    for player in house.sim.players() {
        soap::set_volume(&house.sim.lan(), player.ip, 40).unwrap();
    }
}

fn level(house: &House, room: &str, generation: u8) -> u8 {
    let player = house
        .sim
        .players()
        .iter()
        .find(|p| p.generation == generation && p.room == room)
        .unwrap();
    soap::get_volume(&house.sim.lan(), player.ip).unwrap()
}

#[test]
fn interactive_single_and_household_fades_apply_caller_room_and_quiet_caps() {
    for target in ["Member@S1", "Member@S2", "all"] {
        for quiet in [false, true] {
            for cli in [false, true] {
                let house = House::new();
                playing(&house);
                let now = clock(if quiet {
                    "2026-10-07T23:00:00-04:00"
                } else {
                    "2026-10-07T21:00:00-04:00"
                });
                let surface = surface(&house, Box::new(house.sim.lan()), &now);
                let client = if cli { Client::Cli } else { Client::McpStdio };
                let before = house.sim.soap_log().len();
                let result = surface
                    .fade_out(
                        &client,
                        &FadePauseRequest {
                            zone: target.into(),
                            fade_secs: 1,
                            expected_revision: None,
                        },
                    )
                    .unwrap();
                assert!(result.complete() && result.changed);
                assert_eq!(result.batch.is_some(), target == "all");
                let cap = |room: &str| {
                    if cli {
                        40
                    } else if quiet {
                        11
                    } else if room == "Member" {
                        17
                    } else {
                        23
                    }
                };
                for generation in [1, 2] {
                    if target == "all" || target.ends_with(&format!("S{generation}")) {
                        assert_eq!(level(&house, "Lead", generation), cap("Lead"));
                        assert_eq!(level(&house, "Member", generation), cap("Member"));
                    }
                }
                let writes = house.writes(before);
                assert!(writes.iter().any(|entry| entry.action == "SetVolume"));
                for entry in writes.iter().filter(|entry| entry.action == "SetVolume") {
                    let volume: u8 = entry
                        .args
                        .iter()
                        .find(|(name, _)| name == "DesiredVolume")
                        .unwrap()
                        .1
                        .parse()
                        .unwrap();
                    assert!(volume <= cap(&entry.room), "{entry:?}");
                }
            }
        }
    }
}

struct ChangeAfterPause {
    lan: SimLan,
    host: IpAddr,
    clock: Arc<FakeClock>,
    policy: Option<PathBuf>,
    changed: AtomicBool,
}

impl Transport for ChangeAfterPause {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let answer = self.lan.soap_post(host, path, action, body);
        if host == self.host
            && action.trim_matches('"').ends_with("#Pause")
            && !self.changed.swap(true, Ordering::SeqCst)
        {
            self.clock.advance(TimeDelta::seconds(3));
            if let Some(policy) = &self.policy {
                std::fs::write(policy, LOWER_POLICY).unwrap();
            }
        }
        answer
    }
}

fn change_after_pause(
    house: &House,
    generation: u8,
    clock: &Arc<FakeClock>,
    reload: bool,
) -> Box<dyn Transport + Send + Sync> {
    Box::new(ChangeAfterPause {
        lan: house.sim.lan(),
        host: house.target(&format!("Lead@S{generation}")).coordinator.ip,
        clock: Arc::clone(clock),
        policy: reload.then(|| house.directory.path().join(fsonos_core::policy::FILE_NAME)),
        changed: AtomicBool::new(false),
    })
}

#[test]
fn restoration_observes_new_quiet_hours_and_policy_even_when_pause_is_refused() {
    for generation in [1, 2] {
        for reload in [false, true] {
            for refuse in [false, true] {
                let house = House::new();
                playing(&house);
                let now = clock("2026-10-07T21:59:58-04:00");
                let transport = change_after_pause(&house, generation, &now, reload);
                let surface = surface(&house, transport, &now);
                let lead = format!("Lead@S{generation}");
                if refuse {
                    house
                        .sim
                        .upnp_fault(&house.target(&lead).coordinator.id.0, "Pause", 500)
                        .unwrap();
                }
                let result = surface.fade_out(
                    &Client::McpStdio,
                    &FadePauseRequest {
                        zone: format!("Member@S{generation}"),
                        fade_secs: 1,
                        expected_revision: None,
                    },
                );
                if refuse {
                    assert_eq!(result.unwrap_err().code, ErrorCode::OutcomeUncertain);
                    assert_eq!(
                        soap::get_transport_info(
                            &house.sim.lan(),
                            house.target(&lead).coordinator.ip
                        )
                        .unwrap()
                        .state,
                        TransportState::Playing
                    );
                } else {
                    assert!(result.unwrap().complete());
                }
                assert_eq!(
                    level(&house, "Lead", generation),
                    if reload { 7 } else { 11 }
                );
                assert_eq!(
                    level(&house, "Member", generation),
                    if reload { 5 } else { 11 }
                );
                let logged = actions(&surface);
                assert_eq!(logged.len(), 1);
                assert_eq!(barrier(&logged[0]).as_deref(), Some("fade-out"));
            }
        }
    }
}

#[test]
fn scheduled_fades_restore_under_the_creators_current_limits() {
    for generation in [1, 2] {
        let house = House::new();
        playing(&house);
        let now = clock("2026-10-07T21:59:58-04:00");
        let transport = change_after_pause(&house, generation, &now, true);
        let surface = surface(&house, transport, &now);
        surface
            .add_schedule(
                &Client::McpStdio,
                &ScheduleRequest {
                    when: "in 1s".into(),
                    action: "pause".into(),
                    zone: Some(format!("Member@S{generation}")),
                    fade_secs: Some(1),
                    ..ScheduleRequest::default()
                },
            )
            .unwrap();
        let scheduler = Scheduler::new(&surface);
        now.advance(TimeDelta::seconds(1));
        assert_eq!(scheduler.tick_at(now.now().to_utc(), &Utc).len(), 1);
        assert!(scheduler.wait(Duration::from_secs(10)));
        assert_eq!(level(&house, "Lead", generation), 7);
        assert_eq!(level(&house, "Member", generation), 5);
        let lead = format!("Lead@S{generation}");
        assert!(matches!(
            soap::get_transport_info(&house.sim.lan(), house.target(&lead).coordinator.ip)
                .unwrap()
                .state,
            TransportState::Paused | TransportState::Stopped
        ));
        assert!(scheduler.tick_at(now.now().to_utc(), &Utc).is_empty());
        let logged = actions(&surface);
        assert!(logged.iter().any(|entry| entry.action.client == "mcp-stdio"
            && barrier(entry).as_deref() == Some("fade-out")));
    }
}
