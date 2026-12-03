//! Bounded sleep workers with rollback only before entering core execution.

use super::{Ran, Scheduler, Sleep, delta};
use chrono::{DateTime, Utc};
use fsonos_core::sleep::{SleepOutcome, SleepRun};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

const MAX_FADES: usize = 8;
type Work = Box<dyn FnOnce() + Send>;

/// The closure owns both resources, including if spawning fails and drops it.
/// Dropping after core execution is harmless: that ticket cannot be released.
struct Pending {
    sleep: Arc<Sleep>,
    ticket: SleepRun,
}

impl Pending {
    fn reserve(sleep: &Arc<Sleep>, ticket: SleepRun) -> Option<Self> {
        if sleep
            .fades_in_flight
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_FADES).then_some(count + 1)
            })
            .is_err()
        {
            sleep.timers.release_run(&ticket);
            return None;
        }
        Some(Self {
            sleep: Arc::clone(sleep),
            ticket,
        })
    }

    fn expired(&self, now: DateTime<Utc>) -> bool {
        if !self.sleep.timers.expire_run(&self.ticket, now) {
            return false;
        }
        tracing::info!(
            "sleep timer in {} expired before its fade could start",
            self.ticket.timer().room
        );
        self.sleep.save();
        true
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.sleep.timers.release_run(&self.ticket);
        self.sleep.fades_in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn start(scheduler: &Scheduler, now: DateTime<Utc>) -> Vec<Ran> {
    start_with(scheduler, now, |work| scheduler.spawn("fsonos-sleep", work))
}

fn start_with(
    scheduler: &Scheduler,
    now: DateTime<Utc>,
    mut spawn: impl FnMut(Work) -> bool,
) -> Vec<Ran> {
    if scheduler.dispatch.stopped() {
        return Vec::new();
    }
    let Some(sleep) = &scheduler.surface.sleep else {
        return Vec::new();
    };
    let free = MAX_FADES.saturating_sub(sleep.fades_in_flight.load(Ordering::Acquire));
    let mut ran = Vec::new();
    for ticket in sleep.timers.due_runs(now, free) {
        let zone = ticket.timer().room.clone();
        let Some(pending) = Pending::reserve(sleep, ticket) else {
            continue;
        };
        let surface = Arc::clone(&scheduler.surface);
        let dispatch = Arc::clone(&scheduler.dispatch);
        let admitted = Instant::now();
        if spawn(Box::new(move || {
            // Keep this guard alive until the entire run, including restore,
            // settles. An unstarted closure releases its claim on every exit.
            let guard = pending;
            if dispatch.stopped() {
                return;
            }
            let admission_time = || {
                now.checked_add_signed(delta(admitted.elapsed()))
                    .unwrap_or(DateTime::<Utc>::MAX_UTC)
            };
            if guard.expired(admission_time()) {
                return;
            }
            let households = match surface.households() {
                Ok(households) => households,
                Err(error) => {
                    tracing::debug!("sleep fade awaits inventory: {}", error.detail);
                    return;
                }
            };
            if dispatch.stopped() || guard.expired(admission_time()) {
                return;
            }
            let timer = guard.ticket.timer();
            let client = super::client_of(timer.client.as_deref().unwrap_or("unknown"));
            let cap = |player: &fsonos_types::PlayerId, requested| {
                super::limit_fade_volume(&surface, &households, &client, player, requested)
            };
            if super::recovery::fades::blocks_dispatch(&guard.sleep, timer) {
                return;
            }
            if let Err(error) = fsonos_core::resolve_room(&households, &timer.coordinator.0) {
                tracing::debug!("sleep fade in {} awaits its room: {error}", timer.room);
                return;
            }
            let outcome = if guard.sleep.saved.is_some() {
                let checkpoint = super::recovery::fades::Checkpoint::new(&guard.sleep);
                guard.sleep.timers.run_due_with_checkpoint_capped(
                    &*surface.transport,
                    &households,
                    &guard.sleep.fader,
                    &guard.ticket,
                    &checkpoint,
                    &cap,
                )
            } else {
                guard.sleep.timers.run_due_capped(
                    &*surface.transport,
                    &households,
                    &guard.sleep.fader,
                    &guard.ticket,
                    &cap,
                )
            };
            let result = match &outcome {
                Ok(outcome) => {
                    let what = describe(*outcome);
                    tracing::info!("sleep timer in {}'s group: {what}", timer.room);
                    (*outcome != SleepOutcome::Gone).then(|| what.to_owned())
                }
                Err(error) => {
                    tracing::warn!("sleep timer in {}'s group: {error}", timer.room);
                    Some(format!("failed: {error}"))
                }
            };
            // A fade moved the speakers: the log says so, as the sleep
            // timer's own action (p7vq.16).
            if let Some(result) = result {
                surface.record_system(
                    "sleep",
                    format!("sleep: fade out {}'s group", timer.room),
                    result,
                );
            }
            guard.sleep.save();
        })) {
            ran.push(Ran::Fading { zone });
        }
    }
    ran
}

/// What a sleep timer's run did, in a few words.
fn describe(outcome: SleepOutcome) -> &'static str {
    match outcome {
        SleepOutcome::Paused => "faded out and paused",
        SleepOutcome::Cancelled => "cancelled during its fade",
        SleepOutcome::Interrupted => "ended by a volume change during its fade",
        SleepOutcome::Gone => "already cancelled or replaced",
    }
}

#[cfg(test)]
mod tests;
