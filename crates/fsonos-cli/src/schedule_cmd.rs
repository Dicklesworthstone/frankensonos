//! `fsonos sleep` and `fsonos schedule`: sleep timers and schedules from the
//! terminal, through the same surface as the HTTP API and the MCP tools (as
//! the house policy's `cli` client). Also the scheduler options and clock of
//! `fsonos serve`, which runs both.
//!
//! Through a running `fsonos serve` (see `crate::remote`) a sleep timer
//! fades the group out (`POST /sleep`, the `set_sleep_timer` tool); on its
//! own, or with `--direct`, the CLI sets the speaker's own timer, which
//! pauses without a fade. Schedules go to a running `fsonos serve` too,
//! which runs them, so `--daemon` reaches its schedules from another machine;
//! without one they go into the store in the data directory, where serve
//! picks them up within a second once it runs.

use chrono::{DateTime, FixedOffset};
use clap::{Args, Parser, Subcommand};
use fsonos_api::Failure;
use fsonos_api::dj::DjDirectionDto;
use fsonos_api::surface::Surface;
use fsonos_api::surface::schedules::{
    ScheduleDto, ScheduleRequest, Sleep, SleepOutcome, SleepRequest, SleepTimerDto, parse_duration,
};
use fsonos_core::clock::{Clock, SystemClock};
use fsonos_core::policy::Client;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::GlobalArgs;
use crate::remote::Daemon;

mod announcement;
mod edit;

/// `fsonos sleep [<room> [duration] [--extend <duration>] [--cancel]]`.
#[derive(Args)]
pub struct SleepArgs {
    /// Room, saved alias, all/everywhere, all@S1 or all@S2: each group pauses.
    /// Without one, every timer that runs is listed.
    pub zone: Option<String>,
    /// How long until it pauses: 45m, 1h30m, 90s, or minutes (45). Without
    /// one (and without --extend or --cancel), show the timer.
    pub duration: Option<String>,
    /// Push the running timer this much later.
    #[arg(long, value_name = "DURATION", conflicts_with = "duration")]
    pub extend: Option<String>,
    /// Cancel the timer.
    #[arg(long, conflicts_with_all = ["duration", "extend"])]
    pub cancel: bool,
}

/// `fsonos schedule ...`.
#[derive(Subcommand)]
pub enum ScheduleCommand {
    /// Add a schedule, run by `fsonos serve`:
    /// `fsonos schedule add "weekdays 07:30" dj start Kitchen`,
    /// `... "daily 08:00" dj start all@S2 --mood bright`,
    /// `... "in 45m" pause Bedroom --fade 2m`, `... "daily 22:00" volume
    /// Kitchen 15`, `... "daily 19:00" tv-input Living Room`, `... "sat 09:00" scene brunch`,
    /// `... "weekdays 08:15" say "Time to leave" --rooms Kitchen,Office`.
    Add {
        /// When: "in 45m", an RFC 3339 time, "daily 22:30", "weekdays 07:30",
        /// "weekends 09:00", "sat,sun 09:00", "mon-fri 07:00" (local time).
        when: String,
        /// What: dj start <room|alias|all> [DJ direction flags] | pause <room> [--fade <duration>] |
        /// tv-input <room> | volume <room> <0-100> | scene <name> |
        /// say <text> [--rooms <rooms>] [--voice <voice>] [--volume <0-100>] |
        /// chime <bell|beep|rise> [--rooms <rooms>] [--volume <0-100>].
        #[arg(
            required = true,
            num_args = 1..,
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        action: Vec<String>,
    },
    /// Edit an existing routine in place, preserving its owner and paused state.
    /// Read its revision with --json schedule list; put --expected-revision
    /// before the action. The new definition affects future runs only.
    Edit(edit::ScheduleEditArgs),
    /// List the schedules, with their next runs.
    List,
    /// Remove a schedule by its id.
    #[command(visible_alias = "remove")]
    Rm(ScheduleChangeArgs),
    /// Pause a schedule until resumed.
    Pause(ScheduleChangeArgs),
    /// Resume a paused schedule from its next time.
    Resume(ScheduleChangeArgs),
}

/// A stored routine, optionally bound to the version the caller reviewed.
#[derive(Args, serde::Serialize)]
pub struct ScheduleChangeArgs {
    /// Existing schedule id from schedule list.
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    id: i64,
    /// Change only this exact revision from --json schedule list. A later
    /// edit, pause/resume or claimed occurrence leaves the routine unchanged.
    #[arg(long, value_name = "REVISION", value_parser = schedule_revision)]
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_revision: Option<String>,
}

fn schedule_revision(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() || raw.len() > 4096 || raw.chars().any(char::is_control) {
        return Err("use the exact observed revision from --json schedule list".into());
    }
    Ok(raw.to_owned())
}

/// The CLI's surface: the LAN, with the data directory's policy and store.
fn surface(global: &GlobalArgs) -> Result<Surface, Failure> {
    let dir = crate::daemon::data_dir(global)?;
    let surface = crate::daemon::surface(global, crate::daemon::policy(&dir)?)?;
    Ok(crate::daemon::with_action_log(surface, &dir, "cli"))
}

/// `fsonos sleep`, directly.
pub fn sleep(global: &GlobalArgs, args: &SleepArgs) -> anyhow::Result<()> {
    let surface = surface(global)?;
    match sleep_request(args)? {
        None => {
            let timers = surface.sleep_timers(&Client::Cli, args.zone.as_deref())?;
            crate::emit(global.json, &timers, |t| {
                timers_text(args.zone.as_deref(), t)
            })
        }
        Some(req) => {
            let timers = surface.set_sleep_timers(&Client::Cli, &req)?;
            emit_sleep_outcome(global.json, &timers)
        }
    }
}

/// What `fsonos sleep` asks for: a timer set, extended or cancelled; `None`
/// to show the timers. A change names its room or room set.
pub fn sleep_request(args: &SleepArgs) -> Result<Option<SleepRequest>, Failure> {
    let (duration, extend) = match (&args.duration, &args.extend) {
        (_, Some(by)) => (Some(by.clone()), true),
        (Some(after), None) => (Some(after.clone()), false),
        (None, None) if !args.cancel => return Ok(None),
        (None, None) => (None, false),
    };
    let zone = args.zone.clone().ok_or_else(|| {
        Failure::invalid("name the room or room set whose sleep timers to change").with_hint(
            "fsonos sleep Bedroom 45m; fsonos sleep all 45m; fsonos sleep alone lists the timers.",
        )
    })?;
    Ok(Some(SleepRequest {
        zone,
        duration,
        extend,
        cancel: args.cancel,
        expected_revision: None,
    }))
}

/// The timer `zone`'s group runs, or every timer that runs; or that none
/// does.
pub fn timers_text(zone: Option<&str>, timers: &[SleepTimerDto]) -> String {
    if timers.is_empty() {
        return match zone {
            Some(zone) => format!("no sleep timer runs in {zone}'s group\n"),
            None => "no sleep timers run\n".to_owned(),
        };
    }
    let mut text = String::new();
    for timer in timers {
        text.push_str(&timer.done);
        text.push('\n');
    }
    text
}

/// Print every timer result before reporting incomplete delivery. A partial
/// extension or cancellation must never be replayed as a whole room set.
pub fn emit_sleep_outcome(json: bool, outcome: &SleepOutcome) -> anyhow::Result<()> {
    crate::emit(json, outcome, SleepOutcome::text)?;
    if !outcome.complete() {
        anyhow::bail!(
            "sleep timer change incomplete; inspect each group's timer before another command; do not replay the batch"
        );
    }
    Ok(())
}

/// `fsonos schedule ...`.
pub fn schedule(global: &GlobalArgs, command: &ScheduleCommand) -> anyhow::Result<()> {
    let daemon = || Daemon::find(global, global.daemon);
    let line = |d: &ScheduleDto| format!("{}\n", d.line());
    match command {
        ScheduleCommand::Edit(args) => edit::run(global, args),
        ScheduleCommand::Add { when, action } => {
            let req = schedule_request(when, action)?;
            let added: ScheduleDto = match daemon()? {
                Some(daemon) => daemon.post("/schedules", &req)?,
                None => surface(global)?.add_schedule(&Client::Cli, &req)?,
            };
            crate::emit(global.json, &added, |d: &ScheduleDto| {
                format!("added {}\n", d.line())
            })
        }
        ScheduleCommand::List => {
            let schedules: Vec<ScheduleDto> = match daemon()? {
                Some(daemon) => daemon.get("/schedules")?,
                None => surface(global)?.schedules(&Client::Cli)?,
            };
            crate::emit(global.json, &schedules, |all: &Vec<ScheduleDto>| {
                if all.is_empty() {
                    "no schedules\n".to_string()
                } else {
                    all.iter().map(&line).collect()
                }
            })
        }
        ScheduleCommand::Rm(args) => {
            let removed: ScheduleDto = match daemon()? {
                Some(daemon) => daemon.post("/schedules/remove", args)?,
                None => surface(global)?.remove_schedule_if_current(
                    &Client::Cli,
                    args.id,
                    args.expected_revision.as_deref(),
                )?,
            };
            crate::emit(global.json, &removed, |d: &ScheduleDto| {
                format!("removed {}\n", d.line())
            })
        }
        ScheduleCommand::Pause(args) | ScheduleCommand::Resume(args) => {
            let paused = matches!(command, ScheduleCommand::Pause(_));
            let path = if paused {
                "/schedules/pause"
            } else {
                "/schedules/resume"
            };
            let schedule: ScheduleDto = match daemon()? {
                Some(daemon) => daemon.post(path, args)?,
                None => surface(global)?.pause_schedule_if_current(
                    &Client::Cli,
                    args.id,
                    paused,
                    args.expected_revision.as_deref(),
                )?,
            };
            crate::emit(global.json, &schedule, line)
        }
    }
}

/// Take `--flag <value>` out of `words`.
fn take_option(words: &mut Vec<&str>, flag: &str) -> Result<Option<String>, Failure> {
    let Some(i) = words.iter().position(|w| *w == flag) else {
        return Ok(None);
    };
    let value = words
        .get(i + 1)
        .map(ToString::to_string)
        .ok_or_else(|| Failure::invalid(format!("{flag} needs a value")))?;
    words.drain(i..=i + 1);
    Ok(Some(value))
}

/// The request `fsonos schedule add <when> <action...>` stands for: `dj
/// start <room> [DJ direction flags]`, `pause <room> [--fade <duration>]`,
/// `tv-input <room>`, `volume <room> <0-100>`, or `scene [apply] <name>`. A room or scene
/// name may be several words. Speech and chimes use the same options as
/// the immediate `say` and `chime` commands.
pub fn schedule_request(when: &str, action: &[String]) -> Result<ScheduleRequest, Failure> {
    if action
        .first()
        .is_some_and(|word| matches!(word.as_str(), "say" | "chime"))
    {
        return announcement::request(when, action);
    }
    if action.first().is_some_and(|word| word == "dj")
        && action.get(1).is_some_and(|word| word == "start")
    {
        return scheduled_dj(when, &action[2..]);
    }
    let mut words: Vec<&str> = action.iter().map(String::as_str).collect();
    let mood = take_option(&mut words, "--mood")?;
    let fade_secs = take_option(&mut words, "--fade")?
        .map(|raw| {
            parse_duration(&raw)
                .and_then(|d| u32::try_from(d.as_secs()).ok())
                .ok_or_else(|| {
                    Failure::invalid(format!("--fade {raw:?} is not a duration"))
                        .with_hint("Write it like 30s or 2m.")
                })
        })
        .transpose()?;
    let req = |action: &str, zone: Option<String>, scene: Option<String>| ScheduleRequest {
        when: when.to_string(),
        action: action.to_string(),
        zone,
        scene,
        mood: mood.clone(),
        direction: None,
        announcement: None,
        volume: None,
        fade_secs,
    };
    let named = |words: &[&str]| Some(words.join(" "));
    match words.as_slice() {
        ["tv-input" | "tv" | "spdif", room @ ..]
            if !room.is_empty() && !room.iter().any(|w| w.starts_with("--")) =>
        {
            let request = req("tv_input", named(room), None);
            request.validate()?;
            Ok(request)
        }
        ["pause", room @ ..] if !room.is_empty() => Ok(req("pause", named(room), None)),
        ["volume", room @ .., level] if !room.is_empty() => {
            let volume = level.parse::<i64>().map_err(|_| {
                Failure::invalid(format!("volume {level:?} is not a level"))
                    .with_hint("End with the level, 0 to 100: volume Kitchen 15.")
            })?;
            Ok(ScheduleRequest {
                volume: Some(volume),
                ..req("volume", named(room), None)
            })
        }
        ["scene", "apply", name @ ..] | ["scene" | "apply-scene", name @ ..]
            if !name.is_empty() =>
        {
            Ok(req("apply_scene", None, named(name)))
        }
        _ => Err(Failure::invalid(format!(
            "{:?} is not something a schedule can do",
            action.join(" ")
        ))
        .with_hint(
            "Use: dj start <room> | tv-input <room> | pause <room> [--fade 2m] | volume <room> <0-100> | \
             scene <name> | say <text> [--rooms <rooms>] | chime <bell|beep|rise>.",
        )),
    }
}

/// Share the immediate DJ's complete constraint vocabulary, including
/// repeated names and comma-containing artists. Room words remain joinable
/// for the schedule command's existing unquoted multi-word targets.
#[derive(Parser)]
#[command(
    name = "dj start",
    disable_help_flag = true,
    disable_version_flag = true
)]
struct ScheduledDj {
    /// A room, alias, all, or all@S1 / all@S2; each selected group starts once.
    #[arg(required = true, num_args = 1..)]
    room: Vec<String>,
    #[arg(long)]
    mood: Option<String>,
    #[command(flatten)]
    constraints: crate::dj_cmd::ConstraintArgs,
    #[arg(long = "for", value_name = "SPAN", value_parser = crate::dj_cmd::parse_span)]
    for_secs: Option<u64>,
    /// Clear previous session steering each time the schedule runs.
    #[arg(long, conflicts_with = "mood")]
    automatic: bool,
}

fn scheduled_dj(when: &str, words: &[String]) -> Result<ScheduleRequest, Failure> {
    let parsed = ScheduledDj::try_parse_from(
        std::iter::once("dj start").chain(words.iter().map(String::as_str)),
    )
    .map_err(|error| {
        Failure::invalid(error.to_string()).with_hint(
            "Use dj start <room> --genre jazz --artist 'Miles Davis' --for 2h, or --automatic.",
        )
    })?;
    let constraints = parsed.constraints.constraints();
    if parsed.automatic && (!constraints.is_empty() || parsed.for_secs.is_some()) {
        return Err(Failure::invalid(
            "--automatic cannot be combined with DJ constraints or --for",
        ));
    }
    let direction = (parsed.automatic || !constraints.is_empty() || parsed.for_secs.is_some())
        .then_some(DjDirectionDto {
            constraints,
            for_secs: parsed.for_secs,
        });
    let request = ScheduleRequest {
        when: when.to_owned(),
        action: "dj_start".into(),
        zone: Some(parsed.room.join(" ")),
        mood: parsed.mood,
        direction,
        ..ScheduleRequest::default()
    };
    request.validate()?;
    Ok(request)
}

/// `fsonos serve`'s scheduler settings; hidden, for the e2e tests.
#[derive(Debug, Clone, Default, Args)]
pub struct SchedulerArgs {
    /// Read the time from this file (an RFC 3339 instant) instead of the
    /// system clock, so a test can move the daemon's time.
    #[arg(long, hide = true, value_name = "FILE")]
    pub clock_file: Option<PathBuf>,
    /// How long a sleep timer fades out (default 2m).
    #[arg(long, hide = true, value_name = "DURATION", value_parser = duration_arg)]
    pub sleep_fade: Option<Duration>,
}

fn duration_arg(raw: &str) -> Result<Duration, String> {
    parse_duration(raw).ok_or_else(|| format!("{raw:?} is not a duration (2m, 90s)"))
}

impl SchedulerArgs {
    /// The daemon's clock.
    #[must_use]
    pub fn clock(&self) -> Box<dyn Clock> {
        match &self.clock_file {
            Some(path) => Box::new(FileClock(path.clone())),
            None => Box::new(SystemClock),
        }
    }

    /// The daemon's sleep timers, kept in `data_dir` across a restart.
    #[must_use]
    pub fn sleep(&self, data_dir: &Path) -> Sleep {
        self.sleep_fade
            .map_or_else(Sleep::default, Sleep::with_fade)
            .saved_in(data_dir.join(fsonos_api::surface::schedules::SLEEP_FILE))
    }
}

/// The time an RFC 3339 instant in a file says, read on every call; the
/// system clock while the file is missing or unreadable.
pub struct FileClock(pub PathBuf);

impl Clock for FileClock {
    fn now(&self) -> DateTime<FixedOffset> {
        // A writer may be rewriting the file in place: a read that finds it
        // empty or cut short is tried again before the system clock stands
        // in, so the time never jumps back to the host's mid-write.
        for _ in 0..10 {
            if let Some(at) = std::fs::read_to_string(&self.0)
                .ok()
                .and_then(|text| DateTime::parse_from_rfc3339(text.trim()).ok())
            {
                return at;
            }
            if !self.0.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        SystemClock.now()
    }

    /// The file's time: the e2e harness moves it, and how long the music
    /// played moves with it.
    fn elapsed_secs(&self) -> i64 {
        self.now().timestamp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsonos_api::ErrorCode;

    #[test]
    fn schedule_changes_accept_exact_revisions_and_keep_id_only_commands() {
        for action in ["pause", "resume", "rm", "remove"] {
            for revision in [None, Some("schedule-v1-observed")] {
                let mut words = vec!["fsonos", "schedule", action, "7"];
                if let Some(revision) = revision {
                    words.extend(["--expected-revision", revision]);
                }
                let cli = crate::Cli::try_parse_from(words).unwrap();
                let crate::Command::Schedule { action } = cli.command else {
                    panic!("expected schedule command");
                };
                let (ScheduleCommand::Pause(args)
                | ScheduleCommand::Resume(args)
                | ScheduleCommand::Rm(args)) = action
                else {
                    panic!("expected schedule change");
                };
                assert_eq!(args.id, 7);
                assert_eq!(args.expected_revision.as_deref(), revision);
                let request = serde_json::to_value(&args).unwrap();
                assert_eq!(
                    request.get("expected_revision").is_some(),
                    revision.is_some()
                );
            }
            for revision in ["", " ", "observed\nrevision"] {
                assert!(
                    crate::Cli::try_parse_from([
                        "fsonos",
                        "schedule",
                        action,
                        "7",
                        "--expected-revision",
                        revision,
                    ])
                    .is_err()
                );
            }
            assert!(crate::Cli::try_parse_from(["fsonos", "schedule", action, "0"]).is_err());
        }
    }

    #[test]
    fn sleep_without_a_room_lists_and_a_change_names_one() {
        let args = |zone: Option<&str>, duration: Option<&str>, cancel: bool| SleepArgs {
            zone: zone.map(String::from),
            duration: duration.map(String::from),
            extend: None,
            cancel,
        };
        assert!(sleep_request(&args(None, None, false)).unwrap().is_none());
        let err = sleep_request(&args(None, None, true)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument, "{err:?}");
        let set = sleep_request(&args(Some("Bedroom"), Some("45m"), false))
            .unwrap()
            .unwrap();
        assert_eq!(set.zone, "Bedroom");
        assert_eq!(timers_text(None, &[]), "no sleep timers run\n");
        assert_eq!(
            timers_text(Some("Bedroom"), &[]),
            "no sleep timer runs in Bedroom's group\n"
        );
    }

    #[test]
    fn sleep_room_sets_keep_the_selector_for_set_extend_cancel_and_reads() {
        for zone in ["downstairs", "all", "everywhere", "all@S1", "all@S2"] {
            for (duration, extend, cancel) in [
                (Some("45m"), None, false),
                (None, Some("15m"), false),
                (None, None, true),
                (None, None, false),
            ] {
                let args = SleepArgs {
                    zone: Some(zone.into()),
                    duration: duration.map(String::from),
                    extend: extend.map(String::from),
                    cancel,
                };
                let request = sleep_request(&args).unwrap();
                if duration.is_none() && extend.is_none() && !cancel {
                    assert!(request.is_none());
                } else {
                    let request = request.unwrap();
                    assert_eq!(request.zone, zone);
                    assert_eq!(request.duration.as_deref(), duration.or(extend));
                    assert_eq!(request.extend, extend.is_some());
                    assert_eq!(request.cancel, cancel);
                    assert!(request.expected_revision.is_none());
                    request.change().unwrap();
                }
            }
        }
    }

    #[test]
    fn a_partial_sleep_receipt_exits_unsuccessfully_after_emitting_its_results() {
        let outcome: SleepOutcome = serde_json::from_value(serde_json::json!({
            "done": "one group accepted its timer", "complete": false, "changed": true,
            "applied": [{"household": "S1", "coordinator": "fixture-kitchen", "timer": {
                "zone": "Kitchen", "ends": "2026-11-22T23:15:00Z", "remaining_secs": 2700,
                "fades": true, "fading": false, "done": "Kitchen pauses in 45m", "changed": true
            }}],
            "failed": [{"household": "S2", "coordinator": "fixture-den", "zone": "Den", "error": {
                "code": "UPNP_FAULT", "detail": "timer refused", "hint": "Read the timer.",
                "suggestions": [], "retryable": false
            }}]
        }))
        .unwrap();
        let error = emit_sleep_outcome(true, &outcome).unwrap_err();
        assert!(error.to_string().contains("sleep timer change incomplete"));
        assert!(error.to_string().contains("do not replay the batch"));
        assert!(outcome.text().contains("Kitchen"));
        assert!(outcome.text().contains("Den"));
    }

    fn add(when: &str, words: &str) -> Result<ScheduleRequest, Failure> {
        let words: Vec<String> = words.split(' ').map(String::from).collect();
        schedule_request(when, &words)
    }

    #[test]
    fn schedule_actions_read_as_people_say_them() {
        let dj = add("weekdays 07:30", "dj start Living Room --mood bright").unwrap();
        assert_eq!(
            (dj.action.as_str(), dj.zone.as_deref(), dj.mood.as_deref()),
            ("dj_start", Some("Living Room"), Some("bright"))
        );
        assert_eq!(dj.when, "weekdays 07:30");
        assert!(
            dj.direction.is_none(),
            "old mood-only commands keep their behavior"
        );
        let pause = add("in 45m", "pause --fade 2m Bedroom").unwrap();
        assert_eq!(
            (
                pause.action.as_str(),
                pause.zone.as_deref(),
                pause.fade_secs
            ),
            ("pause", Some("Bedroom"), Some(120))
        );
        for phrase in [
            "tv-input Living Room@S2",
            "tv Living Room@S2",
            "spdif Living Room@S2",
        ] {
            let tv = add("daily 19:00", phrase).unwrap();
            assert_eq!(tv.action, "tv_input", "{phrase}");
            assert_eq!(tv.zone.as_deref(), Some("Living Room@S2"), "{phrase}");
        }
        for bad in [
            "tv-input",
            "spdif",
            "tv-input Living Room --fade 15s",
            "tv-input Den --volume 15",
        ] {
            assert!(add("daily 19:00", bad).is_err(), "{bad}");
        }
        let volume = add("daily 22:00", "volume Living Room 15").unwrap();
        assert_eq!(
            (volume.zone.as_deref(), volume.volume),
            (Some("Living Room"), Some(15))
        );
        for words in [
            "scene dinner party",
            "scene apply dinner party",
            "apply-scene dinner party",
        ] {
            let scene = add("sat 09:00", words).unwrap();
            assert_eq!(
                (scene.action.as_str(), scene.scene.as_deref()),
                ("apply_scene", Some("dinner party"))
            );
        }
    }

    #[test]
    fn scheduled_dj_keeps_full_constraints_names_and_a_relative_lifetime() {
        let words = [
            "dj",
            "start",
            "Living",
            "Room@S2",
            "--mood",
            "bright",
            "--artist",
            "Earth, Wind & Fire",
            "--artist",
            "Miles Davis",
            "--genre",
            "jazz",
            "--not-genre",
            "pop",
            "--composer",
            "Bach",
            "--not-composer",
            "Wagner",
            "--not-artist",
            "Other artist",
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
            "40",
            "--energy",
            "-1",
            "--allow-long",
            "--for",
            "2h",
        ]
        .map(String::from);
        let request = schedule_request("weekdays 07:30", &words).unwrap();
        assert_eq!(request.zone.as_deref(), Some("Living Room@S2"));
        assert_eq!(request.mood.as_deref(), Some("bright"));
        let direction = request.direction.unwrap();
        assert_eq!(direction.for_secs, Some(7200));
        assert_eq!(
            direction.constraints,
            fsonos_api::dj::SteerConstraints {
                include_composers: vec!["Bach".into()],
                exclude_composers: vec!["Wagner".into()],
                include_artists: vec!["Earth, Wind & Fire".into(), "Miles Davis".into()],
                exclude_artists: vec!["Other artist".into()],
                include_genres: vec!["jazz".into()],
                exclude_genres: vec!["pop".into()],
                periods: vec!["baroque".into()],
                exclude_periods: vec!["romantic".into()],
                decades: vec![1960],
                exclude_decades: vec![1980],
                include_keywords: vec!["piano".into()],
                exclude_keywords: vec!["vocal".into()],
                min_work_minutes: Some(3),
                max_work_minutes: Some(40),
                energy_bias: -1,
                allow_long_works: true,
                strict: false,
            }
        );
        let automatic = add("daily 07:30", "dj start Kitchen --automatic").unwrap();
        assert_eq!(automatic.direction, Some(DjDirectionDto::default()));
        assert!(automatic.mood.is_none());
    }

    #[test]
    fn invalid_scheduled_directions_fail_before_daemon_selection() {
        for words in [
            "dj start Kitchen --automatic --genre jazz",
            "dj start Kitchen --automatic --mood calm",
            "dj start Kitchen --automatic --for 2h",
            "dj start Kitchen --for 2h",
            "dj start Kitchen --genre jazz --for 0s",
            "dj start Kitchen --genre jazz --for 8d",
            "dj start Kitchen --energy 3",
            "dj start Kitchen --min-minutes 40 --max-minutes 20",
            "dj start Kitchen --unknown jazz",
            "dj start Kitchen --calmer --brighter",
        ] {
            assert_eq!(
                add("weekdays 07:30", words).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{words}"
            );
        }
    }

    #[test]
    fn a_schedule_that_does_not_parse_says_so() {
        for words in [
            "reboot Kitchen",
            "dj start",
            "pause",
            "volume Kitchen loud",
            "volume 15",
            "pause Kitchen --fade",
            "pause Kitchen --fade soon",
            "scene",
        ] {
            assert_eq!(
                add("in 5m", words).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{words}"
            );
        }
    }

    #[test]
    fn a_file_clock_reads_its_file_and_falls_back_to_the_system() {
        let dir = std::env::temp_dir().join(format!("fsonos-file-clock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clock");
        let clock = FileClock(path.clone());
        let before = SystemClock.now();
        assert!(clock.now() >= before);
        std::fs::write(&path, "2026-10-08T21:00:00-04:00\n").unwrap();
        assert_eq!(clock.now().to_rfc3339(), "2026-10-08T21:00:00-04:00");
        std::fs::write(&path, "not a time").unwrap();
        assert!(clock.now() >= before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
