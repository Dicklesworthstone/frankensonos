//! Independent-group previews share projected listening without touching the
//! running feeds. Session rows, moods, feedback and library are read once.

use super::*;
use fsonos_api::ErrorCode;
use fsonos_spotify::dj::PickContext;
use fsonos_spotify::feed::RehearsalInput;
use fsonos_spotify::rehearse::{GroupRehearsal, rehearse_groups};

type CheckedSteering<'a> =
    Box<dyn Fn(DateTime<FixedOffset>) -> Result<Option<Steer>, Failure> + 'a>;

struct Prepared<'a> {
    input: RehearsalInput,
    steering: CheckedSteering<'a>,
}

fn steering_snapshot<'a>(
    state: &'a State,
    store: &dyn Store,
    coordinator: &str,
    rehearsal: &DjRehearsal,
) -> Result<CheckedSteering<'a>, Failure> {
    if let Some((mood, constraints)) = &rehearsal.steer {
        let session = DjSession {
            zone: coordinator.into(),
            mood: mood.clone(),
            constraints: dj_view::to_dj(constraints)?,
            expires_at: None,
        };
        let steer = session.steer(&state.moods, None).map_err(|error| {
            steer_failure(
                error,
                "Change the conflicting constraints or choose another mood.",
            )
        })?;
        return Ok(Box::new(move |_| Ok(steer.clone())));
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

pub(crate) fn rehearse_set(
    state: &State,
    retained: &State,
    groups: &[DjSpeakers<'_>],
    store: &dyn Store,
    rehearsal: &DjRehearsal,
    clock: &dyn Clock,
) -> Vec<DjRehearsalResult> {
    if state.pool.is_empty() {
        return groups
            .iter()
            .map(|_| DjRehearsalResult::failed(failure(fsonos_spotify::feed::FeedError::EmptyPool)))
            .collect();
    }
    let now = clock.now();
    let prepared: Vec<Result<Prepared<'_>, Failure>> = groups
        .iter()
        .map(|at| {
            let steering = steering_snapshot(state, store, &at.coordinator.0, rehearsal)?;
            let elsewhere = queued_elsewhere(&retained.feeds, at.coordinator, now.timestamp());
            let planning = Planning {
                pool: &state.pool,
                catalog: state
                    .catalog
                    .as_ref()
                    .map(super::super::catalog::Receipt::catalog),
                steer: None,
                feedback: state.feedback.as_ref(),
                now: now.timestamp(),
                local_hour: u8::try_from(now.hour()).ok(),
                queued_elsewhere: &elsewhere,
            };
            let fresh;
            let feed = match retained.feeds.get(at.coordinator) {
                Some(feed) => feed,
                None => {
                    fresh = QueueFeed::new(at.coordinator, DjConfig::default(), rehearsal.seed);
                    &fresh
                }
            };
            Ok(Prepared {
                input: feed.rehearsal_input(store, &planning).map_err(failure)?,
                steering,
            })
        })
        .collect();
    let inputs: Vec<_> = prepared
        .iter()
        .filter_map(|item| item.as_ref().ok())
        .map(|item| GroupRehearsal {
            context: PickContext {
                history: &item.input.history,
                elsewhere: &item.input.elsewhere,
                unavailable: &item.input.unavailable,
                feedback: state.feedback.as_ref(),
                ..PickContext::default()
            },
            config: &item.input.config,
            steering: &*item.steering,
            seed: rehearsal.seed,
        })
        .collect();
    let span = match rehearsal.length {
        RehearsalLength::Works(works) => Span::Works(usize::try_from(works).unwrap_or(usize::MAX)),
        RehearsalLength::Hours(hours) => Span::Minutes(hours.saturating_mul(60)),
    };
    let mut results = rehearse_groups(&state.pool, &inputs, rehearsal.start, span).into_iter();
    groups
        .iter()
        .zip(&prepared)
        .map(|(at, prepared)| {
            let item = match prepared {
                Ok(item) => item,
                Err(error) => return DjRehearsalResult::failed(error.clone()),
            };
            let result = results.next().expect("one preview per prepared group");
            let error = result.error.or_else(|| {
                result.stopped_at.map(|at| {
                    let steer = (item.steering)(at).ok().flatten();
                    if let Some(reason) = state
                        .pool
                        .why_nothing_plays(steer.as_ref(), Some(at.timestamp()))
                    {
                        Failure::new(ErrorCode::DjPoolEmpty, reason)
                    } else {
                        let retry = item
                            .input
                            .unavailable
                            .iter()
                            .map(|track| track.retry_at)
                            .filter(|retry_at| *retry_at > at.timestamp())
                            .min();
                        failure(retry.map_or(
                            fsonos_spotify::feed::FeedError::EmptyPool,
                            |retry_at| {
                                fsonos_spotify::feed::FeedError::TemporarilyUnavailable {
                                    retry_after_secs: u64::try_from(
                                        retry_at.saturating_sub(at.timestamp()),
                                    )
                                    .unwrap_or(u64::MAX),
                                }
                            },
                        ))
                    }
                })
            });
            DjRehearsalResult {
                rehearsal: (!result.works.is_empty())
                    .then(|| dto(room(*at), rehearsal, &result.works)),
                error,
            }
        })
        .collect()
}
