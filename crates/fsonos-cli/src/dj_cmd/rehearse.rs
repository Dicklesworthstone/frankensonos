//! `fsonos dj rehearse`: the set the DJ would play (`dj_rehearse`).

use fsonos_api::surface::dj_rehearse::DjRehearseRequest;

use super::ConstraintArgs;

/// `fsonos dj rehearse`: the fields of `dj_rehearse`.
#[derive(clap::Args)]
pub struct RehearseArgs {
    /// The room; with --across-rooms, also accepts a room set or all.
    zone: String,
    /// Rehearse every independent group of a room, alias or all together,
    /// sharing hypothetical repeat avoidance. Retains per-group failures.
    #[arg(long)]
    pub across_rooms: bool,
    /// How many works, 1 to 500 [default: 12].
    #[arg(long, conflicts_with = "hours")]
    works: Option<u32>,
    /// Instead, the works that start within this many hours, 1 to 48.
    #[arg(long)]
    hours: Option<u32>,
    /// When the set starts: HH:MM (its next time) or an RFC 3339 time
    /// [default: now].
    #[arg(long)]
    at: Option<String>,
    /// Rehearse as if the group were steered by this mood (fsonos dj moods
    /// lists them), with any constraints below laid over it, in place of
    /// its steering and the time-of-day program.
    #[arg(long)]
    mood: Option<String>,
    #[command(flatten)]
    constraints: ConstraintArgs,
    /// Model a new session from the rehearsal start. Filters without a mood
    /// follow the automatic program. With neither, preview clearing steering.
    #[arg(long)]
    as_session: bool,
    /// Apply the proposed mood or filters for this long, e.g. 90m, then
    /// return to the house program. Implies --as-session.
    #[arg(long = "for", value_name = "SPAN", value_parser = super::parse_span)]
    for_secs: Option<u64>,
    /// The same number rehearses the same set [default: 1]. (`--seed` names
    /// a player address for discovery.)
    #[arg(long = "pick-seed", value_name = "N")]
    pick_seed: Option<u64>,
}

impl RehearseArgs {
    #[must_use]
    pub fn request(&self) -> DjRehearseRequest {
        DjRehearseRequest {
            zone: self.zone.clone(),
            works: self.works,
            hours: self.hours,
            at: self.at.clone(),
            mood: self.mood.clone(),
            constraints: self.constraints.constraints(),
            as_session: self.as_session,
            for_secs: self.for_secs,
            seed: self.pick_seed,
        }
    }
}
