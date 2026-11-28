//! `dj_rehearse` in the DJ: the set it would play in a group, planned with
//! fsonos-spotify's rehearsal from what a top-up there reads (the group's
//! history, the works its feed has queued ahead, the house's plays and
//! queues), with the steering in effect at each pick's time: the group's
//! session while it lasts, then the time-of-day program, or the mood and
//! constraints the rehearsal names instead.

use chrono::{DateTime, Datelike, FixedOffset, Timelike};
use fsonos_api::Failure;
use fsonos_api::dj::{DjSpeakers, DjSteer};
use fsonos_api::surface::dj_rehearse::{
    DjRehearsal, DjRehearsalDto, DjRehearsalHourDto, DjRehearsalSummaryDto, DjRehearsedWorkDto,
    RehearsalLength, RehearsalSteering,
};
use fsonos_api::surface::dj_rehearse_set::DjRehearsalResult;
use fsonos_core::clock::Clock;
use fsonos_core::store::Store;
use fsonos_spotify::dj::DjConfig;
use fsonos_spotify::feed::{Planning, QueueFeed};
use fsonos_spotify::rehearse::{Rehearsed, Span, summarize};
use fsonos_spotify::steer::{DjSession, Steer};
use std::cell::RefCell;

use super::{State, failure, queued_elsewhere, room};
use crate::dj_view::{self, steer_failure};

mod groups;
pub(super) use groups::rehearse_set;

type CheckedSteering<'a> =
    Box<dyn Fn(DateTime<FixedOffset>) -> Result<Option<Steer>, Failure> + 'a>;

fn steering_snapshot<'a>(
    state: &'a State,
    store: &dyn Store,
    coordinator: &str,
    rehearsal: &DjRehearsal,
) -> Result<CheckedSteering<'a>, Failure> {
    match &rehearsal.steer {
        RehearsalSteering::Fixed(mood, constraints) => {
            let session = super::directed_session(
                coordinator,
                mood,
                constraints,
                None,
                rehearsal.start.timestamp(),
            )?;
            let steer = session.steer(&state.moods, None).map_err(|error| {
                steer_failure(
                    error,
                    "Change the conflicting constraints or choose another mood.",
                )
            })?;
            return Ok(Box::new(move |_| Ok(steer.clone())));
        }
        RehearsalSteering::Session(direction) => {
            let automatic = DjSession::open(coordinator);
            let proposed = match direction {
                DjSteer::Clear => None,
                DjSteer::Set {
                    mood,
                    constraints,
                    for_secs,
                } => Some(super::directed_session(
                    coordinator,
                    mood,
                    constraints,
                    *for_secs,
                    rehearsal.start.timestamp(),
                )?),
            };
            return Ok(Box::new(move |at| {
                let session = proposed
                    .as_ref()
                    .filter(|s| !s.expired(at.timestamp()))
                    .unwrap_or(&automatic);
                session
                    .steer_at(
                        &state.moods,
                        Some(at.timestamp()),
                        Some((at.weekday(), at.time())),
                    )
                    .map_err(|error| {
                        steer_failure(
                            error,
                            "Check the proposed direction and the automatic mood at this time.",
                        )
                    })
            }));
        }
        RehearsalSteering::Saved => {}
    }
    let row = store
        .dj_session(coordinator)
        .map_err(crate::dj_view::store_failure)?;
    let coordinator = coordinator.to_string();
    Ok(Box::new(move |at| {
        // Preserve the existing expired-row behavior: an obsolete payload
        // need not decode after its deadline, and programs take over then.
        let session = row
            .as_ref()
            .filter(|row| row.expires == i64::MAX || at.timestamp() < row.expires)
            .map(DjSession::from_store)
            .transpose()
            .map_err(|error| steer_failure(error, "Repair this group's stored DJ direction."))?
            .unwrap_or_else(|| DjSession::open(&coordinator));
        session
            .steer_at(
                &state.moods,
                Some(at.timestamp()),
                Some((at.weekday(), at.time())),
            )
            .map_err(|error| {
                steer_failure(
                    error,
                    "Fix this group's constraints or automatic mood during the preview.",
                )
            })
    }))
}

/// The set `state`'s DJ would play in the group `at` names (see the module
/// docs).
pub(super) fn rehearse(
    state: &State,
    at: DjSpeakers<'_>,
    store: &dyn Store,
    rehearsal: &DjRehearsal,
    clock: &dyn Clock,
) -> Result<DjRehearsalDto, Failure> {
    let now = clock.now();
    let steering = steering_snapshot(state, store, &at.coordinator.0, rehearsal)?;
    if matches!(rehearsal.steer, RehearsalSteering::Saved) {
        steering(now)?;
    }
    // The single-group feed takes an infallible callback. Report a failed
    // lookup before returning any picks made without the requested direction.
    let steering_error = RefCell::new(None);
    let steering_at = |time| {
        if steering_error.borrow().is_some() {
            return None;
        }
        match steering(time) {
            Ok(steer) => steer,
            Err(error) => {
                *steering_error.borrow_mut() = Some(error);
                None
            }
        }
    };
    let elsewhere = queued_elsewhere(&state.feeds, at.coordinator, now.timestamp());
    let plan = Planning {
        pool: &state.pool,
        catalog: state.catalog.as_ref().map(super::catalog::Receipt::catalog),
        steer: None,
        feedback: state.feedback.as_ref(),
        now: now.timestamp(),
        local_hour: u8::try_from(now.hour()).ok(),
        queued_elsewhere: &elsewhere,
    };
    let fresh;
    let feed = if let Some(feed) = state.feeds.get(at.coordinator) {
        feed
    } else {
        fresh = QueueFeed::new(at.coordinator, DjConfig::default(), rehearsal.seed);
        &fresh
    };
    let span = match rehearsal.length {
        RehearsalLength::Works(n) => Span::Works(usize::try_from(n).unwrap_or(usize::MAX)),
        RehearsalLength::Hours(h) => Span::Minutes(h.saturating_mul(60)),
    };
    let set = feed.rehearse(
        store,
        plan,
        rehearsal.start,
        span,
        &steering_at,
        rehearsal.seed,
    );
    if let Some(error) = steering_error.borrow_mut().take() {
        return Err(error);
    }
    let set = set.map_err(failure)?;
    Ok(dto(room(at), rehearsal, &set))
}

fn dto(zone: String, rehearsal: &DjRehearsal, set: &[Rehearsed<'_>]) -> DjRehearsalDto {
    let summary = summarize(set);
    DjRehearsalDto {
        zone,
        from: rehearsal.start.to_rfc3339(),
        seed: rehearsal.seed,
        works: set
            .iter()
            .map(|r| DjRehearsedWorkDto {
                at: r.at.to_rfc3339(),
                work: dj_view::planned(&r.planned),
                genre: r.planned.work.genre().map(str::to_owned),
                energy: r.planned.work.energy(),
                energy_target: r.energy_target,
                mood: r.mood.clone(),
                explicit: r.planned.movements.iter().any(|m| m.explicit),
            })
            .collect(),
        summary: DjRehearsalSummaryDto {
            works: count(summary.works),
            minutes: summary.minutes,
            distinct_artists: count(summary.distinct_artists),
            explicit: count(summary.explicit),
            hours: summary
                .hours
                .iter()
                .map(|h| DjRehearsalHourDto {
                    from: h.from.to_rfc3339(),
                    works: count(h.works),
                    artist_entropy: hundredths(h.artist_entropy),
                    genre_entropy: hundredths(h.genre_entropy),
                    energy: h.energy,
                    energy_target: h.energy_target,
                })
                .collect(),
        },
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Bits to two decimals: more says nothing about a set's variety.
fn hundredths(bits: f64) -> f64 {
    (bits * 100.0).round() / 100.0
}
