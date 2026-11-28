//! The DJ as the surfaces see it. A [`DjEngine`] runs it on the speakers
//! (the daemon's, over fsonos-spotify's queue feed; installed with
//! [`crate::Surface::with_dj`]), and [`crate::surface::follow`] feeds it each
//! coordinator's playback from the live model, which is what keeps a DJ queue
//! topped up. Without the live model a start queues the first works and
//! plays them, and nothing tops the queue up.
//!
//! Steering is one stored session per group coordinator: a mood and
//! constraints, with an optional end. A steer replaces it and a clear deletes
//! it (the DJ then follows the time-of-day programs in `moods.toml`). It
//! applies from the DJ's next pick, whether or not the DJ is running. The
//! daemon never parses language: agents turn the owner's words into a mood
//! and [`SteerConstraints`].

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::HouseholdState;
use fsonos_core::clock::Clock;
use fsonos_core::playback::PlayerPlayback;
use fsonos_core::policy::Client;
use fsonos_core::store::{LoggedAction, Store};
use fsonos_proto::Transport;
use fsonos_types::PlayerId;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

use crate::execute::OutcomeDto;
use crate::failure::{ErrorCode, Failure};
use crate::plan::DjAction;
use crate::surface::dj_config::{DjConfigDto, DjConfigureRequest, DjConfiguredDto};
use crate::surface::dj_feedback::{DjFeedback, DjFeedbackDto};
use crate::surface::dj_prefs::{PrefChange, PreferencesDto, PreferredDto};
use crate::surface::dj_rehearse::{DjRehearsal, DjRehearsalDto};
use crate::surface::dj_rehearse_set::DjRehearsalResult;
use crate::surface::dj_sync::LibrarySyncDto;

mod direction;
pub use direction::DjDirectionDto;

/// The speakers a DJ command acts on.
#[derive(Clone, Copy)]
pub struct DjSpeakers<'a> {
    pub transport: &'a dyn Transport,
    pub households: &'a [HouseholdState],
    /// The coordinator of the group the DJ feeds.
    pub coordinator: &'a PlayerId,
}

/// The policy identity attached to a running DJ feed. A persistent engine
/// distinguishes an old feed with missing provenance from an engine that
/// relies on the surface's in-memory bookkeeping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DjStarter {
    /// This engine does not retain caller identities; use the surface's copy.
    Unsupported,
    /// Re-evaluate every retained caller's current policy. A partially failed
    /// restart keeps its previous caller as well as the incoming caller until
    /// a successful explicit start establishes one identity again.
    Known(Vec<Client>),
    /// The feed is retained, but automatic Play needs an explicit new start.
    Missing,
}

/// Runs the DJ; see the module docs.
pub trait DjEngine: Send + Sync {
    /// Validate prospective steering without saving it or changing a feed.
    /// Multi-group controls check every direction before changing any group.
    /// Engines with no separate validation keep their existing behavior.
    fn steer_ready(
        &self,
        at: DjSpeakers<'_>,
        store: &dyn Store,
        steer: &DjSteer,
        clock: &dyn Clock,
    ) -> Result<(), Failure> {
        let _ = (at, store, steer, clock);
        Ok(())
    }

    /// Check that a start can select music and address its renderer without
    /// changing a speaker, session, feed, RNG or listening history. `steer`
    /// is the direction the caller will apply before starting; `None` keeps
    /// the current session. A scheduler calls this before claiming a run so
    /// unavailable dependencies can recover within its grace period.
    /// Engines without separate prerequisites keep their existing behavior.
    fn start_ready(
        &self,
        at: DjSpeakers<'_>,
        store: &dyn Store,
        steer: Option<&DjSteer>,
        clock: &dyn Clock,
    ) -> Result<(), Failure> {
        let _ = (at, store, steer, clock);
        Ok(())
    }

    /// Check a silent load before any scene writes. Unlike `start_ready`,
    /// the default refuses: an older engine must not start music and pause
    /// it afterward to emulate loading. Supporting engines check prospective
    /// steering, playable music and queue ownership without changing state.
    fn load_ready(
        &self,
        at: DjSpeakers<'_>,
        store: &dyn Store,
        steer: Option<&DjSteer>,
        clock: &dyn Clock,
    ) -> Result<(), Failure> {
        let _ = (at, store, steer, clock);
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ cannot load a queue without starting playback",
        ))
    }

    /// Start, skip or stop the DJ in the group `at.coordinator` leads.
    /// `clock` is the house's: its local day and time pick the time-of-day
    /// program and the energy target.
    fn act(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        action: DjAction,
        clock: &dyn Clock,
    ) -> Result<OutcomeDto, Failure>;

    /// Act for the authenticated caller. Persistent engines bind the client
    /// to a newly owned feed, including a start that partially fails, and
    /// save both together. A failed restart must preserve the previous
    /// starter of an already owned feed. Existing engines keep `act`.
    fn act_as(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        action: DjAction,
        clock: &dyn Clock,
        client: &Client,
    ) -> Result<OutcomeDto, Failure> {
        let _ = client;
        self.act(at, store, action, clock)
    }

    /// An operation-scoped gate rechecks the originally selected group.
    /// Engines that wait for their own state lock must call it after the
    /// lock is acquired, before changing feed ownership or persistent state.
    fn act_as_checked(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        action: DjAction,
        clock: &dyn Clock,
        client: &Client,
        before: &dyn Fn() -> Result<(), Failure>,
    ) -> Result<OutcomeDto, Failure> {
        before()?;
        self.act_as(at, store, action, clock, client)
    }

    /// Prepare an owned DJ queue for the caller without sending Play.
    /// Supporting engines retain a suspended feed before speaker writes and
    /// keep it suspended through playback events, maintenance and restart.
    /// An explicit subsequent start can resume the prepared queue.
    fn load_as(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        clock: &dyn Clock,
        client: &Client,
    ) -> Result<OutcomeDto, Failure> {
        let _ = (at, store, clock, client);
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ cannot load a queue without starting playback",
        ))
    }

    /// Recheck the retained audience after waiting for an engine lock and
    /// before changing silent-feed ownership or persistent state.
    fn load_as_checked(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        clock: &dyn Clock,
        client: &Client,
        before: &dyn Fn() -> Result<(), Failure>,
    ) -> Result<OutcomeDto, Failure> {
        before()?;
        self.load_as(at, store, clock, client)
    }

    /// The initiating policy client of this feed, including after restart
    /// or coordinator handoff. Missing persistent provenance must never fall
    /// back to a stale in-memory identity or the DJ's own exemption.
    fn starter(&self, coordinator: &PlayerId) -> DjStarter {
        let _ = coordinator;
        DjStarter::Unsupported
    }

    /// Replace or clear the steering of the group `at.coordinator` leads (its
    /// stored session). An unknown mood is `UNKNOWN_MOOD`; constraints the DJ
    /// can't honor are `INVALID_ARGUMENT`; clearing when there is nothing to
    /// clear changes nothing.
    fn steer(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        steer: &DjSteer,
        clock: &dyn Clock,
    ) -> Result<OutcomeDto, Failure>;

    /// Recheck a group after any engine lock or preparation, immediately
    /// before replacing its stored direction. Speaker writes are fenced
    /// separately; this gate also covers a steering-only request.
    fn steer_checked(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        steer: &DjSteer,
        clock: &dyn Clock,
        before: &dyn Fn() -> Result<(), Failure>,
    ) -> Result<OutcomeDto, Failure> {
        before()?;
        self.steer(at, store, steer, clock)
    }

    /// What the DJ plays in the group `at.coordinator` leads, why, what comes
    /// next, and how its next pick is steered. `queue_position` is the
    /// group's current queue position (1-based), which places the movement.
    fn status(
        &self,
        at: DjSpeakers<'_>,
        store: &dyn Store,
        queue_position: Option<u32>,
        clock: &dyn Clock,
    ) -> Result<DjStatusDto, Failure>;

    /// The set the DJ would play in the group `at.coordinator` leads, from
    /// `rehearsal.start` ([`crate::surface::dj_rehearse`]): planned offline
    /// from the group's history, the house's plays and the steering at each
    /// pick's time. It plays, queues and records nothing.
    fn rehearse(
        &self,
        at: DjSpeakers<'_>,
        store: &dyn Store,
        rehearsal: &DjRehearsal,
        clock: &dyn Clock,
    ) -> Result<DjRehearsalDto, Failure> {
        let _ = (at, store, rehearsal, clock);
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ cannot rehearse",
        ))
    }

    /// Preview all selected independent groups on one virtual clock. Every
    /// requested group retains its own result, with cross-group repeat
    /// avoidance accounting for the other groups' hypothetical picks.
    fn rehearse_set(
        &self,
        groups: &[DjSpeakers<'_>],
        store: &dyn Store,
        rehearsal: &DjRehearsal,
        clock: &dyn Clock,
    ) -> Vec<DjRehearsalResult> {
        let _ = (store, rehearsal, clock);
        groups
            .iter()
            .map(|_| {
                DjRehearsalResult::failed(Failure::new(
                    ErrorCode::NotImplemented,
                    "this DJ cannot rehearse independent groups together",
                ))
            })
            .collect()
    }

    /// Every mood and time-of-day program, and the steering in effect now:
    /// in the group `at` names, else the house's program.
    fn moods(
        &self,
        at: Option<DjSpeakers<'_>>,
        store: &dyn Store,
        clock: &dyn Clock,
    ) -> Result<DjMoodsDto, Failure>;

    /// Whether the DJ is feeding `coordinator`'s queue.
    fn feeds(&self, coordinator: &PlayerId) -> bool;

    /// The music is about to move away from the group `from` leads: until
    /// [`Self::moved`], the engine must not act on `from`'s playback (its
    /// queue is handed over and then empty, which is not the owner clearing
    /// it).
    fn moving(&self, from: &PlayerId) {
        let _ = from;
    }

    /// The music moved: the group `from` led plays on under `to` now (a
    /// `move` handed it over or replayed it there; `to == from` when it
    /// failed or the coordinator stayed). The engine carries what it keeps
    /// per group, its feed, across, and acts on playback again; the stored
    /// session is the surface's to re-key.
    fn moved(&self, from: &PlayerId, to: &PlayerId) {
        let _ = (from, to);
    }

    /// Retire the cached queue identity after a native content invalidation.
    /// This callback performs no speaker I/O; the next feed pass reconciles
    /// the actual revision and ordered contents before mutating the queue.
    fn on_queue_changed(&self, coordinator: &PlayerId) {
        let _ = coordinator;
    }

    /// Break implicit listening evidence when playback observations are lost.
    /// `Some` names the affected coordinator, even if it has left the current
    /// topology; `None` interrupts every retained feed after an upstream gap.
    /// This is not a queue edit or playback command: retain queue ownership,
    /// pending retries and steering, and perform no speaker I/O in this
    /// callback. Before feeding or beginning fresh listening evidence, require
    /// a fresh playback observation: Healthy can mean only a volume event or
    /// subscription renewal, and Resync retains the old playback snapshot.
    fn on_observation_gap(&self, coordinator: Option<&PlayerId>) {
        let _ = coordinator;
    }

    /// Reconcile feed ownership before processing playback, including after
    /// a spontaneous coordinator re-election. The engine must prove that a
    /// replacement inherited its queue before moving a feed or its steering.
    /// Called on live events and maintenance; unchanged topology should not
    /// cause network reads. The default leaves ownership unchanged.
    fn on_topology(
        &self,
        transport: &dyn Transport,
        snapshot: &fsonos_core::live::Snapshot,
        store: &mut dyn Store,
    ) {
        let _ = (transport, snapshot, store);
    }

    /// Fold `playback`, the coordinator's latest state, into its feed: record
    /// what plays and top the queue up. Failures are the engine's to log; the
    /// next playback change retries.
    fn on_playback(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        playback: &PlayerPlayback,
        clock: &dyn Clock,
    );

    /// Feed only while the caller identities used by the surface's playback
    /// caps still belong to this feed. Persistent engines compare `expected`
    /// under the same lock held through playback, so a concurrent start or
    /// handoff cannot reuse an earlier caller's exemption.
    fn on_playback_with_starter(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        playback: &PlayerPlayback,
        clock: &dyn Clock,
        expected: &DjStarter,
    ) {
        let _ = expected;
        self.on_playback(at, store, playback, clock);
    }

    /// The action-log rows the engine wrote since the last call (its own
    /// top-ups), for the surface to announce on the event stream. The
    /// default: none.
    fn take_logged(&self) -> Vec<LoggedAction> {
        Vec::new()
    }

    /// The feeds the engine carried to a new coordinator by itself since the
    /// last call ([`Self::on_topology`]), as `(from, to)`, so the surface
    /// carries what it keeps per group across too. The default: none.
    fn take_handovers(&self) -> Vec<(PlayerId, PlayerId)> {
        Vec::new()
    }

    /// Seconds from `clock`'s now until the time-of-day program picks
    /// another mood: how long a mood that a schedule or a scene starts the
    /// DJ in lasts, so the program takes over again. `None` (the default):
    /// it lasts until cleared.
    fn until_program_changes(&self, clock: &dyn Clock) -> Option<u64> {
        let _ = clock;
        None
    }

    /// Record the owner's like or dislike of the work playing in the
    /// group `at.coordinator` leads (its composer and performer too).
    fn feedback(
        &self,
        at: DjSpeakers<'_>,
        store: &mut dyn Store,
        signal: DjFeedback,
        clock: &dyn Clock,
    ) -> Result<DjFeedbackDto, Failure> {
        let _ = (at, store, signal, clock);
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ takes no feedback",
        ))
    }

    /// Editable owner-wide moods/programs and the exact revision to save.
    fn configuration(&self) -> Result<DjConfigDto, Failure> {
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ has no editable configuration",
        ))
    }

    /// Persist checked owner-wide configuration if its revision still matches.
    fn configure(
        &self,
        request: &DjConfigureRequest,
        store: &dyn Store,
        clock: &dyn Clock,
    ) -> Result<DjConfiguredDto, Failure> {
        let _ = (request, store, clock);
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ has no editable configuration",
        ))
    }

    /// The owner's standing preferences ([`crate::surface::dj_prefs`]).
    fn preferences(&self) -> Result<PreferencesDto, Failure> {
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ keeps no preferences",
        ))
    }

    /// Set or unset one standing preference; it applies from the next pick.
    fn prefer(&self, change: &PrefChange) -> Result<PreferredDto, Failure> {
        let _ = change;
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ keeps no preferences",
        ))
    }

    /// Start refreshing the library cache from Spotify, in the
    /// background, unless a refresh is running
    /// ([`crate::surface::dj_sync`]); where it stands.
    fn sync_library(&self) -> Result<LibrarySyncDto, Failure> {
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ has no library to refresh",
        ))
    }

    /// Where the library refresh stands.
    fn library_sync(&self) -> Result<LibrarySyncDto, Failure> {
        Err(Failure::new(
            ErrorCode::NotImplemented,
            "this DJ has no library to refresh",
        ))
    }
}

/// Steering filters (and one nudge) on what the DJ may pick: fsonos-spotify's
/// `DjConstraints` field for field, without the expiry a steer sets from
/// `for_secs`. Every field is optional; the default constrains nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SteerConstraints {
    /// Only these composers ("Bach", "J.S. Bach", "Saint-Saëns").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_composers: Vec<String>,
    /// Never these composers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_composers: Vec<String>,
    /// Only works by these artists: any credited artist, a classical work's
    /// performers included ("Miles Davis", "The Beatles", "Yo-Yo Ma").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_artists: Vec<String>,
    /// Nothing by these artists.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_artists: Vec<String>,
    /// Only works tagged with one of these genres, as the library read
    /// tags them ("jazz" finds "cool jazz"; every classical work is
    /// "classical").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_genres: Vec<String>,
    /// Nothing tagged with these genres.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_genres: Vec<String>,
    /// Only these periods (classical works only: a song has none):
    /// medieval, renaissance, baroque, classical, romantic, late_romantic,
    /// impressionist, modern, contemporary.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub periods: Vec<String>,
    /// Never these periods (classical works).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_periods: Vec<String>,
    /// Only works released in these decades, each named by its first year
    /// (1960 for the sixties).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decades: Vec<u16>,
    /// Never works released in these decades ("no 80s tonight": 1980).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_decades: Vec<u16>,
    /// At least one of these in the work's title, movements, album or
    /// artists. Categories expand (piano, chamber, orchestral, choral,
    /// opera, song, vocal); other words match whole words.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include_keywords: Vec<String>,
    /// None of these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_keywords: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_work_minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_work_minutes: Option<u32>,
    /// Shift the energy: -2 (much calmer) ..= 2 (much brighter).
    pub energy_bias: i8,
    /// Let works past the long-work limit (operas, Passions) in.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_long_works: bool,
    /// Keep every steering filter when matching music is scarce. If none
    /// matches, defer new selections instead of relaxing the filters.
    /// Already queued music and standing-preference fallback are unchanged.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub strict: bool,
}

impl SteerConstraints {
    /// Whether they constrain nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What a steer does to a zone's DJ session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // one per request, never kept in bulk
pub enum DjSteer {
    /// Replace the session: a mood (lowercase) and constraints laid over
    /// it, lapsing `for_secs` from now (`None`: until cleared).
    Set {
        mood: Option<String>,
        constraints: SteerConstraints,
        for_secs: Option<u64>,
    },
    /// Delete the session: the DJ follows the time-of-day program.
    Clear,
}

/// `GET /zones/{room}/dj` / the `dj_status` tool / `fsonos dj status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjStatusDto {
    /// The zone: its coordinator's room.
    pub zone: String,
    /// Whether the DJ feeds the zone's queue.
    pub running: bool,
    /// The DJ's work playing now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DjWorkDto>,
    /// The DJ's works queued after it, at most two.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<DjWorkDto>,
    /// How the DJ's next pick is steered.
    pub steering: DjSteeringDto,
    /// What the DJ last ran into feeding the zone's queue, until it feeds it
    /// again or is told to do something there: a top-up that failed (it
    /// tries again), or why it stopped on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One of the DJ's works: a song, or every movement of one classical
/// recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjWorkDto {
    /// The composer, or a song's lead artist.
    pub composer: String,
    pub title: String,
    /// The recording's artists other than the composer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub performers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// How many movements it has.
    pub movements: u32,
    /// The movement playing (1-based), on the work playing now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movement: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movement_title: Option<String>,
    /// Its length, when its movements' lengths are known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    /// Why the DJ chose it.
    pub reason: DjReasonDto,
}

/// Why the DJ chose a work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjReasonDto {
    /// One line, e.g. "Brahms not heard in 4 days; balancing toward
    /// late-Romantic; gentle evening target".
    pub summary: String,
    /// Every factor that moved its odds, in the order the DJ weighed them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub factors: Vec<DjFactorDto>,
    /// Steering filters dropped because too few works passed them, in the
    /// order they relaxed: keyword, period, length, composer, artist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relaxed: Vec<String>,
}

/// One factor of a pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjFactorDto {
    /// e.g. `composer_spacing`, `energy_fit`, `feedback`.
    pub factor: String,
    /// Per mille: 1000 is neutral, above favors the work, below disfavors
    /// it.
    pub weight: i32,
}

/// How the DJ's next pick in a zone is steered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjSteeringDto {
    /// `session` (set with dj_steer), `program` (the time-of-day program in
    /// moods.toml), `none`, or `unavailable` when steering could not be read.
    /// Unavailable steering defers new selections and retains queued playback.
    pub source: String,
    /// The effective mood, including the time-of-day program when the
    /// session does not select one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mood: Option<String>,
    /// The active session's explicit mood. Null follows the time-of-day
    /// program (and is also used when no session is active). Always present
    /// on the wire so clients can distinguish it from older observations
    /// that reported only the effective mood.
    #[serde(default)]
    pub session_mood: Option<String>,
    /// The constraints in effect: the mood's, with the session's on top.
    #[serde(default, skip_serializing_if = "SteerConstraints::is_empty")]
    pub constraints: SteerConstraints,
    /// What a session adds to its mood: its own constraints (empty for the
    /// program). The summary names the mood and these; the mood's own
    /// filters come with its name.
    #[serde(default, skip_serializing_if = "SteerConstraints::is_empty")]
    pub added: SteerConstraints,
    /// When the session lapses (unix seconds); the program takes over then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// How long until then, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

/// `GET /dj/moods` / the `dj_moods` tool / `fsonos dj moods`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjMoodsDto {
    /// Built-in and moods.toml moods, by name.
    pub moods: Vec<DjMoodDto>,
    /// The time-of-day programs: the mood a zone plays when its session
    /// names none (the first that covers the time).
    pub programs: Vec<DjProgramDto>,
    /// The steering in effect now.
    pub now: DjSteeringDto,
}

/// A named mood.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjMoodDto {
    pub name: String,
    pub constraints: SteerConstraints,
}

impl DjStatusDto {
    /// The status as a few sentences: what plays and why, what comes next,
    /// and the steering.
    #[must_use]
    pub fn summary(&self) -> String {
        let zone = &self.zone;
        let mut text = match (&self.now, self.running) {
            (_, false) => format!("The DJ isn't running in {zone}'s group."),
            (None, true) => format!("The DJ runs in {zone}'s group; none of its works plays now."),
            (Some(work), true) => {
                let movement = match (work.movement, &work.movement_title) {
                    (Some(m), Some(title)) => {
                        format!(", movement {m} of {}: {title}", work.movements)
                    }
                    _ => String::new(),
                };
                format!(
                    "The DJ in {zone}'s group plays {}{movement}. Why: {}.",
                    work.line(),
                    work.reason.summary
                )
            }
        };
        if !self.next.is_empty() {
            let next: Vec<String> = self.next.iter().map(DjWorkDto::line).collect();
            let _ = write!(text, " Next: {}.", next.join("; "));
        }
        let _ = write!(text, " Steering: {}.", self.steering.summary());
        if let Some(problem) = &self.problem {
            let _ = write!(text, " {problem}.");
        }
        text
    }
}

impl DjWorkDto {
    /// "Brahms: Symphony No. 4 (Sim Ensemble; 40 min)".
    #[must_use]
    pub fn line(&self) -> String {
        let mut about: Vec<String> = Vec::new();
        if !self.performers.is_empty() {
            about.push(self.performers.join(", "));
        }
        if let Some(minutes) = self.minutes {
            about.push(format!("{minutes} min"));
        }
        if about.is_empty() {
            format!("{}: {}", self.composer, self.title)
        } else {
            format!("{}: {} ({})", self.composer, self.title, about.join("; "))
        }
    }
}

impl DjSteeringDto {
    /// "steered: focus mood, Bach only, for another 2 hours", "the
    /// time-of-day program: calm mood", or "none". A mood is named with
    /// only what a session adds to it, not its own filters.
    #[must_use]
    pub fn summary(&self) -> String {
        let shown = if self.mood.is_some() {
            &self.added
        } else {
            &self.constraints
        };
        let mut steering = describe_steer(self.mood.as_deref(), shown, None);
        if self.constraints.strict && !shown.strict {
            steering.push_str(", strict filters (no fallback)");
        }
        match self.source.as_str() {
            "session" => match self.expires_in_secs {
                Some(secs) => format!("steered: {steering}, for another {}", span(secs)),
                None => format!("steered: {steering}, until cleared"),
            },
            "program" => format!("the time-of-day program: {steering}"),
            "unavailable" => "unavailable; new selections are deferred".to_owned(),
            _ => "none".to_owned(),
        }
    }
}

impl DjMoodsDto {
    /// Every mood and program in a few lines, and the steering now.
    #[must_use]
    pub fn summary(&self) -> String {
        let moods: Vec<String> = self
            .moods
            .iter()
            .map(
                |m| match describe_steer(None, &m.constraints, None).as_str() {
                    "no steering" => m.name.clone(),
                    about => format!("{} ({about})", m.name),
                },
            )
            .collect();
        let programs: Vec<String> = self
            .programs
            .iter()
            .map(|p| format!("{} {}–{} {}", p.days.join(","), p.from, p.to, p.mood))
            .collect();
        let mut text = format!("Moods: {}.", moods.join("; "));
        if !programs.is_empty() {
            let _ = write!(text, " Programs: {}.", programs.join("; "));
        }
        let _ = write!(text, " Now: {}.", self.now.summary());
        text
    }
}

/// A steer in words: "focus mood, Bach only, without vocal, calmer, for 2
/// hours" ("no steering" when it names nothing).
#[must_use]
pub fn describe_steer(mood: Option<&str>, c: &SteerConstraints, for_secs: Option<u64>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(mood) = mood {
        parts.push(format!("{mood} mood"));
    }
    let mut list = |items: &[String], says: fn(&str) -> String| {
        if !items.is_empty() {
            parts.push(says(&items.join(" or ")));
        }
    };
    list(&c.include_composers, |l| format!("{l} only"));
    list(&c.exclude_composers, |l| format!("no {l}"));
    list(&c.include_artists, |l| format!("by {l}"));
    list(&c.exclude_artists, |l| format!("nothing by {l}"));
    list(&c.include_genres, |l| format!("{l} only"));
    list(&c.exclude_genres, |l| format!("no {l}"));
    list(&c.periods, |l| format!("{} works", l.replace('_', "-")));
    list(&c.exclude_periods, |l| {
        format!("no {} works", l.replace('_', "-"))
    });
    let decades: Vec<String> = c.decades.iter().map(|d| format!("the {d}s")).collect();
    list(&decades, |l| format!("from {l}"));
    let not_decades: Vec<String> = c
        .exclude_decades
        .iter()
        .map(|d| format!("the {d}s"))
        .collect();
    list(&not_decades, |l| format!("nothing from {l}"));
    list(&c.include_keywords, |l| format!("with {l}"));
    list(&c.exclude_keywords, |l| format!("without {l}"));
    match (c.min_work_minutes, c.max_work_minutes) {
        (Some(min), Some(max)) => parts.push(format!("works of {min} to {max} minutes")),
        (Some(min), None) => parts.push(format!("works of {min} minutes or more")),
        (None, Some(max)) => parts.push(format!("works up to {max} minutes")),
        (None, None) => {}
    }
    let energy = match c.energy_bias {
        i8::MIN..=-2 => "much calmer",
        -1 => "calmer",
        0 => "",
        1 => "brighter",
        2..=i8::MAX => "much brighter",
    };
    if !energy.is_empty() {
        parts.push(energy.to_owned());
    }
    if c.allow_long_works {
        parts.push("long works allowed".to_owned());
    }
    if c.strict {
        parts.push("strict filters (no fallback)".to_owned());
    }
    if let Some(secs) = for_secs {
        parts.push(format!("for {}", span(secs)));
    }
    if parts.is_empty() {
        "no steering".to_owned()
    } else {
        parts.join(", ")
    }
}

/// "2 hours", "90 minutes", "1 day" (whole minutes, rounded up).
#[must_use]
pub fn span(secs: u64) -> String {
    let minutes = secs.div_ceil(60);
    let count = |n: u64, unit: &str| {
        if n == 1 {
            format!("1 {unit}")
        } else {
            format!("{n} {unit}s")
        }
    };
    if minutes > 0 && minutes.is_multiple_of(24 * 60) {
        count(minutes / (24 * 60), "day")
    } else if minutes > 0 && minutes.is_multiple_of(60) {
        count(minutes / 60, "hour")
    } else {
        count(minutes, "minute")
    }
}

/// A time-of-day program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DjProgramDto {
    pub mood: String,
    /// `mon` … `sun`.
    pub days: Vec<String>,
    /// `HH:MM`, local time; a window ending before it starts runs past
    /// midnight.
    pub from: String,
    pub to: String,
}
