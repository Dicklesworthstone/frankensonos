//! Rehearse independent groups on one virtual clock. A projected pick in
//! one group becomes other groups' heard/queued evidence before their next
//! pick, exactly as independent live feeds share their queue intentions.

use super::{MAX_WORKS, Rehearsed, Span, UNKNOWN_MOVEMENT_SECS};
use crate::dj::{DjConfig, PickContext, PlayRecord, Rng, WorkPool, energy_target, pick_next};
use crate::steer::Steer;
use chrono::{DateTime, FixedOffset, TimeDelta, Timelike};

/// The immutable inputs of one group's preview. Input order breaks ties
/// between simultaneous picks; callers should use a stable physical-group order.
pub struct GroupRehearsal<'a, E> {
    pub context: PickContext<'a>,
    pub config: &'a DjConfig,
    pub steering: &'a dyn Fn(DateTime<FixedOffset>) -> Result<Option<Steer>, E>,
    pub seed: u64,
}

/// A group's proposed works and, when it could not finish, the interruption.
/// Retaining a prefix makes the shared virtual history visible to the caller.
pub struct RehearsedGroup<'p, E> {
    pub works: Vec<Rehearsed<'p>>,
    pub error: Option<E>,
    pub stopped_at: Option<DateTime<FixedOffset>>,
}

#[derive(Clone)]
struct ProjectedMovement {
    play: PlayRecord,
    ends_at: i64,
}

/// Plan independent groups together without changing their inputs or RNGs.
/// Each group's span is measured from the same start. A failed direction or
/// empty selection stops that group and retains its proposed prefix; the other
/// groups continue. Already projected whole works count toward their variety.
pub fn rehearse_groups<'p, E>(
    pool: &'p WorkPool,
    groups: &[GroupRehearsal<'_, E>],
    start: DateTime<FixedOffset>,
    span: Span,
) -> Vec<RehearsedGroup<'p, E>> {
    let (limit, end) = match span {
        Span::Works(n) => (n.min(MAX_WORKS), None),
        Span::Minutes(m) => (MAX_WORKS, Some(start + TimeDelta::minutes(i64::from(m)))),
    };
    let mut history: Vec<_> = groups.iter().map(|g| g.context.history.to_vec()).collect();
    let mut projected: Vec<Vec<ProjectedMovement>> = vec![Vec::new(); groups.len()];
    let mut rngs: Vec<_> = groups.iter().map(|g| Rng::new(g.seed)).collect();
    let mut sets: Vec<RehearsedGroup<'p, E>> = groups
        .iter()
        .map(|_| RehearsedGroup {
            works: Vec::new(),
            error: None,
            stopped_at: None,
        })
        .collect();
    let mut next: Vec<_> = groups
        .iter()
        .map(|_| (limit > 0 && end.is_none_or(|end| start < end)).then_some(start))
        .collect();
    while let Some((index, at)) = next
        .iter()
        .enumerate()
        .filter_map(|(index, at)| at.map(|at| (index, at)))
        .min_by_key(|&(index, at)| (at, index))
    {
        let group = &groups[index];
        let steer = match (group.steering)(at) {
            Ok(steer) => steer,
            Err(error) => {
                sets[index].error = Some(error);
                sets[index].stopped_at = Some(at);
                next[index] = None;
                continue;
            }
        };
        let mut elsewhere = group.context.elsewhere.to_vec();
        for (other, plays) in projected.iter().enumerate() {
            if other != index {
                elsewhere.extend(plays.iter().map(|movement| {
                    if movement.ends_at > at.timestamp() {
                        // Live feeds renew their current/queued intentions at
                        // every pick. A long work must not become the oldest
                        // rotation candidate while it is still playing.
                        PlayRecord::at(movement.play.source_uri.clone(), at.timestamp())
                    } else {
                        movement.play.clone()
                    }
                }));
            }
        }
        let step = PickContext {
            history: &history[index],
            elsewhere: &elsewhere,
            now: Some(at.timestamp()),
            local_hour: u8::try_from(at.hour()).ok(),
            steer: steer.as_ref(),
            ..group.context
        };
        let energy_target = energy_target(pool, &step);
        let mood = step
            .steer
            .filter(|s| s.constraints.is_active(step.now))
            .and_then(|s| s.mood.clone());
        let Some(planned) = pick_next(pool, &step, group.config, &mut rngs[index]) else {
            sets[index].stopped_at = Some(at);
            next[index] = None;
            continue;
        };
        let mut until = at;
        for movement in planned.movements {
            let play = PlayRecord::at(movement.track.source_uri.clone(), until.timestamp());
            history[index].push(play.clone());
            until += TimeDelta::seconds(i64::from(
                movement
                    .track
                    .duration_secs
                    .unwrap_or(UNKNOWN_MOVEMENT_SECS),
            ));
            projected[index].push(ProjectedMovement {
                play,
                ends_at: until.timestamp(),
            });
        }
        let set = &mut sets[index].works;
        set.push(Rehearsed {
            at,
            secs: u32::try_from((until - at).num_seconds()).unwrap_or(u32::MAX),
            mood,
            energy_target,
            planned,
        });
        next[index] = (set.len() < limit && end.is_none_or(|end| until < end)).then_some(until);
    }
    sets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rehearse::rehearse;
    use crate::test_shelf::{MIDNIGHT, shelf_items, works_of};
    use std::collections::HashSet;

    fn start() -> DateTime<FixedOffset> {
        DateTime::from_timestamp(MIDNIGHT, 0)
            .unwrap()
            .fixed_offset()
    }

    #[test]
    fn simultaneous_groups_share_virtual_picks_and_remain_deterministic() {
        let pool = works_of(&shelf_items(4));
        let config = DjConfig::default();
        let steering = |_| Ok::<_, String>(None);
        let inputs: Vec<_> = (0..3)
            .map(|_| GroupRehearsal {
                context: PickContext::default(),
                config: &config,
                steering: &steering,
                seed: 41,
            })
            .collect();
        let run = || rehearse_groups(&pool, &inputs, start(), Span::Works(6));
        let first = run();
        let second = run();
        let signatures = |groups: &[RehearsedGroup<'_, String>]| {
            groups
                .iter()
                .map(|group| {
                    assert!(group.error.is_none());
                    assert!(group.stopped_at.is_none());
                    assert_eq!(group.works.len(), 6);
                    group
                        .works
                        .iter()
                        .map(|work| (work.at, work.planned.work.work_key.clone()))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(signatures(&first), signatures(&second));
        let opening: HashSet<_> = first
            .iter()
            .map(|g| &g.works[0].planned.work.work_key)
            .collect();
        assert_eq!(
            opening.len(),
            3,
            "identical seeds must not choose the same opening across rooms"
        );
        let mut ordered: Vec<_> = first.iter().flat_map(|g| &g.works).collect();
        ordered.sort_by_key(|work| work.at);
        for (i, work) in ordered.iter().enumerate() {
            assert!(
                ordered[..i].iter().all(|earlier| {
                    earlier.planned.work.work_key != work.planned.work.work_key
                        || (work.at - earlier.at).num_seconds() >= config.work_cooldown_secs
                }),
                "a fresh large shelf keeps projected cross-room works out of cooldown"
            );
        }
    }

    #[test]
    fn one_group_matches_the_existing_planner_exactly() {
        let pool = works_of(&shelf_items(2));
        let config = DjConfig::default();
        let history = vec![PlayRecord::at(
            pool.works()[0].movements[0].track.source_uri.clone(),
            MIDNIGHT - 60,
        )];
        let context = PickContext {
            history: &history,
            ..PickContext::default()
        };
        let steering = |_| Ok::<_, String>(None);
        let grouped = rehearse_groups(
            &pool,
            &[GroupRehearsal {
                context,
                config: &config,
                steering: &steering,
                seed: 97,
            }],
            start(),
            Span::Works(12),
        );
        let single = rehearse(
            &pool,
            &context,
            &config,
            start(),
            Span::Works(12),
            &|_| None,
            &mut Rng::new(97),
        );
        assert_eq!(grouped[0].works, single);
        assert_eq!(
            history.len(),
            1,
            "hypothetical listening stays in the preview"
        );
    }

    #[test]
    fn a_still_playing_long_work_does_not_become_the_oldest_small_shelf_rotation() {
        use crate::library::Origin;
        use crate::steer::DjConstraints;
        use crate::test_shelf::item;
        let pool = works_of(&[
            item(
                "spotify:track:long".into(),
                "Long song".into(),
                "Long Artist",
                ("Long album".into(), "spotify:album:long".into()),
                600,
                Origin::SavedAlbum,
            ),
            item(
                "spotify:track:short".into(),
                "Short song".into(),
                "Short Artist",
                ("Short album".into(), "spotify:album:short".into()),
                60,
                Origin::SavedAlbum,
            ),
        ]);
        let config = DjConfig::default();
        let long = |_| {
            Ok::<_, String>(Some(Steer {
                mood: None,
                constraints: DjConstraints {
                    include_artists: vec!["Long Artist".into()],
                    strict: true,
                    ..Default::default()
                },
            }))
        };
        let open = |_| Ok::<_, String>(None);
        let groups = [
            GroupRehearsal {
                context: PickContext::default(),
                config: &config,
                steering: &long,
                seed: 1,
            },
            GroupRehearsal {
                context: PickContext::default(),
                config: &config,
                steering: &open,
                seed: 1,
            },
        ];
        let result = rehearse_groups(&pool, &groups, start(), Span::Works(5));
        assert_eq!(result[0].works[0].secs, 600);
        assert_eq!(result[1].works.len(), 5);
        assert!(
            result[1]
                .works
                .iter()
                .all(|work| work.planned.work.title == "Short song"),
            "the still-playing long work must remain a current intention, even when rotation is needed"
        );
    }

    #[test]
    fn a_later_direction_failure_retains_its_prefix_and_other_groups_continue() {
        let pool = works_of(&shelf_items(2));
        let config = DjConfig::default();
        let broken = |at| {
            if at == start() {
                Ok(None)
            } else {
                Err("future direction failed".to_string())
            }
        };
        let healthy = |_| Ok::<_, String>(None);
        let inputs = [
            GroupRehearsal {
                context: PickContext::default(),
                config: &config,
                steering: &broken,
                seed: 11,
            },
            GroupRehearsal {
                context: PickContext::default(),
                config: &config,
                steering: &healthy,
                seed: 11,
            },
        ];
        let result = rehearse_groups(&pool, &inputs, start(), Span::Works(4));
        assert_eq!(result[0].works.len(), 1);
        assert_eq!(result[0].error.as_deref(), Some("future direction failed"));
        assert!(result[0].stopped_at.unwrap() > start());
        assert_eq!(result[1].works.len(), 4);
        assert!(result[1].error.is_none());
        assert_ne!(
            result[0].works[0].planned.work.work_key,
            result[1].works[0].planned.work.work_key
        );
    }
}
