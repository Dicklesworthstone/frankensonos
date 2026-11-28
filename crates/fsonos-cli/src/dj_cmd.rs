//! `fsonos dj …`: start, skip, stop and steer the DJ, show what it plays,
//! why, and its moods, and like or dislike the work playing.
//!
//! The DJ runs in the daemon (`fsonos serve`): only that process holds the
//! feeds that keep a queue topped up. So start, skip, stop and steer go to
//! the daemon when one answers (found the way every command finds it, see
//! `crate::remote`; `--daemon` requires it, `--direct` skips it), through the
//! same HTTP API an agent uses, and so do the reads (`dj status`, `dj why`,
//! `dj moods`), like and dislike, and `dj prefs`. With no daemon a start
//! plays the works it queues and no more, and the reads show the steering
//! (kept in the data directory) but no running DJ. Steering is stored, so a
//! steer from here reaches the daemon's next pick.

use clap::{ArgAction, Subcommand};
use fsonos_api::dj::{DjMoodsDto, DjStatusDto, SteerConstraints};
use fsonos_api::plan::{self, DjAction as PlanDj, Rooms};
use fsonos_api::surface::dj_feedback::DjFeedback;
use fsonos_api::surface::dj_rehearse::{DjRehearsalDto, DjRehearseRequest};
use fsonos_api::surface::dj_rehearse_set::DjRehearsalSetDto;
use fsonos_api::{
    Command, DjStartRequest, DjSteerRequest, ErrorCode, Failure, ZoneDto, ZoneRequest,
};
use fsonos_spotify::prefs::Era;
use std::fmt::Write as _;

use crate::config::GlobalArgs;
use crate::direct::Direct;
use crate::remote::{Daemon, pct as encode};

mod browse;
mod rehearse;

#[derive(Subcommand)]
pub enum DjAction {
    /// Start the DJ with a mood, artists, genres or other constraints for
    /// new picks. A running feed keeps queued works; without settings,
    /// keep each group's current steering. Accepts a room, alias or all.
    Start(Box<StartArgs>),
    /// Skip the DJ's current work in a room, alias or all selected groups.
    Skip { zone: String },
    /// Stop the DJ in a room, alias or all selected groups.
    Stop { zone: String },
    /// You like the work playing: the DJ favors it, its composer and its
    /// performer (a song's artist and album). Without a room, the group the
    /// DJ plays in.
    Like { zone: Option<String> },
    /// You dislike the work playing: the DJ plays it, its composer and its
    /// performer (a song's artist and album) less; a second dislike keeps the
    /// work out for 180 days.
    Dislike { zone: Option<String> },
    /// Steer the DJ in a room, alias or all groups from each next piece:
    /// a mood, constraints, how long; or --clear for the time-of-day program.
    Steer(Box<SteerArgs>),
    /// What the DJ plays (in every zone it runs in, without a room), why,
    /// what comes next, and the steering.
    Status { zone: Option<String> },
    /// Why the DJ chose the work playing: every factor and relaxation.
    Why { zone: String },
    /// The set the DJ would play in a room's group from a given time, with
    /// why it would pick each work and how varied each hour is. Plays,
    /// queues and records nothing.
    Rehearse(Box<rehearse::RehearseArgs>),
    /// The moods and time-of-day programs, and the steering in effect now.
    Moods {
        /// A room: its steering, rather than the house's program.
        zone: Option<String>,
    },
    /// The standing preferences, for every group's DJ: favor or avoid
    /// genres, artists, eras and moods; pin or ban artists, albums and
    /// tracks; a default energy; whether explicit tracks may play.
    Prefs {
        #[command(subcommand)]
        action: crate::dj::prefs::PrefsAction,
    },
    /// Read or replace reusable moods and daily programs through the daemon.
    /// Applying a JSON document requires the revision returned by show.
    Configuration {
        #[command(subcommand)]
        action: Option<crate::dj::configuration::ConfigurationAction>,
    },
    /// Refresh the DJ's library from Spotify now: new saves and likes,
    /// their genres, and the taste signals the sign-in allows. The daemon
    /// does it daily on its own.
    Sync(crate::dj::sync::SyncArgs),
    /// Browse cached tracks, albums or playlists without contacting Spotify
    /// or speakers. Refresh separately with dj sync.
    Browse(browse::BrowseArgs),
}

/// `fsonos dj start`: select and start a set in one request.
#[derive(clap::Args)]
pub struct StartArgs {
    /// A room, multi-room alias, all/everywhere, or all@S1 / all@S2.
    zone: String,
    /// A mood (fsonos dj moods lists them), optionally refined by constraints.
    #[arg(long)]
    mood: Option<String>,
    #[command(flatten)]
    constraints: ConstraintArgs,
    /// How long the mood or constraints last: 2h, 90m, 1h30m
    /// [default: until cleared]. Requires a mood or a constraint.
    #[arg(long = "for", value_name = "SPAN", value_parser = parse_span)]
    for_secs: Option<u64>,
}

impl StartArgs {
    fn request(&self) -> DjStartRequest {
        DjStartRequest {
            zone: self.zone.clone(),
            mood: self.mood.clone(),
            constraints: self.constraints.constraints(),
            for_secs: self.for_secs,
        }
    }
}

/// `fsonos dj steer`: the fields of `dj_steer`.
#[derive(clap::Args)]
pub struct SteerArgs {
    /// A room, multi-room alias, all/everywhere, or all@S1 / all@S2.
    zone: String,
    /// A mood: focus, dinner, sunday-morning, bright, calm, or one in
    /// moods.toml.
    #[arg(long)]
    mood: Option<String>,
    #[command(flatten)]
    constraints: ConstraintArgs,
    /// How long: 2h, 90m, 1h30m [default: until cleared].
    #[arg(long = "for", value_name = "SPAN", value_parser = parse_span)]
    for_secs: Option<u64>,
    /// Clear the steering: back to the time-of-day program.
    #[arg(long)]
    clear: bool,
}

impl SteerArgs {
    fn request(&self) -> DjSteerRequest {
        DjSteerRequest {
            zone: self.zone.clone(),
            mood: self.mood.clone(),
            constraints: self.constraints.constraints(),
            for_secs: self.for_secs,
            clear: self.clear,
        }
    }
}

/// The constraints of `dj_steer`, as flags: shared by `fsonos dj start`,
/// `fsonos dj steer` and `fsonos dj rehearse`.
#[derive(clap::Args)]
pub struct ConstraintArgs {
    /// Only this composer (repeat for more).
    #[arg(long = "composer", value_name = "NAME")]
    include_composers: Vec<String>,
    /// Never this composer.
    #[arg(long = "not-composer", value_name = "NAME")]
    exclude_composers: Vec<String>,
    /// Only works by this artist (repeat for more): any credited artist, a
    /// classical work's performers included.
    #[arg(long = "artist", value_name = "NAME")]
    include_artists: Vec<String>,
    /// Nothing by this artist.
    #[arg(long = "not-artist", value_name = "NAME")]
    exclude_artists: Vec<String>,
    /// Only works tagged with this genre (repeat for more): "jazz" finds
    /// "cool jazz"; every classical work is "classical".
    #[arg(long = "genre", value_name = "NAME")]
    include_genres: Vec<String>,
    /// Nothing tagged with this genre.
    #[arg(long = "not-genre", value_name = "NAME")]
    exclude_genres: Vec<String>,
    /// Only this period: medieval, renaissance, baroque, classical,
    /// romantic, late_romantic, impressionist, modern, contemporary.
    #[arg(long = "period")]
    periods: Vec<String>,
    /// Never this period (repeat for more).
    #[arg(long = "not-period")]
    exclude_periods: Vec<String>,
    /// Only works released in this decade (repeat for more): 1960s, 60s or
    /// 1960.
    #[arg(long = "decade", value_name = "DECADE", value_parser = parse_decade)]
    decades: Vec<u16>,
    /// Nothing released in this decade (repeat for more): 1980s, 80s or 1980.
    #[arg(long = "not-decade", value_name = "DECADE", value_parser = parse_decade)]
    exclude_decades: Vec<u16>,
    /// A keyword the work must have: piano, chamber, orchestral, choral,
    /// opera, song, vocal (each finds its forms), or any whole word.
    #[arg(long = "with", value_name = "KEYWORD")]
    include_keywords: Vec<String>,
    /// A keyword it must not have.
    #[arg(long = "without", value_name = "KEYWORD")]
    exclude_keywords: Vec<String>,
    /// Works at least this long.
    #[arg(long = "min-minutes", value_name = "N")]
    min_work_minutes: Option<u32>,
    /// Works at most this long.
    #[arg(long = "max-minutes", value_name = "N")]
    max_work_minutes: Option<u32>,
    /// Calmer; twice for much calmer.
    #[arg(long, action = ArgAction::Count, conflicts_with_all = ["brighter", "energy"])]
    calmer: u8,
    /// Brighter; twice for much brighter.
    #[arg(long, action = ArgAction::Count, conflicts_with = "energy")]
    brighter: u8,
    /// The energy shift: -2 (much calmer) to 2 (much brighter).
    #[arg(long, allow_hyphen_values = true, value_name = "-2..2")]
    energy: Option<i8>,
    /// Let long works (operas, Passions) in.
    #[arg(long)]
    allow_long: bool,
    /// Keep every steering filter even with few or no matches. Standing
    /// preferences keep their existing fallback; queued music is retained.
    #[arg(long)]
    strict: bool,
}

impl ConstraintArgs {
    #[must_use]
    pub fn constraints(&self) -> SteerConstraints {
        let step = |n: u8| i8::try_from(n).unwrap_or(i8::MAX);
        SteerConstraints {
            include_composers: self.include_composers.clone(),
            exclude_composers: self.exclude_composers.clone(),
            include_artists: self.include_artists.clone(),
            exclude_artists: self.exclude_artists.clone(),
            include_genres: self.include_genres.clone(),
            exclude_genres: self.exclude_genres.clone(),
            periods: self.periods.clone(),
            exclude_periods: self.exclude_periods.clone(),
            decades: self.decades.clone(),
            exclude_decades: self.exclude_decades.clone(),
            include_keywords: self.include_keywords.clone(),
            exclude_keywords: self.exclude_keywords.clone(),
            min_work_minutes: self.min_work_minutes,
            max_work_minutes: self.max_work_minutes,
            energy_bias: self
                .energy
                .unwrap_or_else(|| step(self.brighter).saturating_sub(step(self.calmer))),
            allow_long_works: self.allow_long,
            strict: self.strict,
        }
    }
}

impl DjAction {
    /// Whether it runs on its own rather than as a planned control command:
    /// the reads (status, why, moods), and like and dislike.
    #[must_use]
    pub fn is_read(&self) -> bool {
        matches!(
            self,
            Self::Status { .. }
                | Self::Why { .. }
                | Self::Rehearse(_)
                | Self::Moods { .. }
                | Self::Like { .. }
                | Self::Dislike { .. }
                | Self::Prefs { .. }
                | Self::Configuration { .. }
                | Self::Sync(_)
                | Self::Browse(_)
        )
    }

    /// The tool it is authorized (and logged) as.
    #[must_use]
    pub fn tool(&self) -> &'static str {
        match self {
            Self::Start(_) => "dj_start",
            Self::Skip { .. } => "dj_skip",
            Self::Stop { .. } => "dj_stop",
            Self::Steer(_) => "dj_steer",
            Self::Status { .. } | Self::Why { .. } => "dj_status",
            Self::Rehearse(args) => {
                if args.across_rooms {
                    "dj_rehearse_set"
                } else {
                    "dj_rehearse"
                }
            }
            Self::Moods { .. } => "dj_moods",
            Self::Like { .. } | Self::Dislike { .. } => "dj_feedback",
            Self::Prefs {
                action: crate::dj::prefs::PrefsAction::Show,
            } => "dj_preferences",
            Self::Prefs { .. } => "dj_prefer",
            Self::Configuration {
                action: Some(crate::dj::configuration::ConfigurationAction::Apply { .. }),
            } => "dj_configure",
            Self::Configuration { .. } => "dj_configuration",
            Self::Sync(_) => "dj_sync",
            Self::Browse(_) => "browse_library",
        }
    }

    /// The daemon's route for a control action, with the request it sends
    /// there; `None` for the rest, which run on their own.
    #[must_use]
    pub fn daemon_request(&self) -> Option<(&'static str, serde_json::Result<serde_json::Value>)> {
        let zone = |zone: &String| serde_json::to_value(ZoneRequest { zone: zone.clone() });
        Some(match self {
            Self::Start(args) => ("/dj/start", serde_json::to_value(args.request())),
            Self::Skip { zone: z } => ("/dj/skip", zone(z)),
            Self::Stop { zone: z } => ("/dj/stop", zone(z)),
            Self::Steer(args) => ("/dj/steer", serde_json::to_value(args.request())),
            Self::Status { .. }
            | Self::Why { .. }
            | Self::Rehearse(_)
            | Self::Moods { .. }
            | Self::Like { .. }
            | Self::Dislike { .. }
            | Self::Prefs { .. }
            | Self::Configuration { .. }
            | Self::Sync(_)
            | Self::Browse(_) => return None,
        })
    }

    /// The shared request a control action stands for, planned against
    /// `rooms`.
    pub fn plan(&self, rooms: &Rooms<'_>) -> Result<Command, Failure> {
        let zone = |zone: &String| ZoneRequest { zone: zone.clone() };
        match self {
            Self::Start(args) => plan::plan_dj_start(rooms, &args.request()),
            Self::Skip { zone: z } => plan::plan_dj(rooms, &zone(z), PlanDj::Skip),
            Self::Stop { zone: z } => plan::plan_dj(rooms, &zone(z), PlanDj::Stop),
            Self::Steer(args) => plan::plan_dj_steer(rooms, &args.request()),
            Self::Status { .. }
            | Self::Why { .. }
            | Self::Rehearse(_)
            | Self::Moods { .. }
            | Self::Like { .. }
            | Self::Dislike { .. }
            | Self::Prefs { .. }
            | Self::Configuration { .. }
            | Self::Sync(_)
            | Self::Browse(_) => Err(Failure::new(
                ErrorCode::Internal,
                "dj status, why, moods, like and dislike run on their own",
            )),
        }
    }

    /// The same control for every distinct group named by its target.
    pub fn plan_set(&self, rooms: &Rooms<'_>) -> Result<Vec<Command>, Failure> {
        let zone = |zone: &String| ZoneRequest { zone: zone.clone() };
        match self {
            Self::Start(args) => plan::plan_dj_start_set(rooms, &args.request()),
            Self::Skip { zone: z } => plan::plan_dj_set(rooms, &zone(z), PlanDj::Skip),
            Self::Stop { zone: z } => plan::plan_dj_set(rooms, &zone(z), PlanDj::Stop),
            Self::Steer(args) => plan::plan_dj_steer_set(rooms, &args.request()),
            _ => self.plan(rooms).map(|command| vec![command]),
        }
    }
}

/// `fsonos dj status|why|moods`.
pub fn read(global: &GlobalArgs, action: &DjAction) -> anyhow::Result<()> {
    match action {
        DjAction::Status { zone } => {
            let from = Source::find(global)?;
            if let Some(zone) = zone {
                let status = from.status(zone)?;
                crate::emit(global.json, &status, |s| format!("{}\n", s.summary()))
            } else {
                let statuses = from.statuses()?;
                crate::emit(global.json, &statuses, |all| statuses_text(all))
            }
        }
        DjAction::Why { zone } => {
            let status = Source::find(global)?.status(zone)?;
            let text = why_text(&status)?;
            crate::emit(global.json, &status, |_| text.clone())
        }
        DjAction::Rehearse(args) => {
            if args.across_rooms {
                let set = Source::find(global)?.rehearse_set(&args.request())?;
                crate::emit(global.json, &set, DjRehearsalSetDto::text)?;
                if !set.complete {
                    return Err(Failure::new(ErrorCode::NotReady,
                        "some DJ group previews could not complete; inspect the per-group rehearsal receipt").into());
                }
                return Ok(());
            }
            let set = Source::find(global)?.rehearse(&args.request())?;
            crate::emit(global.json, &set, DjRehearsalDto::text)
        }
        DjAction::Moods { zone } => {
            let moods = Source::find(global)?.moods(zone.as_deref())?;
            crate::emit(global.json, &moods, moods_text)
        }
        DjAction::Like { zone } => {
            crate::dj::feedback::run(global, zone.as_deref(), DjFeedback::Like)
        }
        DjAction::Dislike { zone } => {
            crate::dj::feedback::run(global, zone.as_deref(), DjFeedback::Dislike)
        }
        DjAction::Prefs { action } => crate::dj::prefs::run(global, action),
        DjAction::Configuration { action } => {
            crate::dj::configuration::run(global, action.as_ref())
        }
        DjAction::Sync(args) => crate::dj::sync::run(global, args),
        DjAction::Browse(args) => browse::run(global, args),
        _ => Err(Failure::new(ErrorCode::Internal, "not a DJ read").into()),
    }
}

/// Where the DJ's state is read from.
enum Source {
    Daemon(Daemon),
    Direct(Box<Direct>),
}

impl Source {
    /// The daemon when one answers, else the speakers and store directly.
    fn find(global: &GlobalArgs) -> Result<Self, Failure> {
        if let Some(daemon) = Daemon::find(global, global.daemon)? {
            return Ok(Self::Daemon(daemon));
        }
        tracing::info!(
            "no daemon answers: the DJ runs in fsonos serve, so only its steering shows here"
        );
        Ok(Self::Direct(Box::new(Direct::survey(global)?)))
    }

    fn status(&self, zone: &str) -> Result<DjStatusDto, Failure> {
        match self {
            Self::Daemon(daemon) => daemon.get(&format!("/zones/{}/dj", encode(zone))),
            Self::Direct(direct) => direct.dj_status(zone),
        }
    }

    /// Every zone's.
    fn statuses(&self) -> Result<Vec<DjStatusDto>, Failure> {
        let zones: Vec<ZoneDto> = match self {
            Self::Daemon(daemon) => daemon.get("/zones")?,
            Self::Direct(direct) => direct.zones()?,
        };
        zones
            .iter()
            .map(|z| self.status(&format!("{}@{}", z.coordinator_room, z.household)))
            .collect()
    }

    fn rehearse(&self, req: &DjRehearseRequest) -> Result<DjRehearsalDto, Failure> {
        match self {
            Self::Daemon(daemon) => daemon.post("/dj/rehearse", req),
            Self::Direct(direct) => direct.dj_rehearse(req),
        }
    }

    fn rehearse_set(&self, req: &DjRehearseRequest) -> Result<DjRehearsalSetDto, Failure> {
        match self {
            Self::Daemon(daemon) => daemon.post("/dj/rehearse-set", req),
            Self::Direct(direct) => direct.dj_rehearse_set(req),
        }
    }

    fn moods(&self, zone: Option<&str>) -> Result<DjMoodsDto, Failure> {
        match self {
            Self::Daemon(daemon) => {
                let query = zone.map_or_else(String::new, |z| format!("?zone={}", encode(z)));
                daemon.get(&format!("/dj/moods{query}"))
            }
            Self::Direct(direct) => direct.dj_moods(zone),
        }
    }
}

/// A span: `2h`, `90m`, `1h30m`, `1d`, `45s`, or bare minutes (`90`).
pub fn parse_decade(text: &str) -> Result<u16, String> {
    match Era::parse(text) {
        Some(Era::Decade(year)) => Ok(year),
        _ => Err(format!("{text:?} is not a decade: say 1960s, 60s or 1960")),
    }
}

pub fn parse_span(text: &str) -> Result<u64, String> {
    let bad = || format!("{text:?} is not a span like 2h, 90m or 1h30m");
    let span = text.trim().to_ascii_lowercase();
    if let Ok(minutes) = span.parse::<u64>() {
        return minutes.checked_mul(60).ok_or_else(bad);
    }
    let (mut secs, mut digits, mut units) = (0_u64, String::new(), 0);
    for c in span.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let unit = match c {
            'd' => 86_400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return Err(bad()),
        };
        let n: u64 = digits.parse().map_err(|_| bad())?;
        secs = n
            .checked_mul(unit)
            .and_then(|s| secs.checked_add(s))
            .ok_or_else(bad)?;
        digits.clear();
        units += 1;
    }
    if units == 0 || !digits.is_empty() {
        return Err(bad());
    }
    Ok(secs)
}

/// Every zone the DJ runs in, or that it runs nowhere.
fn statuses_text(all: &[DjStatusDto]) -> String {
    let running: Vec<String> = all
        .iter()
        .filter(|s| s.running)
        .map(|s| format!("{}\n", s.summary()))
        .collect();
    if running.is_empty() {
        "The DJ isn't running in any zone.\n".to_owned()
    } else {
        running.concat()
    }
}

/// `fsonos dj why`: the work playing, every factor that moved its odds and
/// every steering filter relaxed for it.
fn why_text(status: &DjStatusDto) -> Result<String, Failure> {
    let Some(work) = &status.now else {
        return Err(Failure::new(
            ErrorCode::NoDjSession,
            format!("none of the DJ's works plays in {}'s group", status.zone),
        )
        .with_hint(format!("Start it: fsonos dj start {:?}.", status.zone)));
    };
    let mut text = work.line();
    if let (Some(m), Some(title)) = (work.movement, &work.movement_title) {
        let _ = write!(text, ", movement {m} of {}: {title}", work.movements);
    }
    let _ = writeln!(text, "\nWhy: {}", work.reason.summary);
    let width = work
        .reason
        .factors
        .iter()
        .map(|f| f.factor.len())
        .max()
        .unwrap_or(0);
    for f in &work.reason.factors {
        let weight = f64::from(f.weight) / 1000.0;
        let _ = writeln!(text, "  {:width$}  ×{weight:.2}", f.factor);
    }
    if !work.reason.relaxed.is_empty() {
        let _ = writeln!(
            text,
            "Relaxed (too few works passed): {}",
            work.reason.relaxed.join(", ")
        );
    }
    let _ = writeln!(text, "Steering: {}", status.steering.summary());
    Ok(text)
}

/// `fsonos dj moods`: one mood per line, then the programs, then what is in
/// effect now (marked).
fn moods_text(moods: &DjMoodsDto) -> String {
    let width = moods.moods.iter().map(|m| m.name.len()).max().unwrap_or(0);
    let mut text = String::from("Moods:\n");
    for m in &moods.moods {
        let mark = if moods.now.mood.as_deref() == Some(m.name.as_str()) {
            '*'
        } else {
            ' '
        };
        let about = fsonos_api::dj::describe_steer(None, &m.constraints, None);
        let _ = writeln!(text, "{mark} {:width$}  {about}", m.name);
    }
    if !moods.programs.is_empty() {
        text.push_str("Programs:\n");
        for p in &moods.programs {
            let _ = writeln!(
                text,
                "  {:<27}  {}–{}  {}",
                p.days.join(","),
                p.from,
                p.to,
                p.mood
            );
        }
    }
    let _ = writeln!(text, "Now: {}", moods.now.summary());
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use fsonos_api::dj::{DjFactorDto, DjReasonDto, DjSteer, DjSteeringDto, DjWorkDto};

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        dj: DjAction,
    }

    fn parse(args: &[&str]) -> DjAction {
        Cli::try_parse_from(std::iter::once("dj").chain(args.iter().copied()))
            .unwrap_or_else(|e| panic!("{args:?}: {e}"))
            .dj
    }

    fn steer_of(args: &[&str]) -> DjSteerRequest {
        match parse(args) {
            DjAction::Steer(steer) => steer.request(),
            _ => panic!("not a steer"),
        }
    }

    fn start_of(args: &[&str]) -> DjStartRequest {
        let DjAction::Start(start) = parse(args) else {
            panic!("not a start")
        };
        start.request()
    }

    #[test]
    fn configuration_defaults_to_show_and_apply_requires_an_explicit_revision() {
        for args in [&["configuration"][..], &["configuration", "show"][..]] {
            let action = parse(args);
            assert!(action.is_read());
            assert_eq!(action.tool(), "dj_configuration");
            assert!(action.daemon_request().is_none());
        }
        let revision = "a".repeat(64);
        let action = parse(&[
            "configuration",
            "apply",
            "edited.json",
            "--expected-revision",
            &revision,
        ]);
        assert_eq!(action.tool(), "dj_configure");
        let DjAction::Configuration {
            action:
                Some(crate::dj::configuration::ConfigurationAction::Apply {
                    file,
                    expected_revision,
                }),
        } = action
        else {
            panic!("not a configuration apply")
        };
        assert_eq!(file, std::path::Path::new("edited.json"));
        assert_eq!(expected_revision, revision);
        assert!(Cli::try_parse_from(["dj", "configuration", "apply", "edited.json"]).is_err());
    }

    #[test]
    fn strict_flag_reaches_steering_start_and_rehearsal_without_changing_defaults() {
        assert!(!start_of(&["start", "Den"]).constraints.strict);
        assert!(
            start_of(&["start", "Den", "--strict", "--genre", "jazz"])
                .constraints
                .strict
        );
        let directed = steer_of(&["steer", "Den", "--strict", "--without", "opera"]);
        assert!(directed.constraints.strict);
        assert!(directed.steer().is_ok());
        let DjAction::Rehearse(preview) =
            parse(&["rehearse", "Den", "--strict", "--genre", "jazz"])
        else {
            panic!("not a rehearsal")
        };
        assert!(preview.request().constraints.strict);
        assert!(
            steer_of(&["steer", "Den", "--clear", "--strict"])
                .steer()
                .is_err()
        );
    }

    #[test]
    fn room_set_rehearsal_is_opt_in_and_keeps_the_shared_direction() {
        let action = parse(&[
            "rehearse",
            "all@S2",
            "--across-rooms",
            "--works",
            "8",
            "--strict",
            "--genre",
            "jazz",
        ]);
        assert_eq!(action.tool(), "dj_rehearse_set");
        let DjAction::Rehearse(args) = action else {
            panic!("not a rehearsal")
        };
        assert!(args.across_rooms);
        assert_eq!(args.request().zone, "all@S2");
        assert_eq!(args.request().works, Some(8));
        assert!(args.request().constraints.strict);
        assert_eq!(args.request().constraints.include_genres, ["jazz"]);
        let DjAction::Rehearse(timed) =
            parse(&["rehearse", "Den", "--mood", "calm", "--for", "10m"])
        else {
            panic!("not a rehearsal")
        };
        assert_eq!(timed.request().for_secs, Some(600));
        let DjAction::Rehearse(single) = parse(&["rehearse", "Den"]) else {
            panic!("not a rehearsal")
        };
        assert!(!single.across_rooms);
    }

    #[test]
    fn start_defaults_preserve_steering_and_a_mood_can_still_expire() {
        let plain = start_of(&["start", "Kitchen"]);
        assert_eq!(plain.zone, "Kitchen");
        assert_eq!(plain.steer().unwrap(), None);
        let mood = start_of(&["start", "Kitchen", "--mood", "focus", "--for", "90m"]);
        assert_eq!(
            mood.steer().unwrap(),
            Some(DjSteer::Set {
                mood: Some("focus".into()),
                constraints: SteerConstraints::default(),
                for_secs: Some(5400),
            })
        );
    }

    #[test]
    fn constrained_start_forwards_every_filter_in_one_start_request() {
        let action = parse(&[
            "start",
            "Kitchen@S2",
            "--composer",
            "Bach",
            "--not-composer",
            "Wagner",
            "--artist",
            "Ensemble A",
            "--not-artist",
            "Ensemble B",
            "--genre",
            "jazz",
            "--genre",
            "classical",
            "--not-genre",
            "pop",
            "--period",
            "baroque",
            "--not-period",
            "romantic",
            "--decade",
            "60s",
            "--not-decade",
            "1980s",
            "--with",
            "piano",
            "--without",
            "vocal",
            "--min-minutes",
            "3",
            "--max-minutes",
            "30",
            "--energy",
            "-1",
            "--allow-long",
            "--strict",
            "--for",
            "2h",
        ]);
        assert_eq!(action.tool(), "dj_start");
        assert!(!action.is_read());
        let (path, body) = action.daemon_request().unwrap();
        assert_eq!(path, "/dj/start");
        let request: DjStartRequest = serde_json::from_value(body.unwrap()).unwrap();
        let expected = SteerConstraints {
            include_composers: vec!["Bach".into()],
            exclude_composers: vec!["Wagner".into()],
            include_artists: vec!["Ensemble A".into()],
            exclude_artists: vec!["Ensemble B".into()],
            include_genres: vec!["jazz".into(), "classical".into()],
            exclude_genres: vec!["pop".into()],
            periods: vec!["baroque".into()],
            exclude_periods: vec!["romantic".into()],
            decades: vec![1960],
            exclude_decades: vec![1980],
            include_keywords: vec!["piano".into()],
            exclude_keywords: vec!["vocal".into()],
            min_work_minutes: Some(3),
            max_work_minutes: Some(30),
            energy_bias: -1,
            allow_long_works: true,
            strict: true,
        };
        assert_eq!(request.zone, "Kitchen@S2");
        assert_eq!(request.constraints, expected);
        assert_eq!(
            request.steer().unwrap(),
            Some(DjSteer::Set {
                mood: None,
                constraints: expected,
                for_secs: Some(7200),
            })
        );
        let DjAction::Start(start) = action else {
            panic!("not a start")
        };
        assert_eq!(
            start.request(),
            request,
            "direct and daemon share the request"
        );
    }

    #[test]
    fn constrained_start_uses_the_shared_bounds_and_energy_conflicts() {
        for args in [
            vec!["start", "Den", "--for", "2h"],
            vec!["start", "Den", "--genre", "jazz", "--for", "8d"],
            vec!["start", "Den", "--genre", " "],
            vec!["start", "Den", "--energy", "3"],
            vec!["start", "Den", "--min-minutes", "40", "--max-minutes", "20"],
        ] {
            assert!(start_of(&args).steer().is_err(), "{args:?}");
        }
        assert!(Cli::try_parse_from(["dj", "start", "Den", "--calmer", "--brighter"]).is_err());
        assert_eq!(
            start_of(&["start", "Den", "--calmer", "--calmer"])
                .constraints
                .energy_bias,
            -2
        );
        assert!(
            start_of(&["start", "Den", "--mood", "focus", "--artist", "Ensemble A"])
                .steer()
                .unwrap()
                .is_some()
        );
        <crate::Cli as clap::CommandFactory>::command().debug_assert();
    }

    #[test]
    fn spans_read_as_people_write_them() {
        assert_eq!(parse_span("2h"), Ok(7200));
        assert_eq!(parse_span("90m"), Ok(5400));
        assert_eq!(parse_span("1h30m"), Ok(5400));
        assert_eq!(parse_span(" 1D "), Ok(86_400));
        assert_eq!(parse_span("45"), Ok(2700), "bare minutes");
        for bad in ["", "h", "2x", "1h30", "-2h"] {
            assert!(parse_span(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn genre_and_decade_flags_become_the_shared_request() {
        let req = steer_of(&[
            "steer",
            "Den",
            "--genre",
            "jazz",
            "--not-genre",
            "pop",
            "--decade",
            "60s",
            "--decade",
            "1970s",
        ]);
        assert_eq!(req.constraints.include_genres, ["jazz"]);
        assert_eq!(req.constraints.exclude_genres, ["pop"]);
        assert_eq!(req.constraints.decades, [1960, 1970]);
        let not = steer_of(&[
            "steer",
            "Den",
            "--not-decade",
            "80s",
            "--not-period",
            "baroque",
        ]);
        assert_eq!(not.constraints.exclude_decades, [1980]);
        assert_eq!(not.constraints.exclude_periods, ["baroque"]);
        for bad in ["1965", "baroque", "sixties"] {
            assert!(
                Cli::try_parse_from(["dj", "steer", "Den", "--decade", bad]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn steer_flags_become_the_shared_request() {
        let req = steer_of(&[
            "steer",
            "Kitchen",
            "--mood",
            "focus",
            "--composer",
            "Bach",
            "--composer",
            "Handel",
            "--without",
            "vocal",
            "--period",
            "baroque",
            "--max-minutes",
            "30",
            "--calmer",
            "--calmer",
            "--for",
            "2h",
        ]);
        assert_eq!(req.zone, "Kitchen");
        assert_eq!(req.mood.as_deref(), Some("focus"));
        assert_eq!(req.constraints.include_composers, ["Bach", "Handel"]);
        assert_eq!(req.constraints.exclude_keywords, ["vocal"]);
        assert_eq!(req.constraints.periods, ["baroque"]);
        assert_eq!(req.constraints.max_work_minutes, Some(30));
        assert_eq!(req.constraints.energy_bias, -2);
        assert_eq!(req.for_secs, Some(7200));
        let artists = steer_of(&[
            "steer",
            "Den",
            "--artist",
            "Miles Davis",
            "--not-artist",
            "The Beatles",
        ]);
        assert_eq!(artists.constraints.include_artists, ["Miles Davis"]);
        assert_eq!(artists.constraints.exclude_artists, ["The Beatles"]);
        assert_eq!(
            steer_of(&["steer", "Den", "--brighter"])
                .constraints
                .energy_bias,
            1
        );
        assert_eq!(
            steer_of(&["steer", "Den", "--energy", "-1"])
                .constraints
                .energy_bias,
            -1
        );
        assert_eq!(
            steer_of(&["steer", "Den", "--clear"]).steer().unwrap(),
            DjSteer::Clear
        );
        assert!(
            Cli::try_parse_from(["dj", "steer", "Den", "--calmer", "--brighter"]).is_err(),
            "calmer and brighter conflict"
        );
        let DjAction::Start(start) = parse(&["start", "Den", "--for", "2h"]) else {
            panic!("not a start")
        };
        assert!(start.request().steer().is_err(), "duration needs steering");
    }

    fn steering() -> DjSteeringDto {
        DjSteeringDto {
            source: "session".into(),
            mood: Some("focus".into()),
            session_mood: Some("focus".into()),
            constraints: SteerConstraints {
                include_composers: vec!["Bach".into()],
                exclude_keywords: vec!["vocal".into()],
                energy_bias: -1,
                ..SteerConstraints::default()
            },
            added: SteerConstraints {
                include_composers: vec!["Bach".into()],
                ..SteerConstraints::default()
            },
            expires_at: Some(1_790_007_200),
            expires_in_secs: Some(7200),
        }
    }

    #[test]
    fn why_names_every_factor() {
        let work = DjWorkDto {
            composer: "Johannes Brahms".into(),
            title: "Symphony No. 4 in E Minor, Op. 98".into(),
            performers: vec!["Sim Ensemble".into()],
            album: Some("Johannes Brahms: Works".into()),
            movements: 2,
            movement: Some(2),
            movement_title: Some("II. Andante".into()),
            minutes: Some(10),
            reason: DjReasonDto {
                summary: "Brahms not heard in 4 days".into(),
                factors: vec![
                    DjFactorDto {
                        factor: "composer_spacing".into(),
                        weight: 1400,
                    },
                    DjFactorDto {
                        factor: "energy_fit".into(),
                        weight: 850,
                    },
                ],
                relaxed: vec!["keyword".into()],
            },
        };
        let status = DjStatusDto {
            zone: "Den".into(),
            running: true,
            now: Some(work),
            next: Vec::new(),
            steering: steering(),
            problem: None,
        };
        assert_eq!(
            why_text(&status).unwrap(),
            "Johannes Brahms: Symphony No. 4 in E Minor, Op. 98 (Sim Ensemble; 10 min), \
             movement 2 of 2: II. Andante\n\
             Why: Brahms not heard in 4 days\n  \
             composer_spacing  ×1.40\n  \
             energy_fit        ×0.85\n\
             Relaxed (too few works passed): keyword\n\
             Steering: steered: focus mood, Bach only, for another 2 hours\n"
        );
        let idle = DjStatusDto {
            now: None,
            running: false,
            ..status
        };
        assert_eq!(why_text(&idle).unwrap_err().code, ErrorCode::NoDjSession);
        assert_eq!(
            statuses_text(&[idle]),
            "The DJ isn't running in any zone.\n"
        );
    }
}
