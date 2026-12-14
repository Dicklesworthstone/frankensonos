//! Explicit child output selection. Capture routing is supplied by the owner.

use std::process::Command;

use anyhow::{Context as _, ensure};

use super::super::StreamArgs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::streaming) enum Output {
    Pulse(String),
    #[cfg(unix)]
    CoreAudio(String),
}

impl Output {
    pub(in crate::streaming) fn from_args(args: &StreamArgs) -> anyhow::Result<Self> {
        #[cfg(unix)]
        if args.sync.mpv_output.is_some() {
            ensure!(
                cfg!(target_os = "macos"),
                "--mpv-output requires macOS; use --virtual-output for Linux Pulse"
            );
            return Self::coreaudio(args);
        }
        ensure!(
            cfg!(target_os = "linux") && args.format == "pulse",
            "application launch requires Linux Pulse or macOS managed mpv with --mpv-output"
        );
        let sink = args
            .virtual_output
            .as_ref()
            .context("application launch requires --virtual-output or --mpv-output")?;
        ensure!(
            args.input == format!("{sink}.monitor") && args.latency_wav.is_none(),
            "Pulse application launch requires the prepared temporary output monitor"
        );
        Ok(Self::Pulse(sink.clone()))
    }

    #[cfg(unix)]
    pub(in crate::streaming) fn parse_coreaudio_device(device: &str) -> Result<String, String> {
        let valid = device.strip_prefix("coreaudio/").is_some_and(|uid| {
            !uid.trim().is_empty()
                && uid.trim() == uid
                && uid.len() <= 1_024
                && !["auto", "default"]
                    .iter()
                    .any(|name| uid.eq_ignore_ascii_case(name))
                && !uid.chars().any(char::is_control)
        });
        if !valid {
            return Err("use an explicit coreaudio/UID from mpv --audio-device=help".into());
        }
        Ok(device.to_owned())
    }

    #[cfg(unix)]
    fn coreaudio(args: &StreamArgs) -> anyhow::Result<Self> {
        ensure!(
            args.sync.sync_launched_mpv
                && args.sync.sync_mpv.is_none()
                && !args.sync.measure_latency
                && !args.application.is_empty()
                && args.latency_wav.is_none(),
            "--mpv-output requires --sync-launched-mpv and a trailing mpv command"
        );
        ensure!(
            args.format == "avfoundation" && args.virtual_output.is_none(),
            "--mpv-output requires --format avfoundation and cannot use --virtual-output"
        );
        ensure!(
            args.sync.sync_microphone.is_none()
                && args.sync.sync_probe.is_none()
                && args.sync.measure_probe.is_none(),
            "CoreAudio launch uses a paired --sync-input; Pulse microphone and probe options are unavailable"
        );
        let paired = args.sync.sync_input.as_deref();
        ensure!(
            super::super::avfoundation_audio_input(&args.input)
                && paired.is_some_and(super::super::avfoundation_audio_input)
                && paired != Some(args.input.as_str()),
            "CoreAudio launch requires explicit --input :PROGRAM and distinct --sync-input :AGGREGATE devices"
        );
        let device = args
            .sync
            .mpv_output
            .as_deref()
            .context("missing --mpv-output")?;
        Ok(Self::CoreAudio(
            Self::parse_coreaudio_device(device).map_err(anyhow::Error::msg)?,
        ))
    }

    #[cfg(unix)]
    pub(super) fn mpv_device(&self) -> String {
        match self {
            Self::Pulse(sink) => format!("pulse/{sink}"),
            Self::CoreAudio(device) => device.clone(),
        }
    }

    pub(super) fn configure(&self, command: &mut Command) {
        match self {
            Self::Pulse(sink) => {
                command.env("PULSE_SINK", sink);
            }
            #[cfg(unix)]
            Self::CoreAudio(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;
