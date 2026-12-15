//! Crossfade through the same coordinator and action log as HTTP/MCP.

use crate::config::GlobalArgs;
use crate::remote::{Daemon, pct};
use crate::{daemon, emit};
use clap::{Args, ValueEnum};
use fsonos_api::surface::queue::{CrossfadeDto, CrossfadeRequest, CrossfadeSetDto};
use fsonos_core::policy::Client;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Setting {
    On,
    Off,
}

impl Setting {
    fn enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

#[derive(Debug, Args)]
pub struct CrossfadeArgs {
    /// A room, Room@S1 / Room@S2, here, or a single-room alias.
    #[arg(value_parser = nonblank)]
    zone: String,
    /// Explicit on/off. Omit to read; no playback or source is started.
    #[arg(value_enum)]
    enabled: Option<Setting>,
    /// Require this observed setting before changing it.
    #[arg(long, requires = "enabled", value_enum)]
    expected_enabled: Option<Setting>,
}

fn nonblank(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        Err("name a room whose group's crossfade should be read or changed".into())
    } else {
        Ok(value.to_owned())
    }
}

impl CrossfadeArgs {
    fn request(&self) -> Option<CrossfadeRequest> {
        self.enabled.map(|enabled| CrossfadeRequest {
            zone: self.zone.clone(),
            enabled: enabled.enabled(),
            expected_enabled: self.expected_enabled.map(Setting::enabled),
        })
    }
    fn read_path(&self) -> String {
        format!("/zones/{}/crossfade", pct(&self.zone))
    }
}

pub fn run(global: &GlobalArgs, args: &CrossfadeArgs) -> anyhow::Result<()> {
    if let Some(remote) = Daemon::find(global, global.daemon)? {
        return match args.request() {
            None => emit(
                global.json,
                &remote.get::<CrossfadeDto>(&args.read_path())?,
                CrossfadeDto::text,
            ),
            Some(request) => emit(
                global.json,
                &remote.post::<_, CrossfadeSetDto>("/crossfade", &request)?,
                CrossfadeSetDto::text,
            ),
        };
    }
    let dir = daemon::data_dir(global)?;
    let surface = daemon::surface(global, daemon::policy(&dir)?)?;
    match args.request() {
        None => emit(
            global.json,
            &surface.get_crossfade(&Client::Cli, &args.zone)?,
            CrossfadeDto::text,
        ),
        Some(request) => {
            let surface = daemon::with_action_log(surface, &dir, "cli");
            emit(
                global.json,
                &surface.set_crossfade(&Client::Cli, &request)?,
                CrossfadeSetDto::text,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::{CommandFactory, Parser};

    fn parsed(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(
            ["fsonos", "crossfade"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    }
    fn arguments(args: &[&str]) -> CrossfadeArgs {
        let Command::Crossfade(args) = parsed(args).unwrap().command else {
            panic!("crossfade")
        };
        args
    }
    #[test]
    fn read_is_not_an_implicit_toggle_and_room_is_one_path_segment() {
        let args = arguments(&["Room / Test@S2"]);
        assert!(args.request().is_none());
        assert_eq!(args.read_path(), "/zones/Room%20%2F%20Test%40S2/crossfade");
    }
    #[test]
    fn explicit_values_and_false_preconditions_survive_routing() {
        for (value, enabled) in [("on", true), ("off", false)] {
            let request = arguments(&["Member@S1", value, "--expected-enabled", "off"])
                .request()
                .unwrap();
            assert_eq!(request.zone, "Member@S1");
            assert_eq!(request.enabled, enabled);
            assert_eq!(request.expected_enabled, Some(false));
        }
        let cli = parsed(&[
            "Room",
            "on",
            "--json",
            "--daemon-url",
            "http://127.0.0.1:9999",
        ])
        .unwrap();
        assert!(cli.global.json);
        assert_eq!(
            cli.global.daemon_url.as_deref(),
            Some("http://127.0.0.1:9999")
        );
    }
    #[test]
    fn incomplete_or_ambiguous_requests_are_rejected() {
        for args in [
            &[][..],
            &[" "][..],
            &["Room", "toggle"][..],
            &["Room", "--expected-enabled", "on"][..],
        ] {
            assert!(parsed(args).is_err());
        }
        Cli::command().debug_assert();
    }
}
