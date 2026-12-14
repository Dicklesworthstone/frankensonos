//! Local process controls. These commands never discover or mutate speakers;
//! the exact session's owner performs cancellation and playback restoration.

use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Context as _, bail};

use super::session::{self, Phase, Status};
use crate::config::GlobalArgs;

#[derive(Debug, clap::Args)]
pub struct SessionsArgs {
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Read one local session, or list sessions and their retained outcomes.
    Status {
        /// Exact session id printed by stream; omit to list sessions.
        id: Option<String>,
    },
    /// Request cancellation of one session; cleanup continues in its owner.
    Stop {
        /// Exact session id; this never signals a saved process id.
        id: String,
    },
}

pub(super) fn require_local(global: &GlobalArgs) -> anyhow::Result<()> {
    if global.daemon || global.daemon_url.is_some() {
        bail!(
            "audio capture and session control run on this computer; remove --daemon/--daemon-url"
        );
    }
    Ok(())
}

pub(super) fn data_dir(global: &GlobalArgs) -> anyhow::Result<PathBuf> {
    global
        .data_dir()
        .context("cannot locate local stream sessions; pass --data-dir")
}

pub(super) fn run(global: &GlobalArgs, args: &SessionsArgs) -> anyhow::Result<()> {
    require_local(global)?;
    let directory = data_dir(global)?;
    match &args.action {
        Some(Action::Stop { id }) => {
            let status = session::stop(&directory, id)
                .context("request a clean stop from the local stream owner")?;
            emit(global.json, &status)
        }
        Some(Action::Status { id: Some(id) }) => {
            let status = session::status(&directory, id).context("read local stream session")?;
            emit(global.json, &status)
        }
        None | Some(Action::Status { id: None }) => {
            let statuses = session::list(&directory).context("list local stream sessions")?;
            crate::emit(global.json, &statuses, |statuses| {
                if statuses.is_empty() {
                    return "No local stream sessions.\n".into();
                }
                statuses.iter().map(text).collect()
            })
        }
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Preparing => "preparing",
        Phase::Streaming => "streaming",
        Phase::Stopping => "stopping (cleanup not yet confirmed)",
        Phase::Completed => "completed",
        Phase::Failed => "failed",
        Phase::Unavailable => "unavailable (final outcome unknown)",
    }
}

fn text(status: &Status) -> String {
    let mut text = format!(
        "{}  {}  {}\n",
        status.id,
        status.room,
        phase_name(status.phase)
    );
    if let Some(outcome) = &status.outcome {
        text.push_str(match outcome.playback_restored {
            Some(true) => "  Previous playback restored.\n",
            Some(false) => "  Previous playback was not fully restored.\n",
            None if !outcome.playback_attempted => "  Playback was not dispatched.\n",
            None => "  Playback restoration is unconfirmed.\n",
        });
        if let Some(detail) = &outcome.restoration_detail {
            let _ = writeln!(text, "  {detail}");
        }
        for error in &outcome.errors {
            let _ = writeln!(text, "  {error}");
        }
    }
    text
}

pub(super) fn emit(json: bool, status: &Status) -> anyhow::Result<()> {
    crate::emit(json, status, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        global: GlobalArgs,
        #[command(subcommand)]
        command: Command,
    }

    #[derive(clap::Subcommand)]
    enum Command {
        Stream(super::super::StreamArgs),
        Streams(SessionsArgs),
    }

    #[test]
    fn session_controls_keep_room_and_application_arguments_unchanged() {
        let parsed = Cli::try_parse_from(["fsonos", "stream", "stop"]).unwrap();
        assert!(matches!(parsed.command, Command::Stream(args) if args.room == "stop"));
        let parsed = Cli::try_parse_from([
            "fsonos",
            "stream",
            "status",
            "--virtual-output",
            "movie",
            "--",
            "mpv",
            "movie.mkv",
        ])
        .unwrap();
        assert!(matches!(parsed.command, Command::Stream(args)
            if args.room == "status" && args.application == ["mpv", "movie.mkv"]));
        assert!(Cli::try_parse_from(["fsonos", "streams"]).is_ok());
        assert!(Cli::try_parse_from(["fsonos", "streams", "status"]).is_ok());
        assert!(Cli::try_parse_from(["fsonos", "streams", "stop"]).is_err());
    }

    #[test]
    fn globals_work_before_and_after_session_commands() {
        let before = Cli::try_parse_from([
            "fsonos",
            "--json",
            "--data-dir",
            "/tmp/audio",
            "streams",
            "status",
            "abc",
        ])
        .unwrap();
        let after = Cli::try_parse_from([
            "fsonos",
            "streams",
            "stop",
            "abc",
            "--json",
            "--data-dir",
            "/tmp/audio",
        ])
        .unwrap();
        for parsed in [before, after] {
            assert!(parsed.global.json);
            assert_eq!(parsed.global.data_dir, Some(PathBuf::from("/tmp/audio")));
        }
    }

    #[test]
    fn selected_daemon_never_falls_back_to_local_session_control() {
        let parsed = Cli::try_parse_from([
            "fsonos",
            "--daemon-url",
            "http://127.0.0.1:8099",
            "streams",
        ])
        .unwrap();
        assert!(require_local(&parsed.global).is_err());
    }

    #[test]
    fn a_stop_receipt_does_not_claim_restoration() {
        let status = Status {
            id: "session".into(),
            room: "Room".into(),
            phase: Phase::Stopping,
            process_id: 1,
            started_at: 0,
            stop_requested: true,
            outcome: None,
        };
        let output = text(&status);
        assert!(output.contains("cleanup not yet confirmed"));
        assert!(!output.contains("Previous playback restored"));
    }
}
