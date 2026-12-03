//! Exercise policy changes through the daemon worker, after its accepted Pause.

use super::*;
use crate::surface::schedules::{SLEEP_FILE, SleepRequest};
use chrono::{FixedOffset, TimeDelta};
use fsonos_core::clock::{Clock, FakeClock};
use fsonos_core::control;
use std::sync::mpsc;

struct SharedClock(Arc<FakeClock>);

impl Clock for SharedClock {
    fn now(&self) -> DateTime<FixedOffset> {
        self.0.now()
    }
}

struct AfterPause {
    lan: SimLan,
    hold: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
}

impl Transport for AfterPause {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let reply = self.lan.soap_post(host, path, action, body)?;
        if action.trim_matches('"').ends_with("#Pause")
            && let Some((arrived, resume)) = self.hold.lock().unwrap().take()
        {
            arrived.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        Ok(reply)
    }
}

struct PolicyHouse {
    sim: SimHandle,
    surface: Arc<Surface>,
    houses: Vec<HouseholdState>,
    clock: Arc<FakeClock>,
    scratch: tempfile::TempDir,
    paused: mpsc::Receiver<()>,
    resume: mpsc::Sender<()>,
}

impl PolicyHouse {
    fn new(s2: bool, durable: bool, policy: &str) -> Self {
        let model = if s2 {
            SimModel::One
        } else {
            SimModel::Play5Gen1
        };
        let specs = [
            SimPlayerSpec::new("Room0", model),
            SimPlayerSpec::new("Room1", model),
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
        let host = sim.player("Room0").unwrap().ip;
        let coordinator = PlayerId(sim.player("Room0").unwrap().uuid.clone());
        let follower = PlayerId(sim.player("Room1").unwrap().uuid.clone());
        let mut household = HouseholdState::default();
        household.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        control::play_uri(
            &lan,
            std::slice::from_ref(&household),
            &coordinator,
            "x-rincon-mp3radio://stream.example.invalid/sleep-policy.mp3",
            "",
        )
        .unwrap();
        control::join(
            &lan,
            std::slice::from_ref(&household),
            &follower,
            &coordinator,
        )
        .unwrap();
        household.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        soap::set_volume(&lan, host, 30).unwrap();
        soap::set_volume(&lan, sim.player("Room1").unwrap().ip, 20).unwrap();
        let houses = vec![household];
        let known = houses.clone();
        let survey: Survey = Box::new(move |_| Ok(known.clone()));
        let scratch = tempfile::tempdir().unwrap();
        std::fs::write(scratch.path().join(fsonos_core::policy::FILE_NAME), policy).unwrap();
        let clock = Arc::new(FakeClock::new(
            DateTime::parse_from_rfc3339("2026-10-07T21:59:58-04:00").unwrap(),
        ));
        let (arrived, paused) = mpsc::sync_channel(1);
        let (resume, waiting) = mpsc::channel();
        let sleep = if durable {
            Sleep::default().saved_in(scratch.path().join(SLEEP_FILE))
        } else {
            Sleep::default()
        };
        let surface = Arc::new(
            Surface::new(
                Box::new(AfterPause {
                    lan,
                    hold: Mutex::new(Some((arrived, waiting))),
                }),
                survey,
                Policy::load(scratch.path()).unwrap(),
                Box::new(SharedClock(Arc::clone(&clock))),
            )
            .with_policy_file(scratch.path().to_path_buf())
            .with_sleep(sleep),
        );
        Self {
            sim,
            surface,
            houses,
            clock,
            scratch,
            paused,
            resume,
        }
    }

    fn sleep(&self) -> &Arc<Sleep> {
        self.surface.sleep.as_ref().unwrap()
    }

    fn start(&self, client: Option<&Client>) -> Scheduler {
        let id = PlayerId(self.sim.player("Room0").unwrap().uuid.clone());
        if let Some(client) = client {
            self.surface
                .set_sleep_timer(
                    client,
                    &SleepRequest {
                        zone: "Room0".into(),
                        duration: Some("1s".into()),
                        ..SleepRequest::default()
                    },
                )
                .unwrap();
        } else {
            // Old files and callers predate initiating-client provenance.
            self.sleep()
                .timers
                .start(
                    &self.sim.lan(),
                    &self.houses,
                    &self.sleep().fader,
                    &id,
                    Duration::from_secs(1),
                    self.clock.now().to_utc(),
                )
                .unwrap();
            self.sleep().save();
        }
        let timer = self.sleep().timers.get(&id).unwrap();
        assert_eq!(timer.client.as_deref(), client.map(Client::key));
        let scheduler = Scheduler::new(&self.surface);
        assert_eq!(start(&scheduler, timer.ends).len(), 1);
        self.paused.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(self.levels(), (0, 0));
        scheduler
    }

    fn policy(&self, policy: &str) {
        std::fs::write(
            self.scratch.path().join(fsonos_core::policy::FILE_NAME),
            policy,
        )
        .unwrap();
    }

    fn levels(&self) -> (u8, u8) {
        let read =
            |room| soap::get_volume(&self.sim.lan(), self.sim.player(room).unwrap().ip).unwrap();
        (read("Room0"), read("Room1"))
    }

    fn finish(&self, scheduler: &Scheduler, expected: (u8, u8)) {
        self.resume.send(()).unwrap();
        assert!(scheduler.wait(Duration::from_secs(10)));
        assert_eq!(self.levels(), expected);
        assert!(self.sleep().timers.all().is_empty());
        let log = self.sim.soap_log();
        assert_eq!(
            log.iter().filter(|entry| entry.action == "Pause").count(),
            1
        );
        let paused = log
            .iter()
            .position(|entry| entry.action == "Pause")
            .unwrap();
        for entry in log[paused + 1..]
            .iter()
            .filter(|entry| entry.action == "SetVolume")
        {
            let level: u8 = entry
                .args
                .iter()
                .find(|(name, _)| name == "DesiredVolume")
                .unwrap()
                .1
                .parse()
                .unwrap();
            let ceiling = if entry.room == "Room0" {
                expected.0
            } else {
                expected.1
            };
            assert!(
                level <= ceiling,
                "restoration exceeded the current ceiling: {entry:?}"
            );
        }
        if self.sleep().saved.is_some() {
            let saved: serde_json::Value = serde_json::from_slice(
                &std::fs::read(self.scratch.path().join(SLEEP_FILE)).unwrap(),
            )
            .unwrap();
            assert_eq!(saved["timers"], serde_json::json!([]));
            assert!(
                saved
                    .get("fades")
                    .is_none_or(|fades| fades == &serde_json::json!([]))
            );
        }
    }
}

#[test]
fn worker_restoration_reloads_each_rooms_and_initiating_clients_limits() {
    for s2 in [false, true] {
        for durable in [false, true] {
            let h = PolicyHouse::new(s2, durable, "[defaults]\nmax_volume = 70\n");
            let scheduler = h.start(Some(&Client::McpStdio));
            h.policy("[defaults]\nmax_volume = 18\n[rooms.Room0]\nmax_volume = 16\n[rooms.Room1]\nmax_volume = 12\n[clients.\"mcp-stdio\"]\nmax_volume = 14\n");
            h.finish(&scheduler, (14, 12));
        }
    }
}

#[test]
fn worker_restoration_observes_quiet_hours_that_begin_after_pause() {
    for s2 in [false, true] {
        for durable in [false, true] {
            let h = PolicyHouse::new(
                s2,
                durable,
                "[quiet_hours]\nstart = \"22:00\"\nend = \"07:00\"\nmax_volume = 9\n",
            );
            let scheduler = h.start(Some(&Client::LoopbackHttp));
            h.clock.advance(TimeDelta::seconds(3));
            h.finish(&scheduler, (9, 9));
        }
    }
}

#[test]
fn legacy_workers_are_capped_and_an_explicitly_uncapped_cli_stays_uncapped() {
    for s2 in [false, true] {
        for durable in [false, true] {
            for cli in [false, true] {
                let h = PolicyHouse::new(s2, durable, "[defaults]\nmax_volume = 70\n");
                let scheduler = h.start(cli.then_some(&Client::Cli));
                h.policy("[defaults]\nmax_volume = 11\n[clients.cli]\ncapped = false\n");
                h.finish(&scheduler, if cli { (30, 20) } else { (11, 11) });
            }
        }
    }
}

#[test]
fn durable_worker_does_not_clamp_a_listeners_newer_level_during_cleanup() {
    for s2 in [false, true] {
        let h = PolicyHouse::new(s2, true, "[defaults]\nmax_volume = 70\n");
        let scheduler = h.start(Some(&Client::McpStdio));
        h.policy("[defaults]\nmax_volume = 11\n");
        // An external controller does not share the daemon's intent counters.
        soap::set_volume(&h.sim.lan(), h.sim.player("Room0").unwrap().ip, 47).unwrap();
        h.finish(&scheduler, (47, 11));
    }
}
