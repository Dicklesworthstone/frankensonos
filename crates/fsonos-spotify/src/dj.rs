//! The DJ: pure selection over whole works, in whatever genres the owner's
//! library holds.
//!
//! The unit of selection is the [`Work`] ([`crate::works`]): a classical
//! piece's movements, played together and in order, or a song on its own. A
//! parsed work is never split; a title that doesn't parse is a one-track
//! work. A song's "composer" is its lead artist, so the composer spacing and
//! balance below spread a pop or jazz set across artists. Given the
//! [`WorkPool`] and
//! the play history — per-track rows, where a work counts as played when any
//! of its movements plays — pick the next work for pleasant variety:
//!
//! * **Anti-repeat.** A work never recurs within
//!   [`DjConfig::work_cooldown_plays`] work plays or
//!   [`DjConfig::work_cooldown_secs`] seconds, and works heard a while ago stay
//!   de-weighted until well clear of that. The time-based cooldown is
//!   house-wide and shared by recordings with the same work key: a work
//!   another room played or has queued
//!   ([`PickContext::elsewhere`]) waits here too. If the cooldown leaves too few works
//!   (a small library, a long session), the DJ rotates through the
//!   least-recently-played slice instead of repeating.
//! * **Spread.** No artist or composer recurs within
//!   [`DjConfig::artist_cooldown_works`] works while another qualifies among
//!   the fresh works or the oldest rotation candidates. The
//!   same artist, composer or album is strongly de-weighted for a few works
//!   and recovers quadratically; same-genre and same-period runs are damped
//!   and genres or periods missing from the last few works are favored;
//!   prolific artists and composers are damped (weight ∝ 1/√distinct
//!   permitted works) so a shelf of Bach cantatas doesn't drown out three
//!   Fauré pieces. Each distinct work draws with the mean score of its
//!   strongest admitted manual preference tier (pinned, favored, or neutral);
//!   its recording then draws from every eligible edition with the original
//!   scores. Additional neutral editions cannot dilute a pin or favor, and
//!   preferences stay soft without joining different recordings' movements.
//! * **Energy.** A work's energy is its first movement's. Prefer works near
//!   the time-of-day target (closely for a tempo marking, loosely for a
//!   song's genre, which only guesses; where nothing says, as well as the
//!   other candidates fit on average) and
//!   avoid jarring jumps from one work to the next (a finale's Presto into a
//!   quiet opening is the concert norm, so the step is measured between the
//!   works' characters, not their edges).
//! * **Shape.** Works longer than [`DjConfig::max_work_minutes`] (full operas,
//!   Passions) are left out unless allowed; works missing movements still play
//!   — what the library has, in order — at reduced weight; works the owner
//!   liked are favored.
//! * **Taste.** With a [`FeedbackModel`] ([`crate::feedback`]), the owner's
//!   decayed likes, dislikes, skips and full listens scale each work's weight
//!   (×0.25 – ×1.6), and twice-disliked works sit out while any other work
//!   qualifies.
//! * **Preferences.** Under the owner's standing preferences
//!   ([`WorkPool::with_preferences`], [`crate::prefs`]), banned and avoided
//!   works leave the pool before steering (a steer asking for one by name
//!   brings it back), explicit ones stay out unless allowed, favored works
//!   weigh ×2 and pinned ones ×3, and feedback can't push those below
//!   neutral. Avoids relax when every remaining work is avoided unless
//!   `strict_avoids` is enabled. A preferred energy replaces the time-of-day curve.
//! * **Precedence.** Each soft rung outweighs every rung below it together.
//!   The account's signals, the lowest, are a liked work's ×1.1 times its
//!   taste weight ([`crate::taste`]), at most ×1.25 together
//!   ([`ACCOUNT_MAX_PM`]); learned feedback above them is ×0.25 – ×1.6, so
//!   one fresh dislike (×0.71 or less) cancels a like and the most taste; a
//!   favor's ×2 is at least the most feedback and the account give together
//!   (×1.6 × ×1.25); and a steer's filters decide what may play at all.
//!
//! Every pick carries a [`PickReason`]. Weights are integer per-mille factors
//! and every iteration runs in pool or history order, so a seeded [`Rng`]
//! reproduces a set exactly anywhere.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::classical::{CandidatePool, ClassicalTrack, EnergyBasis, Period};
use crate::feedback::FeedbackModel;
use crate::prefs::{Preferences, Verdict};
use crate::steer::{Moods, Relaxation, Steer, admit_among, admits, haystack, names};
use crate::works::{Completeness, Work, group_works};

mod balance;
use balance::{RecordingLottery, composer_counts};

/// A seedable, dependency-free pseudo-random generator (xorshift64*, seeded
/// through splitmix64 so nearby seeds diverge immediately). Keeping randomness
/// in-crate avoids pulling `rand` and makes DJ picks reproducible.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // xorshift's one forbidden state is zero.
        Self(if z == 0 { 0x9E37_79B9_7F4A_7C15 } else { z })
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform value in `0..n` (n > 0), without modulo bias.
    pub fn below_u64(&mut self, n: u64) -> u64 {
        assert!(n > 0, "Rng::below_u64(0)");
        let zone = u64::MAX - u64::MAX % n;
        loop {
            let x = self.next_u64();
            if x < zone {
                return x % n;
            }
        }
    }

    /// Uniform index in `0..n` (n > 0).
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.below_u64(as_u64(n))).expect("value below a usize fits a usize")
    }
}

fn as_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// One entry of play history (the store's `play_history` row): a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRecord {
    pub source_uri: String,
    /// Unix seconds, when known.
    pub played_at: Option<i64>,
}

impl PlayRecord {
    #[must_use]
    pub fn new(source_uri: impl Into<String>) -> Self {
        Self {
            source_uri: source_uri.into(),
            played_at: None,
        }
    }

    #[must_use]
    pub fn at(source_uri: impl Into<String>, played_at: i64) -> Self {
        Self {
            source_uri: source_uri.into(),
            played_at: Some(played_at),
        }
    }
}

/// A track a renderer recently failed to play. Every recording containing it
/// waits until `retry_at`; this is availability evidence, never taste feedback
/// or a synthetic listen. Other recordings of the same work remain eligible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnavailableTrack {
    pub source_uri: String,
    /// Unix seconds. An unknown or backwards clock cannot end the exclusion.
    pub retry_at: i64,
}

/// Tuning for [`pick_next`] and [`plan`]. Plays and spacings count *work*
/// plays: a work's movements heard back to back count once. The track-based
/// cooldown this replaced (150 track plays) converts at the ~3.7 movements per
/// work of a typical classical library to 40 work plays; the composer and
/// album spacings (8 tracks each) to 4 and 3 works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjConfig {
    /// Hard: a work can't recur within this many work plays…
    pub work_cooldown_plays: usize,
    /// …nor within this many seconds (when history carries timestamps).
    pub work_cooldown_secs: i64,
    /// No artist (a song's lead artist, a classical work's composer) recurs
    /// within this many work plays while another qualifies after anti-repeat.
    pub artist_cooldown_works: usize,
    /// Soft: work plays over which a composer recovers from being heard.
    pub composer_spacing: usize,
    /// Soft: work plays over which an album (≈ the same performers) recovers.
    pub album_spacing: usize,
    /// How many recent work plays count when favoring absent periods.
    pub period_memory: usize,
    /// How many history rows (tracks) to scan; older plays are ignored.
    pub history_horizon: usize,
    /// Weight for works with a movement the owner individually liked (at
    /// most [`ACCOUNT_MAX_PM`], together with the work's taste weight).
    pub liked_boost_pm: u64,
    /// Weight for works missing movements (Partial or Unknown).
    pub incomplete_pm: u64,
    /// Works longer than this are left out unless `allow_long_works`.
    pub max_work_minutes: u32,
    pub allow_long_works: bool,
    /// Steering filters relax (keywords, then periods, then length) while
    /// fewer works than this pass them.
    pub min_steered_works: usize,
    /// Complete partly-held works from their albums' track lists
    /// (`crate::expand`); a work that can't be completed still plays what
    /// the library has, at `incomplete_pm`.
    pub expand_partial_works: bool,
    /// The queue may hold this many tracks before the DJ takes its
    /// long-played works off it: players hold about 1,000, a DJ left on for
    /// days would fill them, and every re-read of the queue slows as it
    /// grows.
    pub trim_queue_at: u32,
    /// How many tracks behind the one playing stay on the queue when it is
    /// trimmed (for going back).
    pub keep_played: u32,
}

impl Default for DjConfig {
    fn default() -> Self {
        Self {
            work_cooldown_plays: 40,
            work_cooldown_secs: 24 * 60 * 60,
            artist_cooldown_works: 2,
            composer_spacing: 4,
            album_spacing: 3,
            period_memory: 4,
            history_horizon: 2000,
            liked_boost_pm: LIKED_PM,
            incomplete_pm: 600,
            max_work_minutes: 75,
            allow_long_works: false,
            min_steered_works: 5,
            expand_partial_works: true,
            trim_queue_at: 400,
            keep_played: 50,
        }
    }
}

/// What the DJ knows about "now" when picking.
#[derive(Debug, Clone, Copy, Default)]
pub struct PickContext<'h> {
    /// Play history, one row per track, most recent last.
    pub history: &'h [PlayRecord],
    /// What the house's other rooms played lately or have queued: a work
    /// heard there within [`DjConfig::work_cooldown_secs`] cools here too, so
    /// two rooms do not repeat each other's music. Only the cooldown reads
    /// it; energy, spacing and runs follow this room's `history`.
    pub elsewhere: &'h [PlayRecord],
    /// Transient renderer failures in this group. Active entries exclude whole
    /// recordings before steering and rotation; neither can relax them.
    pub unavailable: &'h [UnavailableTrack],
    /// Current Unix time (enables the time-based cooldown).
    pub now: Option<i64>,
    /// Local hour 0–23 (enables the time-of-day energy target).
    pub local_hour: Option<u8>,
    /// Explicit energy target 0–100; overrides the time of day.
    pub energy_target: Option<u8>,
    /// A mood or constraints steering the pick ([`crate::steer`]); ignored
    /// once its constraints have lapsed.
    pub steer: Option<&'h Steer>,
    /// The owner's feedback, decayed to when it was loaded
    /// ([`crate::feedback`]); reload it now and then (daily is plenty).
    pub feedback: Option<&'h FeedbackModel>,
}

/// The energy the DJ aims for at a given local hour: calm through the night,
/// building through the morning, liveliest mid-morning, winding down after
/// dinner.
#[must_use]
pub fn energy_target_for_hour(hour: u8) -> u8 {
    match hour % 24 {
        0..=4 => 20,
        5..=6 => 30,
        7..=8 => 45,
        9..=11 => 60,
        12..=13 => 55,
        14..=16 => 58,
        17..=18 => 50,
        19..=20 => 42,
        21 => 32,
        _ => 25,
    }
}

/// A weight factor that moved a work's odds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Factor {
    /// 1/√(the composer's distinct permitted works).
    ComposerBalance,
    /// The composer was heard a few works ago.
    ComposerSpacing,
    /// The album was heard a few works ago.
    AlbumSpacing,
    /// The work was heard before and is still recovering.
    Recency,
    /// Its period is on a run.
    PeriodRun,
    /// Its period is missing from the last few works.
    PeriodAbsent,
    /// Closeness to the energy target.
    EnergyFit,
    /// The step from the previous work's energy.
    EnergyJump,
    /// The owner liked one of its movements.
    Liked,
    /// Movements are missing from the library.
    Incomplete,
    /// Chosen from the least-recently-played slice (cooldown exhausted).
    Rotation,
    /// Longer than the long-work limit, allowed this time.
    LongWork,
    /// The owner's feedback on the work, its composer or performer.
    Feedback,
    /// The owner's preferences favor (2000) or pin (3000) it.
    Preference,
    /// The owner's other Spotify signals favor it: top tracks, their own
    /// playlists, recent plays, followed and top artists.
    Taste,
    /// 1/√(the artist's distinct permitted songs): [`Self::ComposerBalance`]
    /// for a song's lead artist.
    ArtistBalance,
    /// The artist was heard a few works ago (a song's lead artist).
    ArtistSpacing,
    /// Its genre is on a run.
    GenreRun,
    /// Its genre is missing from the last few works.
    GenreAbsent,
    /// Every work left is avoided in the owner's preferences, so the avoids
    /// relaxed (a flag, recorded at 1000).
    Avoided,
}

/// Why a work was chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickReason {
    /// Every non-neutral factor in evaluation order, per-mille (1000 =
    /// neutral). `Rotation` and `LongWork` are flags, recorded at 1000.
    pub factors: Vec<(Factor, i32)>,
    /// Steering filters dropped because too few works passed them, in the
    /// order they relaxed.
    pub relaxed: Vec<Relaxation>,
    /// One readable line, e.g. "Brahms not heard in 4 days; balancing toward
    /// late-Romantic; gentle evening target".
    pub summary: String,
}

impl PickReason {
    #[must_use]
    pub fn has(&self, factor: Factor) -> bool {
        self.factors.iter().any(|&(f, _)| f == factor)
    }
}

/// A planned work: all its movements, in playing order, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedWork<'p> {
    pub work: &'p Work,
    /// `work.movements`: the queue takes them all, in this order.
    pub movements: &'p [ClassicalTrack],
    pub reason: PickReason,
}

/// The works the DJ chooses from, indexed for picking.
#[derive(Debug, Clone, Default)]
pub struct WorkPool {
    works: Vec<Work>,
    /// Track URI → (work, movement).
    by_track: HashMap<String, (usize, usize)>,
    /// Earlier recordings containing the same stream. The primary index above
    /// retains the last location for movement order and metadata lookups.
    other_recordings: HashMap<String, Vec<usize>>,
    /// Per work, the normalized text steering keywords match against.
    haystacks: Vec<String>,
    /// Whether the works span more than one genre (else genre balance is
    /// moot).
    mixed_genres: bool,
    /// The owner's standing preferences ([`crate::prefs`]) and, per work,
    /// how they treat it.
    preferences: Preferences,
    verdicts: Vec<Verdict>,
}

impl WorkPool {
    #[must_use]
    pub fn new(pool: &CandidatePool) -> Self {
        Self::from_works(group_works(pool.tracks()))
    }

    #[must_use]
    pub fn from_works(mut works: Vec<Work>) -> Self {
        // A URI can occur in several recordings. A clean copy of conflicting
        // metadata must not admit the very same stream as another explicit copy.
        let explicit: HashSet<String> = works
            .iter()
            .flat_map(|work| &work.movements)
            .filter(|movement| movement.explicit)
            .map(|movement| movement.track.source_uri.clone())
            .collect();
        let mut by_track = HashMap::new();
        let mut other_recordings: HashMap<String, Vec<usize>> = HashMap::new();
        for (w, work) in works.iter_mut().enumerate() {
            for (m, movement) in work.movements.iter_mut().enumerate() {
                movement.explicit |= explicit.contains(&movement.track.source_uri);
                let uri = &movement.track.source_uri;
                if let Some((previous, _)) = by_track.insert(uri.clone(), (w, m))
                    && previous != w
                {
                    other_recordings
                        .entry(uri.clone())
                        .or_default()
                        .push(previous);
                }
            }
        }
        let haystacks = works.iter().map(haystack).collect();
        let first_genre = works.iter().find_map(Work::genre);
        let mixed_genres = works
            .iter()
            .filter_map(Work::genre)
            .any(|g| Some(g) != first_genre);
        let verdicts = works
            .iter()
            .map(|work| Verdict {
                explicit: work.movements.iter().any(|m| m.explicit),
                ..Verdict::default()
            })
            .collect();
        Self {
            works,
            by_track,
            other_recordings,
            haystacks,
            mixed_genres,
            preferences: Preferences::default(),
            verdicts,
        }
    }

    /// The pool under the owner's preferences; `moods` resolves the moods
    /// they name (the same moods steering uses).
    #[must_use]
    pub fn with_preferences(mut self, preferences: Preferences, moods: &Moods) -> Self {
        self.verdicts = self
            .works
            .iter()
            .zip(&self.haystacks)
            .map(|(work, hay)| preferences.verdict(work, hay, moods))
            .collect();
        self.preferences = preferences;
        self
    }

    #[must_use]
    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    /// How the preferences treat the work at `index` in [`Self::works`].
    #[must_use]
    pub fn verdict(&self, index: usize) -> Verdict {
        self.verdicts[index]
    }

    /// The works the preferences let play, before steering: no explicit
    /// ones unless allowed, nothing banned or avoided, except what an active
    /// steer asks for by name. Unless strict avoids are enabled, avoids relax
    /// (the flag) only when they would leave nothing.
    fn allowed(&self, steer: Option<&Steer>, unavailable: &HashSet<&str>) -> (Vec<usize>, bool) {
        let named = |w: usize| steer.is_some_and(|s| names(&self.works[w], &s.constraints));
        let playable: Vec<usize> = (0..self.len())
            .filter(|&w| {
                let v = self.verdicts[w];
                (self.preferences.explicit || !v.explicit)
                    && (!v.banned || named(w))
                    && (unavailable.is_empty()
                        || self.works[w].movements.iter().all(|movement| {
                            !unavailable.contains(movement.track.source_uri.as_str())
                        }))
            })
            .collect();
        let kept: Vec<usize> = playable
            .iter()
            .copied()
            .filter(|&w| !self.verdicts[w].avoids() || named(w))
            .collect();
        if kept.is_empty() && !playable.is_empty() && !self.preferences.strict_avoids {
            (playable, true)
        } else {
            (kept, false)
        }
    }

    /// Why no work may play though the library has some: preferences exclude
    /// every work, or strict steering matches none of the permitted works.
    /// An active named steer retains its precedence over standing bans.
    /// `None` when a work may play, or the library is empty.
    #[must_use]
    pub fn why_nothing_plays(&self, steer: Option<&Steer>, now: Option<i64>) -> Option<String> {
        let steer = steer.filter(|s| s.constraints.is_active(now));
        if self.is_empty() {
            return None;
        }
        let allowed = self.allowed(steer, &HashSet::new()).0;
        if !allowed.is_empty() {
            let constraints = &steer.filter(|s| s.constraints.strict)?.constraints;
            if allowed
                .iter()
                .any(|&w| admits(&self.works[w], &self.haystacks[w], constraints, &[]))
            {
                return None;
            }
            let filters: Vec<&str> = Relaxation::ORDER
                .into_iter()
                .filter(|&family| constraints.constrains(family))
                .map(Relaxation::label)
                .collect();
            return Some(format!(
                "no music matches strict steering: none of {} permitted works pass the {} filters; \
                 edit or clear the steering to allow new selections",
                allowed.len(),
                filters.join(", ")
            ));
        }
        let named = |w: usize| steer.is_some_and(|s| names(&self.works[w], &s.constraints));
        let (mut banned, mut explicit, mut avoided) = (0_usize, 0_usize, 0_usize);
        for (w, verdict) in self.verdicts.iter().enumerate() {
            if verdict.banned && !named(w) {
                banned += 1;
            } else if verdict.explicit && !self.preferences.explicit {
                explicit += 1;
            } else if self.preferences.strict_avoids && verdict.avoids() && !named(w) {
                avoided += 1;
            }
        }
        let mut why = Vec::new();
        if banned > 0 {
            why.push(format!("{banned} banned"));
        }
        if explicit > 0 {
            why.push(format!("{explicit} explicit while explicit tracks are off"));
        }
        if avoided > 0 {
            why.push(format!("{avoided} avoided while strict avoids are on"));
        }
        Some(format!(
            "your preferences keep all {} works out: {}",
            self.len(),
            why.join(", ")
        ))
    }

    #[must_use]
    pub fn works(&self) -> &[Work] {
        &self.works
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.works.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.works.is_empty()
    }

    /// Accepted content metadata for a retained DJ selection. A missing URI
    /// and a known clean track have different admission rules on catalog reload.
    pub(crate) fn track_explicit(&self, source_uri: &str) -> Option<bool> {
        self.by_track
            .get(source_uri)
            .map(|&(work, movement)| self.works[work].movements[movement].explicit)
    }

    /// Movements still waiting after an interrupted add must meet current hard
    /// constraints. Soft preferences only affect the next pick. Match the whole
    /// ordered recording: a stream can also appear on an unrelated album.
    pub(crate) fn permits_completion<'a>(
        &self,
        tracks: impl Iterator<Item = &'a str> + Clone,
        steer: Option<&Steer>,
        now: i64,
    ) -> bool {
        let steer = steer.filter(|s| s.constraints.is_active(Some(now)));
        let strict = steer.filter(|s| s.constraints.strict);
        if self.preferences.ban == Default::default()
            && (!self.preferences.strict_avoids || self.preferences.avoid == Default::default())
            && strict.is_none()
        {
            return true;
        }
        let Some(first) = tracks.clone().next() else {
            return false;
        };
        let mut matches = self
            .recording_indices(first)
            .filter(|&i| {
                self.works[i]
                    .movements
                    .iter()
                    .map(|m| m.track.source_uri.as_str())
                    .eq(tracks.clone())
            })
            .peekable();
        // Incomplete or conflicting evidence cannot authorize another add.
        matches.peek().is_some()
            && matches.all(|i| {
                let work = &self.works[i];
                let verdict = self.verdicts[i];
                let restricted = verdict.banned || (self.preferences.strict_avoids && verdict.avoids());
                (!restricted || steer.is_some_and(|s| names(work, &s.constraints)))
                    && strict.is_none_or(|s| admits(work, &self.haystacks[i], &s.constraints, &[]))
            })
    }

    fn recording_indices(&self, uri: &str) -> impl Iterator<Item = usize> {
        self.by_track
            .get(uri)
            .map(|&(i, _)| i)
            .into_iter()
            .chain(self.other_recordings.get(uri).into_iter().flatten().copied())
    }

    /// An observed stream cools every work that contains it. It may appear in
    /// several album expansions, including recordings with different work keys.
    fn recordings_with(&self, uri: &str) -> impl Iterator<Item = &Work> {
        self.recording_indices(uri).map(|index| &self.works[index])
    }

    /// The work a track belongs to.
    #[must_use]
    pub fn work_of(&self, source_uri: &str) -> Option<&Work> {
        self.by_track.get(source_uri).map(|&(w, _)| &self.works[w])
    }
}

/// Pick the next work, or `None` for an empty pool. Deterministic for a
/// given pool, context, config and RNG state.
#[must_use]
pub fn pick_next<'p>(
    pool: &'p WorkPool,
    ctx: &PickContext<'_>,
    config: &DjConfig,
    rng: &mut Rng,
) -> Option<PlannedWork<'p>> {
    if pool.is_empty() {
        return None;
    }
    let recency = Recency::scan(pool, ctx.history, config).heard_elsewhere(pool, ctx.elsewhere);
    let steer = ctx.steer.filter(|s| s.constraints.is_active(ctx.now));
    let unavailable: HashSet<&str> = ctx
        .unavailable
        .iter()
        .filter(|track| ctx.now.is_none_or(|now| now < track.retry_at))
        .map(|track| track.source_uri.as_str())
        .collect();
    let (allowed, avoids_relaxed) = pool.allowed(steer, &unavailable);
    let (admitted, relaxed) = match steer {
        Some(s) => admit_among(
            &pool.works,
            &pool.haystacks,
            &allowed,
            &s.constraints,
            config.min_steered_works,
        ),
        None => (allowed, Vec::new()),
    };
    if admitted.is_empty() {
        // Preferences or strict steering can leave no permitted work.
        return None;
    }
    let allow_long =
        config.allow_long_works || steer.is_some_and(|s| s.constraints.allow_long_works);
    let target = energy_target(pool, ctx);
    let eligible = eligible(pool, admitted, allow_long, &recency, ctx, config);
    let aim = target.map(|energy| Aim::over(pool, &eligible.works, energy));
    let scoring = Scoring {
        pool,
        recency: &recency,
        aim,
        config,
        feedback: ctx.feedback,
        composers: &eligible.composers,
    };
    let weights: Vec<u64> = eligible
        .works
        .iter()
        .map(|&w| scoring.weight(w, None))
        .collect();
    let lottery = RecordingLottery::new(pool, &eligible.works, &weights);
    let (chosen, recordings) = lottery.draw(&weights, rng);
    let chosen = eligible.works[chosen];

    let mut factors = Vec::new();
    scoring.weight(chosen, Some(&mut factors));
    let work = &pool.works[chosen];
    if eligible.rotation {
        factors.push((Factor::Rotation, 1000));
    }
    if avoids_relaxed {
        factors.push((Factor::Avoided, 1000));
    }
    if is_long(work, config) {
        factors.push((Factor::LongWork, 1000));
    }
    let mut summary = summarize(
        work,
        &recency,
        ctx,
        Target {
            energy: target,
            preferred: ctx.energy_target.is_none() && pool.preferences.energy.is_some(),
        },
        steer,
        &factors,
        &relaxed,
    );
    if recordings > 1 {
        use std::fmt::Write as _;
        let _ = write!(summary, "; one of {recordings} eligible recordings");
    }
    Some(PlannedWork {
        work,
        movements: &work.movements,
        reason: PickReason {
            factors,
            relaxed,
            summary,
        },
    })
}

/// The energy [`pick_next`] aims for under `ctx`: an explicit target, else
/// the owner's preferred energy, else the time of day's, with an active
/// mood's bias on top.
#[must_use]
pub fn energy_target(pool: &WorkPool, ctx: &PickContext<'_>) -> Option<u8> {
    let base = ctx
        .energy_target
        .or(pool.preferences.energy)
        .or_else(|| ctx.local_hour.map(energy_target_for_hour));
    match ctx.steer.filter(|s| s.constraints.is_active(ctx.now)) {
        Some(s) => s.constraints.biased_target(base),
        None => base,
    }
}

/// Plan `count` works ahead (to keep a queue fed); each pick sees the earlier
/// ones as just played.
#[must_use]
pub fn plan<'p>(
    pool: &'p WorkPool,
    ctx: &PickContext<'_>,
    config: &DjConfig,
    count: usize,
    rng: &mut Rng,
) -> Vec<PlannedWork<'p>> {
    let mut history = ctx.history.to_vec();
    let mut planned = Vec::with_capacity(count);
    for _ in 0..count {
        let step = PickContext {
            history: &history,
            ..*ctx
        };
        let Some(next) = pick_next(pool, &step, config, rng) else {
            break;
        };
        history.extend(next.movements.iter().map(|m| PlayRecord {
            source_uri: m.track.source_uri.clone(),
            played_at: ctx.now,
        }));
        planned.push(next);
    }
    planned
}

/// What the recent history says about each work and grouping key, counted in
/// work plays (0 = the work heard last).
#[derive(Default)]
struct Recency<'p> {
    // A different recording or reissue is still the same work for repeat
    // avoidance. Recording indices below only count consecutive movements.
    work_ago: HashMap<&'p str, usize>,
    work_at: HashMap<&'p str, i64>,
    /// When each work was last heard in another room
    /// ([`PickContext::elsewhere`]).
    elsewhere_at: HashMap<&'p str, i64>,
    composer_ago: HashMap<&'p str, usize>,
    composer_at: HashMap<&'p str, i64>,
    album_ago: HashMap<&'p str, usize>,
    /// Period of the latest work plays and how many in a row share it.
    period_run: Option<(Period, usize)>,
    /// Periods of the last `period_memory` work plays.
    recent_periods: Vec<Period>,
    /// Genre ([`Work::genre`]) of the latest work plays and how many in a
    /// row share it.
    genre_run: Option<(Option<&'p str>, usize)>,
    /// Genres of the last `period_memory` work plays.
    recent_genres: Vec<Option<&'p str>>,
    /// Energy of the previous work, if it was a pool work whose energy is
    /// known.
    last_energy: Option<u8>,
}

impl<'p> Recency<'p> {
    fn scan(pool: &'p WorkPool, history: &[PlayRecord], config: &DjConfig) -> Self {
        let mut seen = Self::default();
        let mut ago = 0;
        // The recording and movement of the newer row (`Some(None)`: a
        // non-pool track). Only forward movement through one recording is
        // one work play; repeating a song or restarting a work counts again.
        let mut current: Option<Option<(usize, usize)>> = None;
        let mut run_open = true;
        let mut genre_run_open = true;
        let latest_first = history.iter().rev().take(config.history_horizon);
        for (row, play) in latest_first.enumerate() {
            let hit = pool.by_track.get(play.source_uri.as_str()).copied();
            let work = hit.map(|(w, _)| w);
            // History is scanned backwards: an earlier movement belongs to
            // the newer row's play only if its position is strictly smaller.
            // Forward skips stay within the work, but repeats and backwards
            // seeks cannot keep an older artist in cooldown indefinitely.
            let new_play = match current {
                None => true,
                Some(Some((newer_work, newer_movement))) => {
                    hit.is_none_or(|(w, m)| w != newer_work || m >= newer_movement)
                }
                Some(None) => true,
            };
            if new_play && current.is_some() {
                ago += 1;
            }
            current = Some(hit);
            if row == 0 {
                seen.last_energy = work
                    .map(|w| &pool.works[w])
                    .filter(|w| w.energy_basis() != EnergyBasis::Unknown)
                    .map(Work::energy);
            }
            let Some(w) = work else {
                continue;
            };
            let entry = &pool.works[w];
            let composer = entry.composer_key();
            for recording in pool.recordings_with(&play.source_uri) {
                seen.work_ago.entry(&recording.work_key).or_insert(ago);
                if let Some(at) = play.played_at {
                    seen.work_at.entry(&recording.work_key).or_insert(at);
                }
            }
            seen.composer_ago.entry(composer).or_insert(ago);
            if !entry.album_key.is_empty() {
                seen.album_ago
                    .entry(entry.album_key.as_str())
                    .or_insert(ago);
            }
            if let Some(at) = play.played_at {
                seen.composer_at.entry(composer).or_insert(at);
            }
            if !new_play {
                continue;
            }
            if seen.recent_periods.len() < config.period_memory {
                seen.recent_periods.push(entry.period);
                seen.recent_genres.push(entry.genre());
            }
            if genre_run_open {
                seen.genre_run = match seen.genre_run {
                    None => Some((entry.genre(), 1)),
                    Some((genre, run)) if genre == entry.genre() => Some((genre, run + 1)),
                    other => {
                        genre_run_open = false;
                        other
                    }
                };
            }
            if run_open {
                seen.period_run = match seen.period_run {
                    None => Some((entry.period, 1)),
                    Some((period, run)) if period == entry.period => Some((period, run + 1)),
                    other => {
                        run_open = false;
                        other
                    }
                };
            }
        }
        seen
    }

    /// Add when each pool work was last heard in another room.
    fn heard_elsewhere(mut self, pool: &'p WorkPool, elsewhere: &[PlayRecord]) -> Self {
        for play in elsewhere {
            let Some(at) = play.played_at else {
                continue;
            };
            for work in pool.recordings_with(&play.source_uri) {
                let latest = self
                    .elsewhere_at
                    .entry(&work.work_key)
                    .or_insert(at);
                *latest = (*latest).max(at);
            }
        }
        self
    }
}

struct Eligible<'p> {
    works: Vec<usize>,
    /// Count before recency/rotation, so ordinary play does not change an
    /// artist's catalogue share. Unplayable or excluded music cannot dilute it.
    composers: HashMap<&'p str, usize>,
    /// Chosen from the stalest slice because the cooldown left too few.
    rotation: bool,
}

fn is_long(work: &Work, config: &DjConfig) -> bool {
    u64::from(work.total_secs) > u64::from(config.max_work_minutes) * 60
}

/// Works eligible for this pick, among those the steering `admitted`: the
/// ones within the length limit (all of them if none are, so a library of
/// operas still plays), out of cooldown — or, when that leaves fewer than a
/// tenth of them, the least-recently-played quarter, so a small pool rotates
/// rather than repeats.
fn eligible<'p>(
    pool: &'p WorkPool,
    admitted: Vec<usize>,
    allow_long: bool,
    recency: &Recency<'_>,
    ctx: &PickContext<'_>,
    config: &DjConfig,
) -> Eligible<'p> {
    let mut allowed: Vec<usize> = admitted
        .iter()
        .copied()
        .filter(|&w| allow_long || !is_long(&pool.works[w], config))
        .collect();
    if allowed.is_empty() {
        allowed = admitted;
    }
    // Twice-disliked works sit out — unless the owner's preferences favor
    // them, or that would leave nothing.
    if let Some(model) = ctx.feedback {
        let kept: Vec<usize> = allowed
            .iter()
            .copied()
            .filter(|&w| pool.verdicts[w].shields_feedback() || !model.excludes(&pool.works[w]))
            .collect();
        if !kept.is_empty() {
            allowed = kept;
        }
    }
    let composers = composer_counts(pool, &allowed);
    let lately = |at: Option<&i64>| {
        at.is_some_and(|&at| {
            ctx.now
                .is_some_and(|now| now.saturating_sub(at) < config.work_cooldown_secs)
        })
    };
    let key = |w: &usize| pool.works[*w].work_key.as_str();
    let elsewhere = |w: &usize| lately(recency.elsewhere_at.get(key(w)));
    let cooling = |w: &usize| {
        recency
            .work_ago
            .get(key(w))
            .is_some_and(|&ago| ago < config.work_cooldown_plays)
            || lately(recency.work_at.get(key(w)))
            || elsewhere(w)
    };
    let distinct = |works: &[usize]| works.iter().map(key).collect::<HashSet<_>>().len();
    let distinct_allowed = distinct(&allowed);
    let fresh: Vec<usize> = allowed.iter().copied().filter(|w| !cooling(w)).collect();
    let mut eligible = if distinct(&fresh) >= (distinct_allowed / 10).max(1) {
        Eligible {
            works: fresh,
            composers,
            rotation: false,
        }
    } else {
        let quarter = (distinct_allowed / 4).max(1);
        // Rank by the latest observation anywhere: another room's current
        // selection cannot count as "never played here". Expired external
        // plays stop influencing this room. With untimed local history only
        // its sequence is comparable; defer known external plays as before.
        let timed = ctx
            .history
            .iter()
            .rev()
            .take(config.history_horizon)
            .all(|play| play.played_at.is_some());
        allowed.sort_by_cached_key(|w| {
            let key = key(w);
            let away = recency.elsewhere_at.get(key).filter(|at| lately(Some(at)));
            let ago = Reverse(recency.work_ago.get(key).copied().unwrap_or(usize::MAX));
            let latest = if timed {
                recency.work_at.get(key).max(away)
            } else {
                away
            };
            // When times tie, a claim in another room goes last. Equal
            // local timestamps (including planned works) retain play order.
            (latest.copied(), away.is_some() && away == latest, ago)
        });
        // Choose the stalest distinct works, retaining every permitted recording
        // of each. Many editions must neither force an early repeat nor crowd
        // other works out of the rotation window.
        let mut rotating = HashSet::new();
        allowed.retain(|w| {
            rotating.contains(key(w)) || (rotating.len() < quarter && rotating.insert(key(w)))
        });
        Eligible {
            works: allowed,
            composers,
            rotation: true,
        }
    };
    // Space artists within the eligible music. Filtering earlier can leave
    // only a recently heard work from a scarce artist, forcing a repeat while
    // fresh or older works from a prolific artist are still waiting.
    if config.artist_cooldown_works > 0 {
        let spaced: Vec<usize> = eligible
            .works
            .iter()
            .copied()
            .filter(|&w| {
                recency
                    .composer_ago
                    .get(pool.works[w].composer_key())
                    .is_none_or(|&ago| ago >= config.artist_cooldown_works)
            })
            .collect();
        if !spaced.is_empty() {
            eligible.works = spaced;
        }
    }
    eligible
}

const SCALE: u64 = 1_000_000_000;

/// The account rung, the lowest of the precedence ladder: a liked work's
/// boost times its taste weight never weighs more than this (per mille), so
/// learned feedback and the preferences above outweigh it.
pub const ACCOUNT_MAX_PM: u64 = 1250;
/// A liked work's weight (per mille): the default
/// [`DjConfig::liked_boost_pm`].
pub const LIKED_PM: u64 = 1100;

// The ladder holds by construction: a favor weighs at least the most that
// feedback and the account together give a work it doesn't favor.
const _: () = assert!(
    crate::prefs::FAVOR_PM * 1000 >= crate::feedback::MAX_PM * ACCOUNT_MAX_PM,
    "a favor must outweigh the most feedback and account taste together"
);

/// Shared inputs for one selection's recording scores.
struct Scoring<'a, 'p> {
    pool: &'p WorkPool,
    recency: &'a Recency<'p>,
    aim: Option<Aim>,
    config: &'a DjConfig,
    feedback: Option<&'a FeedbackModel>,
    composers: &'a HashMap<&'p str, usize>,
}

impl Scoring<'_, '_> {
    /// A recording's score; with `factors`, also record every non-neutral factor.
    fn weight(&self, w: usize, mut factors: Option<&mut Vec<(Factor, i32)>>) -> u64 {
        let Self {
            pool,
            recency,
            aim,
            config,
            feedback,
            composers,
        } = *self;
        let work = &pool.works[w];
        let mut weight = SCALE;
        let mut apply = |factor: Factor, per_mille: u64| {
            if per_mille != 1000 {
                weight = weight.saturating_mul(per_mille) / 1000;
                if let Some(factors) = factors.as_mut() {
                    factors.push((factor, i32::try_from(per_mille).unwrap_or(i32::MAX)));
                }
            }
        };
        let composer = work.composer_key();
        // 1/√(distinct permitted works): recordings share one work's vote below.
        let works = as_u64(composers.get(composer).copied().unwrap_or(1).max(1));
        // A song's composer key is its lead artist: name the factors so.
        let (balance, spacing) = if work.is_classical() {
            (Factor::ComposerBalance, Factor::ComposerSpacing)
        } else {
            (Factor::ArtistBalance, Factor::ArtistSpacing)
        };
        apply(balance, 1_000_000 / (works * 1_000_000).isqrt());
        apply(
            spacing,
            spacing_pm(
                recency.composer_ago.get(composer).copied(),
                config.composer_spacing,
            ),
        );
        apply(
            Factor::AlbumSpacing,
            spacing_pm(
                recency.album_ago.get(work.album_key.as_str()).copied(),
                config.album_spacing,
            ),
        );
        if let Some(&ago) = recency.work_ago.get(work.work_key.as_str()) {
            apply(
                Factor::Recency,
                staleness_pm(ago, config.work_cooldown_plays),
            );
        }
        let (period_factor, period) = period_pm(work.period, recency);
        apply(period_factor, period);
        if pool.mixed_genres {
            let (genre_factor, genre) = genre_pm(work.genre(), recency);
            apply(genre_factor, genre);
        }
        if let Some(aim) = aim {
            apply(
                Factor::EnergyFit,
                known_fit(work, aim.energy).unwrap_or(aim.unknown_pm),
            );
        }
        if let Some(last) = recency.last_energy
            && work.energy_basis() != EnergyBasis::Unknown
        {
            apply(Factor::EnergyJump, energy_jump_pm(work.energy(), last));
        }
        let (liked, taste) = account_pm(work, config);
        apply(Factor::Liked, liked);
        apply(Factor::Taste, taste);
        if work.completeness != Completeness::Complete {
            apply(Factor::Incomplete, config.incomplete_pm);
        }
        // Preferences outrank feedback: a favored or pinned work's feedback can
        // lift it further but never below neutral.
        let verdict = pool.verdicts[w];
        apply(Factor::Preference, verdict.weight_pm());
        if let Some(model) = feedback {
            let pm = model.multiplier_pm(work);
            let pm = if verdict.shields_feedback() {
                pm.max(1000)
            } else {
                pm
            };
            apply(Factor::Feedback, pm);
        }
        weight
    }
}

/// The account's signals for `work`, per mille: its like boost and its
/// taste weight, at most [`ACCOUNT_MAX_PM`] together, whatever the config
/// or a cache an older sync wrote says.
fn account_pm(work: &Work, config: &DjConfig) -> (u64, u64) {
    let liked = if work.is_liked() {
        config.liked_boost_pm.min(ACCOUNT_MAX_PM)
    } else {
        1000
    };
    let taste = u64::from(work.taste_pm()).min(ACCOUNT_MAX_PM * 1000 / liked.max(1));
    (liked, taste)
}

/// A key heard `ago` work plays back keeps ((ago+1)/(spacing+1))² of its
/// weight until it is `spacing` plays old: at the default composer spacing of
/// 4 the previous work's composer keeps 4%, one heard three works back 64%.
fn spacing_pm(ago: Option<usize>, spacing: usize) -> u64 {
    match ago {
        Some(ago) if ago < spacing => {
            let (num, den) = (as_u64(ago + 1), as_u64(spacing + 1));
            (num * num * 1000 / (den * den)).max(1)
        }
        _ => 1000,
    }
}

/// Damp a period already on a run; favor one absent from the last few works.
/// Unknown periods are neutral.
fn period_pm(period: Period, recency: &Recency<'_>) -> (Factor, u64) {
    if period == Period::Unknown {
        return (Factor::PeriodRun, 1000);
    }
    match recency.period_run {
        Some((p, run)) if p == period => (
            Factor::PeriodRun,
            match run {
                1 => 550,
                2 => 250,
                _ => 100,
            },
        ),
        _ if !recency.recent_periods.is_empty() && !recency.recent_periods.contains(&period) => {
            (Factor::PeriodAbsent, 1400)
        }
        _ => (Factor::PeriodRun, 1000),
    }
}

/// Damp a genre already on a run; favor one absent from the last few works.
/// Milder than the period balance (a genre is a broad family); an untagged
/// song is neutral.
fn genre_pm(genre: Option<&str>, recency: &Recency<'_>) -> (Factor, u64) {
    let Some(genre) = genre else {
        return (Factor::GenreRun, 1000);
    };
    match recency.genre_run {
        Some((Some(g), run)) if g == genre => (
            Factor::GenreRun,
            match run {
                1 => 700,
                2 => 400,
                _ => 200,
            },
        ),
        _ if !recency.recent_genres.is_empty() && !recency.recent_genres.contains(&Some(genre)) => {
            (Factor::GenreAbsent, 1300)
        }
        _ => (Factor::GenreRun, 1000),
    }
}

/// What the energy fit aims for: the target, and the fit of a work whose
/// energy is unknown.
#[derive(Clone, Copy)]
struct Aim {
    energy: u8,
    /// The mean fit of distinct works whose energy is known, averaging their
    /// eligible recordings first. A work with unknown energy fits as well as
    /// other music on average, without extra editions biasing that estimate.
    unknown_pm: u64,
}

impl Aim {
    /// Aim at `energy` among `candidates`.
    fn over(pool: &WorkPool, candidates: &[usize], energy: u8) -> Self {
        let mut fits: HashMap<&str, (u64, u64)> = HashMap::new();
        for &w in candidates {
            let work = &pool.works[w];
            if let Some(fit) = known_fit(work, energy) {
                let (total, count) = fits.entry(&work.work_key).or_default();
                *total += fit;
                *count += 1;
            }
        }
        let unknown_pm = match as_u64(fits.len()) {
            0 => 1000,
            n => {
                fits.values()
                    .map(|(total, count)| total / count)
                    .sum::<u64>()
                    / n
            }
        };
        Self { energy, unknown_pm }
    }
}

/// How well `work`'s energy fits `target`, per mille, by what it rests on;
/// `None` when nothing says.
fn known_fit(work: &Work, target: u8) -> Option<u64> {
    match work.energy_basis() {
        EnergyBasis::Marking => Some(energy_fit_pm(work.energy(), target)),
        EnergyBasis::Genre => Some(rough_energy_fit_pm(work.energy(), target)),
        EnergyBasis::Unknown => None,
    }
}

/// Closeness of a marked energy to the target: 1000 on target, 810 at ±10,
/// 360 at ±20, and the floor of 30 from ±30 out, so nothing is ever
/// impossible. Steep on purpose: most works sit mid-range, and a gentler
/// curve lets the spacing factors wash out the time of day (a late-night set
/// drifting to 35 against a target of 25).
fn energy_fit_pm(energy: u8, target: u8) -> u64 {
    let d = u64::from(energy.abs_diff(target));
    let near = 1000u64.saturating_sub(d * d);
    (near * near / 1000).max(30)
}

/// How far either side of the target a genre's guess counts as on it.
const ROUGH_ENERGY_BAND: u8 = 10;

/// Closeness of a genre's guess to the target: 1000 within
/// ±[`ROUGH_ENERGY_BAND`], then a smooth falloff (500 twelve further out, 200
/// at twenty-four) to a floor of 100. A genre speaks for a whole artist and
/// is good to ±15 at best; the steep marking curve sorted artists, not songs
/// (at 23:00 it left a pop artist 4% of a folk one's weight, and a night set
/// to the library's few calm artists).
fn rough_energy_fit_pm(energy: u8, target: u8) -> u64 {
    let out = u64::from(energy.abs_diff(target).saturating_sub(ROUGH_ENERGY_BAND));
    (144_000 / (144 + out * out)).max(100)
}

/// Penalize jarring jumps between consecutive works (a fiery Allegro
/// opening straight after a Nocturne); steps up to 35 are free.
fn energy_jump_pm(energy: u8, last: u8) -> u64 {
    let jump = u64::from(energy.abs_diff(last));
    if jump <= 35 {
        1000
    } else {
        1000u64.saturating_sub((jump - 35) * 30).max(150)
    }
}

/// Works heard before stay de-weighted after their cooldown: 50% at zero
/// plays ago, recovering linearly to full weight at three cooldowns.
fn staleness_pm(ago: usize, cooldown: usize) -> u64 {
    if cooldown == 0 {
        return 1000;
    }
    (500 + 500 * as_u64(ago) / (3 * as_u64(cooldown))).min(1000)
}

fn draw(weights: &[u64], rng: &mut Rng) -> usize {
    let total = weights.iter().fold(0u64, |acc, &w| acc.saturating_add(w));
    if total == 0 {
        return rng.below(weights.len());
    }
    let mut r = rng.below_u64(total);
    for (i, &w) in weights.iter().enumerate() {
        if r < w {
            return i;
        }
        r -= w;
    }
    weights.len() - 1
}

/// The energy a pick aimed for, and whether it is the owner's preferred
/// energy (rather than the time of day's).
#[derive(Clone, Copy)]
struct Target {
    energy: Option<u8>,
    preferred: bool,
}

/// The readable line of a [`PickReason`]: who and when, then whatever else
/// shaped the pick, in a fixed order.
fn summarize(
    work: &Work,
    recency: &Recency<'_>,
    ctx: &PickContext<'_>,
    target: Target,
    steer: Option<&Steer>,
    factors: &[(Factor, i32)],
    relaxed: &[Relaxation],
) -> String {
    let has = |factor: Factor| factors.iter().any(|&(f, _)| f == factor);
    // "Brahms", but "Miles Davis" and "The Beatles" in full.
    let who = if work.movements.first().is_some_and(|m| m.known_composer) {
        surname(&work.composer)
    } else {
        work.composer.as_str()
    };
    let key = work.composer_key();
    let mut parts = vec![match (
        recency.composer_ago.get(key),
        recency.composer_at.get(key),
        ctx.now,
    ) {
        (None, _, _) => format!("{who} not heard recently"),
        (Some(_), Some(&at), Some(now)) => heard(who, now.saturating_sub(at)),
        (Some(0), _, _) => format!("more {who}"),
        (Some(&ago), _, _) => format!("{who} last heard {ago} works ago"),
    }];
    if has(Factor::PeriodAbsent) {
        parts.push(format!("balancing toward {}", work.period.label()));
    } else if has(Factor::GenreAbsent)
        && let Some(genre) = work.genre()
    {
        parts.push(format!("balancing toward {genre}"));
    }
    if let Some(energy) = target.energy {
        let mood = match energy {
            0..=30 => "calm",
            31..=45 => "gentle",
            46..=55 => "steady",
            _ => "lively",
        };
        parts.push(match (ctx.energy_target, ctx.local_hour) {
            _ if target.preferred => format!("{mood} energy, as you prefer"),
            (None, Some(hour)) => format!("{mood} {} target", part_of_day(hour)),
            _ => format!("{mood} energy requested"),
        });
    }
    match steer {
        Some(Steer {
            mood: Some(mood), ..
        }) => parts.push(format!("{mood} mood")),
        Some(s) if s.constraints.energy_bias < 0 => parts.push("steered calmer".to_owned()),
        Some(s) if s.constraints.energy_bias > 0 => parts.push("steered brighter".to_owned()),
        _ => {}
    }
    if let Some(&(_, pm)) = factors.iter().find(|(f, _)| *f == Factor::Preference) {
        parts.push(
            if pm >= 3000 {
                "pinned in your preferences"
            } else {
                "favored in your preferences"
            }
            .to_owned(),
        );
    }
    if let Some(&(_, pm)) = factors.iter().find(|(f, _)| *f == Factor::Feedback) {
        let note = if pm > 1000 {
            "favored by your feedback"
        } else {
            "played less after your feedback"
        };
        parts.push(note.to_owned());
    }
    for (factor, note) in [
        (Factor::Liked, "from your liked tracks"),
        (Factor::Taste, "in your Spotify listening"),
        (
            Factor::Incomplete,
            "only some movements are in your library",
        ),
        (
            Factor::Rotation,
            "rotating through the least recently played",
        ),
        (Factor::LongWork, "a long work, allowed this time"),
        (
            Factor::Avoided,
            "everything else left is avoided in your preferences",
        ),
    ] {
        if has(factor) {
            parts.push(note.to_owned());
        }
    }
    if let Some((last, rest)) = relaxed.split_last() {
        let names = if rest.is_empty() {
            last.label().to_owned()
        } else {
            let rest: Vec<&str> = rest.iter().map(|r| r.label()).collect();
            format!("{} and {}", rest.join(", "), last.label())
        };
        let noun = if rest.is_empty() { "filter" } else { "filters" };
        parts.push(format!(
            "relaxed the {names} {noun} (too few matching works)"
        ));
    }
    parts.join("; ")
}

fn heard(who: &str, secs: i64) -> String {
    let hours = secs / 3600;
    if hours >= 48 {
        format!("{who} not heard in {} days", hours / 24)
    } else if hours >= 2 {
        format!("{who} not heard in {hours} hours")
    } else {
        format!("{who} heard {} minutes ago", secs / 60)
    }
}

fn part_of_day(hour: u8) -> &'static str {
    match hour % 24 {
        0..=4 => "late-night",
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=20 => "evening",
        _ => "late-evening",
    }
}

/// "Johannes Brahms" → "Brahms"; "Johann Strauss II" → "Strauss".
fn surname(name: &str) -> &str {
    let mut words = name.split_whitespace().rev();
    let last = words.next().unwrap_or(name);
    if matches!(last, "II" | "III" | "Jr" | "Jr." | "Sr" | "Sr.") {
        words.next().unwrap_or(last)
    } else {
        last
    }
}

#[cfg(test)]
mod ladder_tests;

#[cfg(test)]
mod recording_tests;

#[cfg(test)]
mod strict_avoids_tests;

/// Direct factor/precedence tests score an unfiltered catalogue. Production
/// uses the distinct counts after admission, passed through `Scoring` above.
#[cfg(test)]
fn weigh(
    pool: &WorkPool,
    w: usize,
    recency: &Recency<'_>,
    aim: Option<Aim>,
    config: &DjConfig,
    feedback: Option<&FeedbackModel>,
    factors: Option<&mut Vec<(Factor, i32)>>,
) -> u64 {
    let composers = composer_counts(pool, &(0..pool.len()).collect::<Vec<_>>());
    Scoring {
        pool,
        recency,
        aim,
        config,
        feedback,
        composers: &composers,
    }
    .weight(w, factors)
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::time::Instant;

    use super::*;
    use crate::library::{LibraryItem, Origin};
    use crate::test_shelf::*;
    use crate::works::movement_number;

    #[test]
    fn rng_is_reproducible_bounded_and_seed_sensitive() {
        let draws = |seed| {
            let mut rng = Rng::new(seed);
            (0..64).map(|_| rng.below(10)).collect::<Vec<_>>()
        };
        assert_eq!(draws(7), draws(7));
        assert_ne!(draws(7), draws(8));
        assert!(draws(0).iter().all(|&d| d < 10), "seed 0 is valid too");
        let mut rng = Rng::new(3);
        let mut hist = [0usize; 4];
        for _ in 0..40_000 {
            hist[rng.below(4)] += 1;
        }
        assert!(
            hist.iter().all(|&h| (9_000..11_000).contains(&h)),
            "{hist:?}"
        );
    }

    #[test]
    fn a_library_without_classical_music_plays_spread_across_artists() {
        let pool = works_of(&song_items());
        assert_eq!(pool.len(), 26, "every song, the explicit one flagged");
        let artists: HashSet<&str> = pool.works().iter().map(Work::composer_key).collect();
        assert_eq!(artists.len(), 6);
        let config = DjConfig::default();
        for seed in 1..=6 {
            let picks = simulate(&pool, &config, seed, 60, Some(20));
            let log = || transcript(seed, &pool, &picks);
            assert_eq!(picks.len(), 60, "{}", log());
            let heard: HashSet<&str> = picks.iter().map(|p| p.work.composer_key()).collect();
            assert_eq!(heard, artists, "{}", log());
            let repeats = picks
                .windows(2)
                .filter(|pair| pair[0].work.composer_key() == pair[1].work.composer_key())
                .count();
            assert!(repeats <= 4, "{repeats} artists back to back\n{}", log());
            for p in &picks {
                assert_eq!(p.movements.len(), 1, "{}", log());
                // Named in full: "Nina Marsh Quartet", not "Quartet".
                assert!(
                    p.reason.summary.starts_with(&p.work.composer),
                    "{}",
                    p.reason.summary
                );
            }
        }
    }

    #[test]
    fn a_mixed_library_plays_songs_and_whole_classical_works() {
        let pool = works_of(&mixed_items());
        let picks = simulate(&pool, &DjConfig::default(), 3, 40, Some(10));
        let log = || transcript(3, &pool, &picks);
        let (classical, songs): (Vec<_>, Vec<_>) =
            picks.iter().partition(|p| p.movements[0].classical);
        assert!(!classical.is_empty() && !songs.is_empty(), "{}", log());
        for p in classical {
            assert_eq!(p.movements, p.work.movements.as_slice());
            let surname = p.work.composer.rsplit(' ').next().unwrap();
            assert!(
                p.reason.summary.starts_with(surname),
                "{}",
                p.reason.summary
            );
        }
        assert!(
            picks
                .iter()
                .any(|p| p.work.composer == "Ludwig van Beethoven" && p.movements.len() == 4),
            "{}",
            log()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one long run, checked several ways
    fn a_long_mixed_run_spaces_artists_spreads_genres_and_says_why() {
        let pool = works_of(&mixed_items());
        let config = DjConfig::default();
        let window = config.artist_cooldown_works;
        let work_first = DjConfig {
            artist_cooldown_works: 0,
            ..config.clone()
        };
        let genre_shares = |picks: &[PlannedWork<'_>]| {
            let mut shares: BTreeMap<String, usize> = BTreeMap::new();
            for p in picks {
                *shares
                    .entry(p.work.genre().unwrap_or("none").to_owned())
                    .or_default() += 1;
            }
            shares
        };
        // How often two independent draws from the pool share a genre, per
        // mille.
        let mut sizes: BTreeMap<&str, usize> = BTreeMap::new();
        for work in pool.works() {
            *sizes.entry(work.genre().unwrap_or("none")).or_default() += 1;
        }
        let n = pool.len();
        let independent_pm: usize = sizes.values().map(|&k| k * k * 1000 / (n * n)).sum();
        let mut plain: BTreeMap<String, usize> = BTreeMap::new();
        for seed in 1..=3 {
            let picks = simulate(&pool, &config, seed, 300, Some(14));
            let log = || transcript(seed, &pool, &picks);
            // An unheard tail can contain only recently heard artists or one
            // genre. Space them whenever compatible alternatives remain,
            // without admitting a work the cooldown or rotation passed over.
            let (admitted, _) = pool.allowed(None, &HashSet::new());
            let mut history = Vec::new();
            let mut now = MIDNIGHT;
            let mut genre_run = 0;
            let mut forced_genre_steps = 0;
            for (i, p) in picks.iter().enumerate() {
                let ctx = PickContext {
                    history: &history,
                    now: Some(now),
                    ..PickContext::default()
                };
                let recency = Recency::scan(&pool, &history, &config);
                let candidates = eligible(
                    &pool,
                    admitted.clone(),
                    config.allow_long_works,
                    &recency,
                    &ctx,
                    &work_first,
                );
                let choices: Vec<&Work> =
                    candidates.works.iter().map(|&w| &pool.works[w]).collect();
                assert!(
                    choices.iter().any(|&work| std::ptr::eq(work, p.work)),
                    "artist spacing bypassed work eligibility at pick {i}\n{}",
                    log()
                );
                let recent = &picks[i.saturating_sub(window)..i];
                let artist_is_fresh = |work: &Work| {
                    recent
                        .iter()
                        .all(|past| past.work.composer_key() != work.composer_key())
                };
                let spaced: Vec<&Work> = choices
                    .iter()
                    .copied()
                    .filter(|work| artist_is_fresh(work))
                    .collect();
                let compatible = if spaced.is_empty() {
                    &choices
                } else {
                    assert!(artist_is_fresh(p.work), "pick {i}\n{}", log());
                    &spaced
                };
                genre_run = if i > 0 && picks[i - 1].work.genre() == p.work.genre() {
                    genre_run + 1
                } else {
                    1
                };
                let another_genre = compatible.iter().any(|work| work.genre() != p.work.genre());
                if genre_run > 1 && !another_genre {
                    forced_genre_steps += 1;
                }
                if genre_run > 5 {
                    assert!(
                        !another_genre,
                        "a different genre could break the run at pick {i}\n{}",
                        log()
                    );
                }
                for movement in p.movements {
                    history.push(PlayRecord::at(movement.track.source_uri.clone(), now));
                    now += i64::from(movement.track.duration_secs.unwrap());
                }
            }
            // When a different genre is eligible, repeats stay well under two
            // thirds as frequent as independent draws. Forced same-genre steps
            // in an unheard tail provide no choice, so exclude them from both
            // the repeats and the opportunities to alternate.
            let same = picks
                .windows(2)
                .filter(|pair| pair[0].work.genre() == pair[1].work.genre())
                .count();
            let comparison_steps = picks.len() - 1 - forced_genre_steps;
            assert!(
                comparison_steps > 0
                    && (same - forced_genre_steps) * 1000 * 3
                        < independent_pm * comparison_steps * 2,
                "{same} same-genre steps ({forced_genre_steps} forced); {comparison_steps} comparisons with a genre choice\n{}",
                log()
            );
            // Reasons name the artist factors for songs and the genre balance.
            assert!(picks.iter().any(|p| p.reason.has(Factor::ArtistSpacing)));
            assert!(picks.iter().any(|p| p.reason.has(Factor::ArtistBalance)));
            assert!(picks.iter().any(|p| p.reason.has(Factor::GenreRun)));
            assert!(
                picks
                    .iter()
                    .any(|p| p.reason.summary.contains("balancing toward jazz")),
                "{}",
                log()
            );
            for (genre, n) in genre_shares(&picks) {
                *plain.entry(genre).or_default() += n;
            }
        }
        // Every genre family of the library plays (its indie pop is pop).
        assert_eq!(
            plain.keys().map(String::as_str).collect::<Vec<_>>(),
            ["classical", "hip hop", "jazz", "pop", "soundtrack"]
        );
        // Taste weights steer the spread: favoring jazz raises its share, and
        // the reason says so. The lift is moderate by design: the artist
        // window and spacing still cap any one genre (jazz here is two
        // artists), and with the default 40-play cooldown the library's seven
        // jazz works already play about as often as anti-repeat allows, so a
        // short cooldown lets the weights show.
        let favoring = Preferences {
            favor: crate::prefs::Taste {
                genres: vec!["jazz".into()],
                ..crate::prefs::Taste::default()
            },
            ..Preferences::default()
        };
        let favored = works_of(&mixed_items()).with_preferences(favoring, &Moods::builtin());
        let loose = DjConfig {
            work_cooldown_plays: 8,
            work_cooldown_secs: 0,
            ..DjConfig::default()
        };
        let jazz = |pool: &WorkPool| {
            let mut n = 0;
            for seed in 1..=3 {
                let picks = simulate(pool, &loose, seed, 300, Some(14));
                n += genre_shares(&picks).get("jazz").copied().unwrap_or(0);
                if pool.preferences().favor.genres.is_empty() {
                    continue;
                }
                assert!(
                    picks
                        .iter()
                        .any(|p| p.reason.summary.contains("favored in your preferences"))
                );
            }
            n
        };
        let (leaning, alone) = (jazz(&favored), jazz(&pool));
        assert!(
            leaning * 20 > alone * 23,
            "jazz {leaning} favored vs {alone} plain"
        );
    }

    #[test]
    fn songs_follow_the_time_of_day_by_their_genres() {
        // Jazz and soundtrack sit calmer (44, 45) than pop and hip-hop (60,
        // 66): the first picks of a night lean to them, a morning's away. The
        // lean is moderate: three calm artists, and the artist window keeps
        // any one from playing twice in a row.
        let pool = works_of(&song_items());
        let config = DjConfig::default();
        let mean = |hour: u8| {
            let mut energies = Vec::new();
            for seed in 1..=8 {
                let picks = simulate(&pool, &config, seed, 6, Some(hour));
                energies.extend(picks.iter().map(|p| f64::from(p.work.energy())));
            }
            energies.iter().sum::<f64>() / energies.len() as f64
        };
        let (night, morning) = (mean(1), mean(10));
        assert!(
            night + 3.0 < morning,
            "night {night:.1} vs morning {morning:.1}"
        );
    }

    /// sp4f.3: a late-night set in a broad library reaches beyond its few
    /// calm artists. Each artist's even share of a fresh pick is 1/24; one is
    /// reachable when it gets at least half that. And no genre takes over
    /// three hours.
    #[test]
    fn a_night_set_reaches_most_of_a_broad_library() {
        let pool = works_of(&broad_song_items());
        let config = DjConfig::default();
        let recency = Recency::scan(&pool, &[], &config);
        let all: Vec<usize> = (0..pool.len()).collect();
        let aim = Some(Aim::over(&pool, &all, energy_target_for_hour(23)));
        let mut by_artist: BTreeMap<&str, u64> = BTreeMap::new();
        for (w, work) in pool.works().iter().enumerate() {
            *by_artist.entry(work.composer_key()).or_default() +=
                weigh(&pool, w, &recency, aim, &config, None, None);
        }
        let total: u64 = by_artist.values().sum();
        let artists = as_u64(by_artist.len());
        let reachable = by_artist
            .values()
            .filter(|&&weight| weight * artists * 2 >= total)
            .count();
        let shares: Vec<(&str, u64)> = by_artist
            .iter()
            .map(|(&artist, &weight)| (artist, weight * 1000 / total))
            .collect();
        eprintln!("23:00: {reachable} of {artists} artists reachable; shares per mille {shares:?}");
        assert!(
            reachable * 10 >= by_artist.len() * 4,
            "{reachable} of {artists} reachable: {shares:?}"
        );

        // Three hours from 23:00 (54 songs of 200 s): no genre over half.
        for seed in 1..=3 {
            let picks = simulate(&pool, &config, seed, 54, Some(23));
            let mut genres: BTreeMap<&str, usize> = BTreeMap::new();
            for p in &picks {
                *genres.entry(p.work.genre().unwrap_or("none")).or_default() += 1;
            }
            eprintln!("seed {seed}, 3 h from 23:00: {genres:?}");
            let top = genres.values().copied().max().unwrap_or(0);
            assert!(
                top * 2 <= picks.len(),
                "seed {seed}: {genres:?}\n{}",
                transcript(seed, &pool, &picks)
            );
        }
    }

    /// sp4f.3: a song nothing says the energy of fits as well as the
    /// other distinct works do on average (not as a mid-energy song, nor as a
    /// perfect fit); a genre's guess still follows the time of day.
    #[test]
    fn an_unknown_energy_fits_as_well_as_the_others_do() {
        let mut items = song_items();
        for item in &mut items {
            if item.artists[0] == "Juniper Vale" {
                item.genres.clear();
            }
        }
        let pool = works_of(&items);
        let config = DjConfig::default();
        let recency = Recency::scan(&pool, &[], &config);
        let all: Vec<usize> = (0..pool.len()).collect();
        let fit = |w: usize, hour: u8| {
            let aim = Some(Aim::over(&pool, &all, energy_target_for_hour(hour)));
            let mut factors = Vec::new();
            weigh(&pool, w, &recency, aim, &config, None, Some(&mut factors));
            factors
                .iter()
                .find(|(f, _)| *f == Factor::EnergyFit)
                .map_or(1000, |&(_, pm)| u64::try_from(pm).unwrap())
        };
        let by = |artist: &str| {
            pool.works()
                .iter()
                .position(|w| w.composer == artist)
                .expect("the artist's songs")
        };
        let (untagged, hip_hop) = (by("Juniper Vale"), by("MC Halcyon"));
        // Nor does it pay for the step from the last work: its energy is
        // not known.
        let after_hip_hop = [PlayRecord::new(
            pool.works()[hip_hop].movements[0].track.source_uri.clone(),
        )];
        let recency_after = Recency::scan(&pool, &after_hip_hop, &config);
        let mut factors = Vec::new();
        let aim = Some(Aim::over(&pool, &all, energy_target_for_hour(23)));
        weigh(
            &pool,
            untagged,
            &recency_after,
            aim,
            &config,
            None,
            Some(&mut factors),
        );
        assert!(
            factors.iter().all(|(f, _)| *f != Factor::EnergyJump),
            "{factors:?}"
        );
        for hour in [1, 10, 23] {
            let target = energy_target_for_hour(hour);
            // This fixture has 19 distinct known-energy songs. Harbor Lights
            // contributes one vote: its studio (pop) and acoustic takes' mean.
            // The rest are two pop, seven jazz, six hip-hop and three soundtrack
            // songs; the extra edition must not overweight its work's energy.
            let rough = |energy| rough_energy_fit_pm(energy, target);
            let harbor_lights = (rough(60) + rough(34)) / 2;
            let mean =
                (harbor_lights + 2 * rough(60) + 7 * rough(44) + 6 * rough(66) + 3 * rough(45))
                    / 19;
            assert_eq!(fit(untagged, hour), mean, "{hour}:00");
        }
        assert!(fit(hip_hop, 23) < fit(hip_hop, 10));
    }

    #[test]
    fn empty_pool_yields_nothing() {
        let pool = WorkPool::default();
        let (ctx, config) = (PickContext::default(), DjConfig::default());
        let mut rng = Rng::new(1);
        assert!(pick_next(&pool, &ctx, &config, &mut rng).is_none());
        assert_eq!(plan(&pool, &ctx, &config, 5, &mut rng).len(), 0);
    }

    #[test]
    fn shelf_groups_into_works() {
        let pool = works_of(&shelf_items(1));
        assert_eq!(pool.len(), 111);
        let tracks: usize = pool.works().iter().map(|w| w.movements.len()).sum();
        assert_eq!(tracks, 291);
        let cantata = pool.work_of("spotify:track:0-1-2").unwrap();
        assert_eq!(cantata.movements.len(), 4);
        assert_eq!(cantata.composer, "Johann Sebastian Bach");
    }

    #[test]
    fn long_run_plays_whole_works_with_spread() {
        // Three times the shelf: with 111 works, round-the-clock listening and
        // a 24 h cooldown force a near-cycle whose mix is the shelf's own, so
        // composer balance shows on a library the cooldown doesn't exhaust.
        let pool = works_of(&shelf_items(3));
        assert_eq!(pool.len(), 333);
        let config = DjConfig::default();
        let composer = |w: &Work| w.composer_key().to_owned();
        let bach = |p: &[&Work]| {
            p.iter()
                .filter(|w| w.composer == "Johann Sebastian Bach")
                .count() as f64
                / p.len() as f64
        };
        for seed in [42, 7, 2026] {
            let picks = simulate(&pool, &config, seed, 500, None);
            // Never split, always in order: the plan is the work's movements.
            for planned in &picks {
                assert!(std::ptr::eq(
                    planned.movements,
                    planned.work.movements.as_slice()
                ));
                let numerals: Vec<u32> = planned
                    .movements
                    .iter()
                    .filter_map(|m| m.movement.as_deref().and_then(movement_number))
                    .collect();
                assert!(numerals.windows(2).all(|p| p[0] < p[1]), "{numerals:?}");
            }
            let dj = works(&picks);
            let base = uniform(&pool, seed, 500, 5);
            let (dj_rep, base_rep) = (repeat_rate(&dj, composer), repeat_rate(&base, composer));
            let dj_comp = distinct_per_window(&dj, 8, composer);
            let base_comp = distinct_per_window(&base, 8, composer);
            let metrics = format!(
                "seed {seed}: composer repeat {dj_rep:.3} (uniform {base_rep:.3}), \
                 distinct composers/8 {dj_comp:.2} (uniform {base_comp:.2}), \
                 Bach share {:.3} (uniform {:.3}), longest period run {}, min work gap {}",
                bach(&dj),
                bach(&base),
                longest_run(&dj, |w| w.period),
                min_work_gap(&dj),
            );
            eprintln!("{metrics}");
            // On failure: the metrics and the whole planned sequence.
            let log = || format!("{metrics}\n{}", transcript(seed, &pool, &picks));
            assert!(min_work_gap(&dj) >= config.work_cooldown_plays, "{}", log());
            assert!(dj_rep <= 0.03, "{}", log());
            assert!(dj_rep * 3.0 < base_rep, "{}", log());
            // Uniform over works is already spread (single pieces are works).
            assert!(dj_comp >= 6.8 && dj_comp > base_comp + 0.5, "{}", log());
            assert!(bach(&dj) < 0.75 * 20.0 / 111.0, "{}", log());
            assert!(longest_run(&dj, |w| w.period) <= 3, "{}", log());
            let heard: HashSet<&str> = dj.iter().map(|w| w.composer.as_str()).collect();
            assert_eq!(heard.len(), SHELF.len(), "{}", log());
        }
    }

    #[test]
    fn long_works_stay_out_unless_allowed() {
        let mut items = shelf_items(1);
        items.extend(opera());
        let pool = works_of(&items);
        let traviata = pool.work_of("spotify:track:traviata-1").unwrap();
        assert_eq!((traviata.movements.len(), traviata.total_secs), (24, 7200));

        let picks = simulate(&pool, &DjConfig::default(), 5, 500, None);
        assert!(picks.iter().all(|p| !std::ptr::eq(p.work, traviata)));

        let config = DjConfig {
            allow_long_works: true,
            ..DjConfig::default()
        };
        let picks = simulate(&pool, &config, 5, 500, None);
        let operas: Vec<&PlannedWork<'_>> = picks
            .iter()
            .filter(|p| std::ptr::eq(p.work, traviata))
            .collect();
        assert!(!operas.is_empty(), "allowed long works get played");
        assert!(
            operas
                .iter()
                .all(|p| p.reason.has(Factor::LongWork) && p.movements.len() == 24)
        );

        // A library of nothing but long works still plays.
        let only = works_of(&opera());
        let ctx = PickContext::default();
        let planned = pick_next(&only, &ctx, &DjConfig::default(), &mut Rng::new(1)).unwrap();
        assert!(planned.reason.has(Factor::LongWork));
        assert!(
            planned
                .reason
                .summary
                .contains("a long work, allowed this time")
        );
    }

    #[test]
    fn incomplete_works_still_make_a_full_set() {
        // Liked Songs only, every four-movement work missing its finale.
        let items: Vec<LibraryItem> = shelf_items(1)
            .into_iter()
            .filter(|i| !i.title.ends_with("IV. Presto"))
            .map(|mut i| {
                i.origin = Origin::LikedTrack;
                i
            })
            .collect();
        let pool = works_of(&items);
        let ctx = PickContext::default();
        let picks = plan(&pool, &ctx, &DjConfig::default(), 40, &mut Rng::new(11));
        assert_eq!(picks.len(), 40);
        let distinct: HashSet<*const Work> =
            picks.iter().map(|p| std::ptr::from_ref(p.work)).collect();
        assert_eq!(distinct.len(), 40, "no repeats within the cooldown");
        let partial = picks
            .iter()
            .find(|p| p.reason.has(Factor::Incomplete))
            .expect("partial works play");
        assert!(
            partial
                .reason
                .summary
                .contains("only some movements are in your library")
        );
        assert!(partial.reason.summary.contains("from your liked tracks"));
    }

    #[test]
    fn energy_follows_the_time_of_day() {
        let pool = works_of(&shelf_items(1));
        let config = DjConfig::default();
        // A night's (or a morning's) listening, ~24 works, over three seeds.
        // Much longer and the 24 h cooldown exhausts the shelf's ~40 calm
        // works, forcing livelier ones whatever the target.
        let session = |hour: Option<u8>| -> Vec<&Work> {
            [9, 10, 11]
                .into_iter()
                .flat_map(|seed| works(&simulate(&pool, &config, seed, 24, hour)))
                .collect()
        };
        let (night, morning) = (session(Some(23)), session(Some(10)));
        let base: Vec<&Work> = [9, 10, 11]
            .into_iter()
            .flat_map(|seed| uniform(&pool, seed, 24, 5))
            .collect();
        // The miss counts the works whose energy is known: the shelf's
        // Impromptus and Fratres carry no marking, so the DJ leaves their
        // energy out of the fit (sp4f.3) and there is no miss to measure.
        let known = |picks: &[&'_ Work]| -> Vec<u8> {
            picks
                .iter()
                .filter(|w| w.energy_basis() != EnergyBasis::Unknown)
                .map(|w| w.energy())
                .collect()
        };
        let miss = |picks: &[&Work], hour| {
            let target = energy_target_for_hour(hour);
            let energies = known(picks);
            energies
                .iter()
                .map(|&e| f64::from(e.abs_diff(target)))
                .sum::<f64>()
                / energies.len() as f64
        };
        let unknown = |picks: &[&Work]| picks.len() - known(picks).len();
        eprintln!(
            "work energy: night {:.1}, morning {:.1}; target miss night {:.1} (uniform {:.1}), \
             morning {:.1} (uniform {:.1}); unknown energy: night {}, morning {}, uniform {} of {}",
            mean_energy(&night),
            mean_energy(&morning),
            miss(&night, 23),
            miss(&base, 23),
            miss(&morning, 10),
            miss(&base, 10),
            unknown(&night),
            unknown(&morning),
            unknown(&base),
            base.len()
        );
        assert!(mean_energy(&night) + 10.0 < mean_energy(&morning));
        assert!(miss(&night, 23) < 0.7 * miss(&base, 23));
        assert!(miss(&morning, 10) < miss(&base, 10));
    }

    #[test]
    fn same_seed_same_set() {
        let pool = works_of(&shelf_items(1));
        let config = DjConfig::default();
        let keys = |seed| {
            simulate(&pool, &config, seed, 100, None)
                .iter()
                .map(|p| p.work.work_key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(1234), keys(1234));
        assert_ne!(keys(1234), keys(1235));
    }

    #[test]
    fn plan_continues_history_without_repeats() {
        let pool = works_of(&shelf_items(1));
        let config = DjConfig::default();
        let mut rng = Rng::new(77);
        let first = plan(&pool, &PickContext::default(), &config, 20, &mut rng);
        let history: Vec<PlayRecord> = first
            .iter()
            .flat_map(|p| p.movements.iter())
            .map(|m| PlayRecord::new(m.track.source_uri.clone()))
            .collect();
        let ctx = PickContext {
            history: &history,
            ..PickContext::default()
        };
        let next = plan(&pool, &ctx, &config, 20, &mut rng);
        let all: HashSet<*const Work> = first
            .iter()
            .chain(&next)
            .map(|p| std::ptr::from_ref(p.work))
            .collect();
        assert_eq!(all.len(), 40);
    }

    fn tiny(composers: &[&str]) -> WorkPool {
        let items: Vec<LibraryItem> = composers
            .iter()
            .enumerate()
            .map(|(i, composer)| {
                let album = (format!("Album {i}"), format!("spotify:album:tiny-{i}"));
                let uri = format!("spotify:track:tiny-{i}");
                item(
                    uri,
                    format!("Sonata No. {i}"),
                    composer,
                    album,
                    300,
                    Origin::SavedAlbum,
                )
            })
            .collect();
        works_of(&items)
    }

    #[test]
    fn small_pool_rotates_instead_of_repeating() {
        let pool = tiny(&["Joseph Haydn", "Franz Schubert", "Claude Debussy"]);
        let picks = simulate(&pool, &DjConfig::default(), 3, 30, Some(12));
        let dj = works(&picks);
        assert_eq!(repeat_rate(&dj, |w| w.work_key.clone()), 0.0);
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for w in &dj {
            *counts.entry(w.work_key.as_str()).or_default() += 1;
        }
        assert!(counts.values().all(|&n| n == 10), "{counts:?}");
        let rotated = picks
            .iter()
            .filter(|p| p.reason.has(Factor::Rotation))
            .count();
        assert_eq!(rotated, 27, "every pick after the first three rotates");
        assert!(
            picks[5]
                .reason
                .summary
                .contains("rotating through the least recently played")
        );
    }

    #[test]
    fn a_work_counts_as_played_when_any_movement_plays() {
        let pool = works_of(&shelf_items(1));
        let symphony = pool.work_of("spotify:track:5-1-0").unwrap(); // Beethoven's first
        // Only its third movement was heard, an hour ago, then 40 other works.
        let mut history = vec![PlayRecord::at("spotify:track:5-1-2", MIDNIGHT)];
        history.extend((0..40).map(|i| PlayRecord::new(format!("spotify:track:manual-{i}"))));
        let ctx = PickContext {
            history: &history,
            now: Some(MIDNIGHT + 3600),
            ..PickContext::default()
        };
        let config = DjConfig {
            work_cooldown_plays: 0,
            ..DjConfig::default()
        };
        let ever = (0..300).any(|seed| {
            let planned = pick_next(&pool, &ctx, &config, &mut Rng::new(seed)).unwrap();
            std::ptr::eq(planned.work, symphony)
        });
        assert!(!ever, "the whole symphony is on its 24 h cooldown");
    }

    #[test]
    fn liked_works_are_favored() {
        let items: Vec<LibraryItem> = [Origin::LikedTrack, Origin::SavedAlbum]
            .into_iter()
            .enumerate()
            .map(|(i, origin)| {
                let album = (format!("Album {i}"), format!("spotify:album:twin-{i}"));
                let uri = format!("spotify:track:twin-{i}");
                item(
                    uri,
                    format!("Nocturne No. {i}"),
                    "Frédéric Chopin",
                    album,
                    300,
                    origin,
                )
            })
            .collect();
        let pool = works_of(&items);
        let (ctx, config) = (PickContext::default(), DjConfig::default());
        let mut rng = Rng::new(8);
        let liked = (0..40_000)
            .filter(|_| {
                pick_next(&pool, &ctx, &config, &mut rng)
                    .unwrap()
                    .work
                    .is_liked()
            })
            .count();
        // Expected LIKED_PM 1.1 : 1 → ~20,952 liked (sd ~100); without the
        // boost ~20,000, well below the band.
        assert!(
            (20_450..=21_450).contains(&liked),
            "liked picked {liked}/40000"
        );
    }

    /// Six works: two Brahms symphonies and four from other eras.
    fn snapshot_library() -> Vec<LibraryItem> {
        let work = |id: &str, composer: &str, title: &str, movements: &[&str]| {
            movements
                .iter()
                .enumerate()
                .map(|(m, movement)| {
                    let album = (
                        format!("{composer}: {title}"),
                        format!("spotify:album:{id}"),
                    );
                    let uri = format!("spotify:track:{id}-{m}");
                    let title = format!("{title}: {movement}");
                    item(uri, title, composer, album, 600, Origin::SavedAlbum)
                })
                .collect::<Vec<_>>()
        };
        let four = [
            "I. Allegro con brio",
            "II. Andante",
            "III. Poco allegretto",
            "IV. Allegro",
        ];
        let brahms = "Johannes Brahms";
        let mut items = work(
            "brahms3",
            brahms,
            "Symphony No. 3 in F Major, Op. 90",
            &four,
        );
        items.extend(work(
            "brahms4",
            brahms,
            "Symphony No. 4 in E Minor, Op. 98",
            &four,
        ));
        items.extend(work(
            "bach",
            "Johann Sebastian Bach",
            "Cello Suite No. 1 in G Major, BWV 1007",
            &["I. Prélude", "II. Allemande"],
        ));
        items.extend(work(
            "mozart",
            "Wolfgang Amadeus Mozart",
            "Piano Sonata No. 11 in A Major, K. 331",
            &[
                "I. Andante grazioso",
                "II. Menuetto",
                "III. Alla Turca: Allegretto",
            ],
        ));
        items.extend(work(
            "haydn",
            "Joseph Haydn",
            "String Quartet in C Major, Op. 76 No. 3",
            &["I. Allegro", "II. Poco adagio"],
        ));
        items.extend(work(
            "vivaldi",
            "Antonio Vivaldi",
            "Violin Concerto in E Major, RV 269",
            &["I. Allegro", "II. Largo", "III. Allegro"],
        ));
        items
    }

    /// A pick whose reason is fully determined: only one work is out of
    /// cooldown.
    #[test]
    fn pick_reason_snapshot() {
        let pool = works_of(&snapshot_library());

        let now = MIDNIGHT + 19 * 3600;
        let mut history = Vec::new();
        for (id, movements, at) in [
            ("brahms4", 4, now - 4 * 86_400 - 3600),
            ("vivaldi", 3, now - 3000),
            ("haydn", 2, now - 2400),
            ("bach", 2, now - 1800),
            ("mozart", 3, now - 1200),
        ] {
            history.extend(
                (0..movements).map(|m| PlayRecord::at(format!("spotify:track:{id}-{m}"), at)),
            );
        }
        let ctx = PickContext {
            history: &history,
            elsewhere: &[],
            unavailable: &[],
            now: Some(now),
            local_hour: Some(19),
            energy_target: None,
            steer: None,
            feedback: None,
        };
        let planned = pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(1)).unwrap();
        assert_eq!(planned.work.title, "Symphony No. 3 in F Major, Op. 90");
        assert_eq!(planned.movements.len(), 4);
        assert_eq!(
            planned.reason.factors,
            [
                (Factor::ComposerBalance, 707),
                (Factor::PeriodAbsent, 1400),
                (Factor::EnergyFit, 30),
                // Mozart's Andante (40) to Brahms's Allegro con brio (82).
                (Factor::EnergyJump, 790),
            ]
        );
        assert_eq!(
            planned.reason.summary,
            "Brahms not heard in 4 days; balancing toward late-Romantic; gentle evening target"
        );

        // Untimed history reads in works; an explicit target reads as requested.
        let untimed: Vec<PlayRecord> = history
            .iter()
            .map(|p| PlayRecord::new(p.source_uri.clone()))
            .collect();
        let ctx = PickContext {
            history: &untimed,
            elsewhere: &[],
            unavailable: &[],
            now: None,
            local_hour: None,
            energy_target: Some(80),
            steer: None,
            feedback: None,
        };
        let planned = pick_next(&pool, &ctx, &DjConfig::default(), &mut Rng::new(1)).unwrap();
        assert_eq!(
            planned.reason.summary,
            "Brahms last heard 4 works ago; balancing toward late-Romantic; lively energy requested"
        );
    }

    #[test]
    fn a_work_heard_in_another_room_waits_here_for_the_cooldown() {
        let pool = works_of(&shelf_items(1));
        let config = DjConfig::default();
        let ctx = PickContext {
            now: Some(MIDNIGHT),
            local_hour: Some(20),
            ..PickContext::default()
        };
        let first = pick_next(&pool, &ctx, &config, &mut Rng::new(7)).unwrap();
        let heard = |at: i64| -> Vec<PlayRecord> {
            first
                .movements
                .iter()
                .map(|m| PlayRecord::at(m.track.source_uri.clone(), at))
                .collect()
        };
        // Another room played it an hour ago: it waits here too.
        let lately = heard(MIDNIGHT - 3600);
        let ctx_lately = PickContext {
            elsewhere: &lately,
            ..ctx
        };
        let next = pick_next(&pool, &ctx_lately, &config, &mut Rng::new(7)).unwrap();
        assert_ne!(next.work.work_key, first.work.work_key);
        // Past the cooldown, the same seed picks it again: elsewhere
        // reaches only that far.
        let long_ago = heard(MIDNIGHT - config.work_cooldown_secs - 60);
        let ctx_long_ago = PickContext {
            elsewhere: &long_ago,
            ..ctx
        };
        let again = pick_next(&pool, &ctx_long_ago, &config, &mut Rng::new(7)).unwrap();
        assert_eq!(again.work.work_key, first.work.work_key);
    }

    #[test]
    fn rotating_past_the_cooldown_still_passes_over_another_rooms_work() {
        let pool = works_of(&shelf_items(1));
        let config = DjConfig {
            artist_cooldown_works: 0,
            ..DjConfig::default()
        };
        let short: Vec<usize> = (0..pool.works.len())
            .filter(|&w| !is_long(&pool.works[w], &config))
            .collect();
        assert!(short.len() >= 30, "{} short works", short.len());
        // Every work but two played here within the hour: too few are out of
        // cooldown, so the DJ rotates through the least recently played.
        let (x, z) = (short[0], short[1]);
        let mut history = Vec::new();
        for (i, work) in pool.works.iter().enumerate() {
            if i != x && i != z {
                let at = MIDNIGHT - 3600 + i64::try_from(i).unwrap();
                history.extend(
                    work.movements
                        .iter()
                        .map(|m| PlayRecord::at(m.track.source_uri.clone(), at)),
                );
            }
        }
        // Another room has x queued.
        let queued: Vec<PlayRecord> = pool.works[x]
            .movements
            .iter()
            .map(|m| PlayRecord::at(m.track.source_uri.clone(), MIDNIGHT))
            .collect();
        let ctx = PickContext {
            history: &history,
            elsewhere: &queued,
            now: Some(MIDNIGHT),
            local_hour: Some(20),
            ..PickContext::default()
        };
        let picks = |ctx: &PickContext<'_>| -> Vec<usize> {
            (0..200)
                .map(|seed| {
                    let key = pick_next(&pool, ctx, &config, &mut Rng::new(seed))
                        .unwrap()
                        .work
                        .work_key
                        .clone();
                    pool.works.iter().position(|w| w.work_key == key).unwrap()
                })
                .collect()
        };
        assert!(
            !picks(&ctx).contains(&x),
            "the rotation picked another room's work"
        );
        // Alone, never played here, x is among the rotation's first choices.
        let alone = PickContext {
            elsewhere: &[],
            ..ctx
        };
        assert!(picks(&alone).contains(&x));
    }

    #[test]
    fn planning_over_a_10k_track_library_is_fast() {
        let items = shelf_items(35);
        assert!(items.len() >= 10_000, "{} tracks", items.len());
        let pool = works_of(&items);
        let config = DjConfig::default();
        let mut history = Vec::new();
        for planned in plan(
            &pool,
            &PickContext::default(),
            &config,
            100,
            &mut Rng::new(1),
        ) {
            history.extend(
                planned
                    .movements
                    .iter()
                    .map(|m| PlayRecord::new(m.track.source_uri.clone())),
            );
        }
        let ctx = PickContext {
            history: &history,
            elsewhere: &[],
            unavailable: &[],
            now: Some(MIDNIGHT),
            local_hour: Some(20),
            energy_target: None,
            steer: None,
            feedback: None,
        };
        let started = Instant::now();
        let planned = plan(&pool, &ctx, &config, 5, &mut Rng::new(2));
        let elapsed = started.elapsed();
        eprintln!(
            "plan(5) over {} works / {} tracks with {} history rows: {elapsed:?}",
            pool.len(),
            items.len(),
            history.len()
        );
        assert_eq!(planned.len(), 5);
        // The budget is 50 ms in an optimized build; unoptimized test builds
        // run several times slower, so they get generous headroom.
        let budget_ms = if cfg!(debug_assertions) { 1000 } else { 50 };
        assert!(elapsed.as_millis() < budget_ms, "{elapsed:?}");
    }

    #[test]
    fn weight_curves() {
        assert_eq!(spacing_pm(None, 4), 1000);
        assert_eq!(spacing_pm(Some(4), 4), 1000);
        assert_eq!(spacing_pm(Some(0), 4), 40);
        assert_eq!(spacing_pm(Some(3), 4), 640);
        assert_eq!(spacing_pm(Some(3), 0), 1000);
        assert_eq!(energy_fit_pm(50, 50), 1000);
        assert_eq!(energy_fit_pm(60, 50), 810);
        assert_eq!(energy_fit_pm(70, 50), 360);
        assert_eq!(energy_fit_pm(90, 10), 30);
        assert_eq!(rough_energy_fit_pm(35, 25), 1000, "inside the band");
        assert_eq!(rough_energy_fit_pm(47, 25), 500);
        assert_eq!(rough_energy_fit_pm(59, 25), 200);
        assert_eq!(rough_energy_fit_pm(90, 10), 100, "the floor");
        assert_eq!(energy_jump_pm(20, 55), 1000);
        assert_eq!(energy_jump_pm(10, 60), 550);
        assert_eq!(energy_jump_pm(5, 95), 150);
        assert_eq!(staleness_pm(0, 40), 500);
        assert_eq!(staleness_pm(120, 40), 1000);
        assert_eq!(staleness_pm(9, 0), 1000);
        assert!((0..24).all(|h| energy_target_for_hour(h) <= 60));
        assert!(energy_target_for_hour(2) < energy_target_for_hour(10));
        assert_eq!(surname("Johannes Brahms"), "Brahms");
        assert_eq!(surname("Johann Strauss II"), "Strauss");
        assert_eq!(heard("Bach", 90 * 60), "Bach heard 90 minutes ago");
        assert_eq!(heard("Bach", 5 * 3600), "Bach not heard in 5 hours");
    }
}
