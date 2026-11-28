//! Capture selection and timestamp-preserving pairing, without audio-server writes.

use anyhow::{bail, ensure};
use std::str::FromStr;

use super::StreamArgs;

// Pulse supplies latency-adjusted wall-clock timestamps. Keep their relative
// origin with -isync; independently resetting each input to zero invents lag.
// Resample on that common timeline before assigning reference=left, mic=right.
const PULSE_PAIR_FILTER: &str = include_str!("pulse_pair.filter");

/// One-based channel numbers as shown in Audio MIDI Setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChannelPair {
    reference: u8,
    microphone: u8,
}

impl FromStr for ChannelPair {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (reference, microphone) = value
            .split_once(',')
            .ok_or("provide reference,microphone as two channel numbers (for example 1,3)")?;
        let number = |part: &str| {
            part.parse::<u8>()
                .ok()
                .filter(|n| (1..=64).contains(n))
                .ok_or("channel numbers must be in 1..=64")
        };
        let reference = number(reference)?;
        let microphone = number(microphone)?;
        if reference == microphone {
            return Err("select separate reference and microphone channels");
        }
        Ok(Self {
            reference,
            microphone,
        })
    }
}

impl ChannelPair {
    fn filter(self) -> String {
        // channelmap fails on an absent input channel instead of filling it with silence.
        format!(
            "channelmap=map={}-0|{}-1:channel_layout=stereo",
            self.reference - 1,
            self.microphone - 1
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Input {
    Paired {
        format: String,
        source: String,
        channels: Option<ChannelPair>,
    },
    PulsePair {
        reference: String,
        microphone: String,
    },
}

impl Input {
    /// Validation precedes mpv connection, speaker changes and microphone I/O.
    pub(super) fn from_args(args: &StreamArgs) -> anyhow::Result<Option<Self>> {
        let paired = args.sync.sync_input.as_deref();
        let microphone = args.sync.sync_microphone.as_deref();
        if args.sync.sync_channels.is_some() {
            let audio_device = |device: &str| {
                device.strip_prefix(':').is_some_and(|name| {
                    !name.trim().is_empty() && name != "default" && !name.contains(':')
                })
            };
            ensure!(
                args.format == "avfoundation"
                    && audio_device(&args.input)
                    && paired.is_some_and(audio_device)
                    && paired != Some(args.input.as_str()),
                "--sync-channels requires --format avfoundation, --input :PROGRAM and a distinct --sync-input :AGGREGATE"
            );
        }
        ensure!(
            !(args.sync.measure_latency
                && (args.sync.sync_mpv.is_some() || args.sync.sync_launched_mpv)),
            "choose measurement-only or mpv correction, not both"
        );
        ensure!(
            !args.sync.sync_launched_mpv
                || (cfg!(target_os = "linux")
                    && args.format == "pulse"
                    && args.sync.sync_mpv.is_none()
                    && args.virtual_output.is_some()
                    && !args.application.is_empty()),
            "--sync-launched-mpv requires Linux Pulse, --virtual-output and a trailing mpv command; it cannot use --sync-mpv"
        );
        ensure!(
            args.sync.measure_timeout.is_none_or(|seconds| {
                args.sync.measure_latency && (10..=600).contains(&seconds)
            }),
            "--measure-timeout requires measurement-only and 10..600 seconds"
        );
        ensure!(
            !args.sync.measure_latency || args.sync.sync_base_delay == 0.0,
            "measurement-only does not accept an mpv baseline"
        );
        if paired.is_none() && microphone.is_none() {
            ensure!(
                args.sync.sync_mpv.is_none()
                    && !args.sync.sync_launched_mpv
                    && !args.sync.measure_latency,
                "measurement or correction requires --sync-input or --sync-microphone"
            );
            return Ok(None);
        }
        ensure!(
            args.sync.sync_mpv.is_some()
                || args.sync.sync_launched_mpv
                || args.sync.measure_latency,
            "capture requires --sync-mpv, --sync-launched-mpv or --measure-latency"
        );
        ensure!(
            args.latency_wav.is_none(),
            "live capture conflicts with --latency-wav"
        );
        match (paired, microphone) {
            (Some(source), None) => {
                ensure!(
                    !source.trim().is_empty() && !source.contains('\0'),
                    "--sync-input must name a paired local capture source"
                );
                ensure!(
                    matches!(args.format.as_str(), "pulse" | "avfoundation" | "alsa"),
                    "live synchronization supports local pulse, avfoundation or alsa capture"
                );
                Ok(Some(Self::Paired {
                    format: args.format.clone(),
                    source: source.to_owned(),
                    channels: args.sync.sync_channels,
                }))
            }
            (None, Some(microphone)) => {
                ensure!(
                    cfg!(target_os = "linux") && args.format == "pulse",
                    "--sync-microphone requires Linux --format pulse; use --sync-input for a pre-paired source elsewhere"
                );
                Self::pulse_pair(&args.input, microphone).map(Some)
            }
            _ => bail!("choose only one of --sync-input and --sync-microphone"),
        }
    }

    fn pulse_pair(reference: &str, microphone: &str) -> anyhow::Result<Self> {
        // Defaults can move independently between the encoder and capture.
        // Numeric indices can be recycled after a source is unplugged.
        ensure!(
            named_source(reference)
                && reference
                    .strip_suffix(".monitor")
                    .is_some_and(|sink| !sink.is_empty()),
            "pairing requires --input to name the exact .monitor source sent to Sonos (not @DEFAULT_MONITOR@)"
        );
        ensure!(
            named_source(microphone)
                && !microphone.ends_with(".monitor")
                && microphone != reference,
            "--sync-microphone must name a distinct microphone source, not a default, index or monitor"
        );
        Ok(Self::PulsePair {
            reference: reference.to_owned(),
            microphone: microphone.to_owned(),
        })
    }

    pub(super) fn arguments(&self) -> Vec<String> {
        match self {
            Self::Paired {
                format,
                source,
                channels,
            } => {
                let mut args = vec!["-f".into(), format.clone(), "-i".into(), source.clone()];
                if let Some(channels) = channels {
                    args.extend(["-af".into(), channels.filter()]);
                }
                args
            }
            Self::PulsePair {
                reference,
                microphone,
            } => {
                let mut args = vec!["-copyts".into(), "-start_at_zero".into()];
                for (index, source) in [reference, microphone].into_iter().enumerate() {
                    if index == 1 {
                        args.extend(["-isync".into(), "0".into()]);
                    }
                    args.extend([
                        "-thread_queue_size".into(),
                        "64".into(),
                        "-f".into(),
                        "pulse".into(),
                        "-wallclock".into(),
                        "1".into(),
                        "-sample_rate".into(),
                        "48000".into(),
                        "-channels".into(),
                        "2".into(),
                        "-i".into(),
                        source.clone(),
                    ]);
                }
                args.extend([
                    "-filter_complex".into(),
                    PULSE_PAIR_FILTER.trim().into(),
                    "-map".into(),
                    "[paired]".into(),
                ]);
                args
            }
        }
    }
}

fn named_source(source: &str) -> bool {
    !source.is_empty()
        && source.len() <= 512
        && source != "default"
        && source.bytes().any(|byte| byte.is_ascii_alphabetic())
        && source
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: StreamArgs,
    }

    #[test]
    fn ordinary_streaming_has_no_measurement_input() {
        let cli = Cli::try_parse_from(["stream", "Room"]).unwrap();
        assert!(Input::from_args(&cli.args).unwrap().is_none());
    }

    #[test]
    fn microphone_and_paired_capture_are_exclusive_opt_ins() {
        for flags in [
            vec!["--sync-mpv", "/tmp/test-mpv"],
            vec!["--sync-microphone", "mic"],
            vec!["--sync-input", "paired"],
            vec![
                "--sync-mpv",
                "/tmp/test-mpv",
                "--sync-input",
                "paired",
                "--sync-microphone",
                "mic",
            ],
            vec![
                "--sync-mpv",
                "/tmp/test-mpv",
                "--sync-microphone",
                "mic",
                "--latency-wav",
                "aligned.wav",
            ],
        ] {
            let mut argv = vec!["stream", "Room"];
            argv.extend(flags);
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn existing_paired_sources_keep_their_single_input_contract() {
        for format in ["pulse", "alsa", "avfoundation"] {
            let cli = Cli::try_parse_from([
                "stream",
                "Room",
                "--sync-mpv",
                "/tmp/test-mpv",
                "--sync-input",
                "paired source; not a shell",
                "--format",
                format,
            ])
            .unwrap();
            let input = Input::from_args(&cli.args).unwrap().unwrap();
            assert_eq!(
                input.arguments(),
                ["-f", format, "-i", "paired source; not a shell"]
            );
        }
    }

    #[test]
    fn aggregate_capture_selects_only_the_requested_channels_in_order() {
        let cli = Cli::try_parse_from([
            "stream",
            "Room",
            "--format",
            "avfoundation",
            "--input",
            ":BlackHole 2ch",
            "--sync-input",
            ":Room aggregate",
            "--sync-channels",
            "4,2",
            "--measure-latency",
        ])
        .unwrap();
        let args = Input::from_args(&cli.args).unwrap().unwrap().arguments();
        assert_eq!(
            args,
            [
                "-f",
                "avfoundation",
                "-i",
                ":Room aggregate",
                "-af",
                "channelmap=map=3-0|1-1:channel_layout=stereo"
            ]
        );
        for invalid in ["", "1", "0,1", "1,65", "1,1", "1,2,3", "mic,1", "1,-1"] {
            assert!(invalid.parse::<ChannelPair>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn channel_selection_requires_a_separate_audio_only_aggregate_input() {
        for (format, program, aggregate) in [
            ("pulse", ":1", ":2"),
            ("avfoundation", "@DEFAULT_MONITOR@", ":2"),
            ("avfoundation", ":1", ":1"),
            ("avfoundation", ":1", ":"),
            ("avfoundation", ":1", ":default"),
            ("avfoundation", ":1", "0:2"),
        ] {
            let cli = Cli::try_parse_from([
                "stream",
                "Room",
                "--format",
                format,
                "--input",
                program,
                "--sync-input",
                aggregate,
                "--sync-channels",
                "1,3",
                "--measure-latency",
            ])
            .unwrap();
            assert!(Input::from_args(&cli.args).is_err());
        }
        assert!(Cli::try_parse_from(["stream", "Room", "--sync-channels", "1,2"]).is_err());
    }

    #[test]
    fn automatic_pairing_is_explicit_and_linux_pulse_only() {
        for format in ["pulse", "alsa", "avfoundation"] {
            let cli = Cli::try_parse_from([
                "stream",
                "Room",
                "--sync-mpv",
                "/tmp/test-mpv",
                "--input",
                "movie.monitor",
                "--sync-microphone",
                "room_mic",
                "--format",
                format,
            ])
            .unwrap();
            assert_eq!(
                Input::from_args(&cli.args).is_ok(),
                cfg!(target_os = "linux") && format == "pulse"
            );
        }
    }

    #[test]
    fn mutable_defaults_indices_and_self_reference_are_refused() {
        for reference in [
            "",
            "default",
            "@DEFAULT_MONITOR@",
            "12",
            ".monitor",
            "microphone",
        ] {
            assert!(Input::pulse_pair(reference, "room_mic").is_err());
        }
        for microphone in [
            "",
            "default",
            "@DEFAULT_SOURCE@",
            "12",
            "movie.monitor",
            "other.monitor",
            "mic\0",
            "mic; command",
        ] {
            assert!(Input::pulse_pair("movie.monitor", microphone).is_err());
        }
        assert!(Input::pulse_pair("movie.monitor", "alsa_input.usb-example.analog-stereo").is_ok());
    }

    #[test]
    fn pairing_uses_native_timestamps_and_explicit_channel_mapping() {
        let args = Input::pulse_pair("movie.monitor", "room_mic")
            .unwrap()
            .arguments();
        let inputs: Vec<_> = args
            .windows(2)
            .filter(|pair| pair[0] == "-i")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(inputs, ["movie.monitor", "room_mic"]);
        assert_eq!(&args[..2], ["-copyts", "-start_at_zero"]);
        let sync = args.iter().position(|arg| arg == "-isync").unwrap();
        assert_eq!(&args[sync..sync + 2], ["-isync", "0"]);
        assert_eq!(args.iter().filter(|arg| *arg == "-wallclock").count(), 2);
        assert_eq!(
            args.iter()
                .filter(|arg| *arg == "-thread_queue_size")
                .count(),
            2
        );
        assert!(args.iter().all(|arg| arg != "-use_wallclock_as_timestamps"));
        assert!(PULSE_PAIR_FILTER.contains("map=0.0-FL|1.0-FR"));
        assert!(!PULSE_PAIR_FILTER.contains("PTS-STARTPTS"));
        assert_eq!(&args[args.len() - 2..], ["-map", "[paired]"]);
    }

    #[test]
    fn measurement_only_preflight_never_connects_to_a_video_player() {
        let cli = Cli::try_parse_from([
            "stream",
            "Room",
            "--measure-latency",
            "--sync-input",
            "paired",
            "--measure-timeout",
            "120",
            "--ffmpeg",
            "/not-launched-in-preflight",
        ])
        .unwrap();
        let prepared = super::super::Prepared::from_args(&cli.args)
            .unwrap()
            .unwrap();
        assert!(prepared.controller.is_none());
        assert_eq!(prepared.measurement_timeout.as_secs(), 120);
    }

    #[test]
    fn measurement_requires_capture_and_cannot_also_correct_or_read_a_file() {
        for flags in [
            vec!["--measure-latency"],
            vec!["--measure-timeout", "120"],
            vec![
                "--measure-latency",
                "--sync-input",
                "paired",
                "--measure-timeout",
                "9",
            ],
            vec![
                "--measure-latency",
                "--sync-input",
                "paired",
                "--measure-timeout",
                "601",
            ],
            vec![
                "--measure-latency",
                "--sync-input",
                "paired",
                "--sync-mpv",
                "/tmp/test-mpv",
            ],
            vec![
                "--measure-latency",
                "--sync-input",
                "paired",
                "--latency-wav",
                "aligned.wav",
            ],
            vec![
                "--measure-latency",
                "--sync-input",
                "paired",
                "--sync-base-delay",
                "0.2",
            ],
        ] {
            let mut argv = vec!["stream", "Room"];
            argv.extend(flags);
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn measurement_retains_linux_pairing_restrictions() {
        let cli = Cli::try_parse_from([
            "stream",
            "Room",
            "--measure-latency",
            "--input",
            "movie.monitor",
            "--sync-microphone",
            "room_mic",
        ])
        .unwrap();
        assert_eq!(
            Input::from_args(&cli.args).is_ok(),
            cfg!(target_os = "linux")
        );
        let mut invalid = cli.args;
        invalid.input = "@DEFAULT_MONITOR@".into();
        assert!(Input::from_args(&invalid).is_err());
    }
}
