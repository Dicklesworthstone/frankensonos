use super::*;
use std::cell::Cell;

#[test]
fn timer_callers_survive_storage_moves_and_announcement_resumption() {
    let h = House::new();
    let fader = Fader::default();
    let timers = SleepTimers::with_fade(Duration::ZERO);
    let original = timers
        .start_as(
            &h.lan,
            &h.households,
            &fader,
            &h.coordinator,
            Duration::from_secs(1),
            now(),
            Some("sleep-client"),
        )
        .unwrap();
    let encoded = serde_json::to_vec(&original).unwrap();
    assert_eq!(
        serde_json::from_slice::<fsonos_core::sleep::SleepTimer>(&encoded).unwrap(),
        original
    );
    let mut legacy = serde_json::to_value(&original).unwrap();
    legacy.as_object_mut().unwrap().remove("client");
    assert!(
        serde_json::from_value::<fsonos_core::sleep::SleepTimer>(legacy)
            .unwrap()
            .client
            .is_none()
    );
    assert_eq!(timers.due_runs(original.ends, 1).len(), 1);
    let resume = timers
        .interrupt_for_announcement(&fader, &h.coordinator)
        .unwrap();
    let resumed = timers
        .resume_after_announcement(&h.lan, &h.households, &fader, &resume, now())
        .unwrap()
        .unwrap();
    assert_eq!(resumed.client, original.client);
    let extended = timers
        .extend(
            &h.lan,
            &h.households,
            &fader,
            &h.coordinator,
            Duration::from_secs(1),
            now(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(extended.client, original.client);
    let extended = timers
        .extend_as(
            &h.lan,
            &h.households,
            &fader,
            &h.coordinator,
            Duration::from_secs(1),
            now(),
            Some("extending-client"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(extended.client.as_deref(), Some("extending-client"));
    let new = PlayerId(h.sim.player("Foreign").unwrap().uuid.clone());
    assert!(
        timers
            .rekey(&h.lan, &h.households, &fader, &h.coordinator, &new, now())
            .unwrap()
    );
    assert_eq!(timers.get(&new).unwrap().client, extended.client);
}

struct LimitsAfterPause<'a> {
    lan: &'a SimLan,
    limit: &'a Cell<u8>,
}

impl Transport for LimitsAfterPause<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let result = self.lan.soap_post(host, path, action, body)?;
        if action.ends_with("#Pause\"") {
            self.limit.set(9);
        }
        Ok(result)
    }
}

#[test]
fn live_sleep_cleanup_uses_the_limits_current_after_pause() {
    for generation in [1, 2] {
        for durable in [false, true] {
            let h = House::with_generation(generation);
            let fader = Fader::default();
            let timers = SleepTimers::with_fade(Duration::ZERO);
            timers
                .start_as(
                    &h.lan,
                    &h.households,
                    &fader,
                    &h.coordinator,
                    Duration::from_secs(1),
                    now(),
                    Some("sleep-client"),
                )
                .unwrap();
            let ticket = timers
                .due_runs(now() + chrono::TimeDelta::seconds(1), 1)
                .remove(0);
            assert_eq!(ticket.timer().client.as_deref(), Some("sleep-client"));
            let limit = Cell::new(100);
            let transport = LimitsAfterPause {
                lan: &h.lan,
                limit: &limit,
            };
            let cap = |player: &PlayerId, requested: u8| {
                let room_limit = if player == &h.coordinator {
                    limit.get()
                } else {
                    limit.get().saturating_sub(2)
                };
                Ok(requested.min(room_limit))
            };
            let journal = Journal::default();
            let outcome = if durable {
                timers.run_due_with_checkpoint_capped(
                    &transport,
                    &h.households,
                    &fader,
                    &ticket,
                    &journal,
                    &cap,
                )
            } else {
                timers.run_due_capped(&transport, &h.households, &fader, &ticket, &cap)
            };
            assert_eq!(outcome.unwrap(), SleepOutcome::Paused);
            assert_eq!(h.levels(), (9, 7));
            assert_eq!(h.state(), TransportState::Paused);
            assert!(journal.saved.lock().unwrap().is_none());
        }
    }
}

#[test]
fn restart_cleanup_caps_only_owned_levels_and_never_exceeds_the_original() {
    for generation in [1, 2] {
        for cap in [7, 100, u8::MAX] {
            let h = House::with_generation(generation);
            let journal = Journal::default();
            let mut fade = h.crash(&journal, "#Pause", 1, true);
            fade.restore_capped(
                &h.lan,
                &h.households,
                &Fader::default(),
                &journal,
                &|_, _| Ok(cap),
            )
            .unwrap();
            assert_eq!(h.levels(), (cap.min(30), cap.min(20)));

            let journal = Journal::default();
            let mut fade = h.crash(&journal, "#SetVolume", 2, true);
            soap::set_volume(&h.lan, h.ip("SleepB"), 44).unwrap();
            fade.restore_capped(
                &h.lan,
                &h.households,
                &Fader::default(),
                &journal,
                &|_, requested| Ok(requested.min(5)),
            )
            .unwrap();
            assert_eq!(
                h.levels(),
                (5, 44),
                "the listener's newer level stays intact"
            );
        }
    }
}

#[test]
fn capped_pending_levels_survive_a_crash_before_their_acknowledgement() {
    for generation in [1, 2] {
        let h = House::with_generation(generation);
        let journal = Journal::default();
        let mut fade = h.crash(&journal, "#Pause", 1, true);
        let crashing = Crash {
            lan: &h.lan,
            action: "#SetVolume",
            remaining: AtomicUsize::new(1),
            after: true,
        };
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                fade.restore_capped(
                    &crashing,
                    &h.households,
                    &Fader::default(),
                    &journal,
                    &|_, requested| Ok(requested.min(10)),
                )
                .unwrap();
            }))
            .is_err()
        );
        assert_eq!(h.levels(), (10, 0));
        let encoded = serde_json::to_vec(&journal.saved.lock().unwrap().clone().unwrap()).unwrap();
        let mut restored: SleepFade = serde_json::from_slice(&encoded).unwrap();
        assert!(restored.valid());
        restored
            .restore_capped(
                &h.lan,
                &h.households,
                &Fader::default(),
                &journal,
                &|_, requested| Ok(requested.min(5)),
            )
            .unwrap();
        assert_eq!(
            h.levels(),
            (5, 5),
            "the capped accepted write remains owned"
        );
        assert!(journal.saved.lock().unwrap().is_none());
    }
}

struct LimitsDuringCheckpoint<'a> {
    journal: &'a Journal,
    limit: &'a Cell<u8>,
    saves: Cell<usize>,
}

impl SleepCheckpoint for LimitsDuringCheckpoint<'_> {
    fn save(&self, fade: &SleepFade) -> Result<(), CoreError> {
        self.journal.save(fade)?;
        self.saves.set(self.saves.get() + 1);
        if self.saves.get() == 2 {
            self.limit.set(6);
        }
        Ok(())
    }

    fn complete(&self, fade: &SleepFade) -> Result<(), CoreError> {
        self.journal.complete(fade)
    }

    fn current(&self, fade: &SleepFade) -> bool {
        self.journal.current(fade)
    }
}

#[test]
fn policy_changes_during_a_durable_restore_are_read_again_before_writing() {
    for generation in [1, 2] {
        let h = House::with_generation(generation);
        let journal = Journal::default();
        let mut fade = h.crash(&journal, "#Pause", 1, true);
        let limit = Cell::new(20);
        let checkpoint = LimitsDuringCheckpoint {
            journal: &journal,
            limit: &limit,
            saves: Cell::new(0),
        };
        fade.restore_capped(
            &h.lan,
            &h.households,
            &Fader::default(),
            &checkpoint,
            &|_, requested| Ok(requested.min(limit.get())),
        )
        .unwrap();
        assert_eq!(h.levels(), (6, 6));
        assert!(
            checkpoint.saves.get() >= 4,
            "lower pending target was journaled"
        );
    }
}

#[test]
fn unavailable_policy_leaves_restoration_pending_without_uncapped_writes() {
    for generation in [1, 2] {
        let h = House::with_generation(generation);
        let journal = Journal::default();
        let mut fade = h.crash(&journal, "#Pause", 1, true);
        let result = fade.restore_capped(
            &h.lan,
            &h.households,
            &Fader::default(),
            &journal,
            &|_, _| Err(CoreError::Store("policy unavailable".into())),
        );
        assert!(matches!(result, Err(CoreError::Store(_))));
        assert_eq!(h.levels(), (0, 0));
        assert!(journal.saved.lock().unwrap().is_some());
        fade.restore_capped(
            &h.lan,
            &h.households,
            &Fader::default(),
            &journal,
            &|_, requested| Ok(requested.min(8)),
        )
        .unwrap();
        assert_eq!(h.levels(), (8, 8));
    }
}
