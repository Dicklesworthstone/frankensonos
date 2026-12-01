//! Run the walkthrough against a single, explicitly selected controller.

use super::{Prompt, SetupArgs, Step, StepOutcome, households_line, judge_checks, walk};
use crate::config::GlobalArgs;
use crate::doctor::remote::Report;
use crate::remote::Daemon;
use crate::setup_spotify;
use fsonos_core::doctor::Status;
use std::process::ExitCode;

pub(super) fn run(
    daemon: &Daemon,
    global: &GlobalArgs,
    args: &SetupArgs,
    prompt: Option<&Prompt>,
) -> anyhow::Result<ExitCode> {
    let mut report = Report::from_daemon(daemon, None)?;
    walk(global.json, prompt, |step, retry| {
        if retry {
            report = Report::from_daemon(daemon, None)?;
        }
        let outcome = match step {
            Step::SpotifyLogin if args.skip_spotify => {
                StepOutcome::new(step, Status::Skip, "skipped (--skip-spotify)")
            }
            Step::SpotifyLogin => setup_spotify::verdict(
                setup_spotify::sign_in_on_daemon(daemon, &args.serve, prompt),
                &args.serve.spotify_redirect_uri,
            ),
            Step::TestPlay if args.test_play.is_none() => {
                StepOutcome::new(step, Status::Skip, "no test playback requested")
            }
            Step::TestPlay => StepOutcome::new(
                step, Status::Fail, "Run setup --test-play on the daemon host to test its speakers.",
            ),
            Step::NextSteps => StepOutcome::new(
                step,
                Status::Pass,
                "The selected daemon is running. Use fsonos rooms and fsonos now-playing with the same daemon selection.",
            ),
            _ => {
                let mut outcome = judge_checks(step, report.results());
                if step == Step::Households && outcome.status == Status::Pass
                    && let Ok(rooms) = daemon.get("/rooms")
                {
                    outcome.summary = households_line(rooms);
                }
                outcome
            }
        };
        Ok(outcome)
    })
}
