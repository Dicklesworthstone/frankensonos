//! Stream an audio device to a Sonos group as live MP3.
//!
//! The capture and encoder run on the machine which can reach the speakers;
//! no speaker is modified and the stream is exposed only on that LAN interface.
//! Ctrl-C restores playback only while source and group ownership still match.
//! Cleanup does not restore volume, mute or grouping it did not change.
//!
//! Sonos buffers HTTP radio for seconds. Acoustic measurement and optional mpv
//! correction are experimental; neither implies a physical lip-sync guarantee.

use anyhow::{Context as _, bail};
use clap::Args;
use fsonos_api::PlayRequest;
use fsonos_core::snapshot::{self, ZoneSnapshot};
use std::net::{SocketAddr, TcpListener};
use std::process::{Child, Command as Process};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::GlobalArgs;
use crate::direct::Direct;

mod application;
mod broadcast;
mod calibration;
mod control;
mod encoder;
mod latency;
mod recovery;
mod session;
#[cfg(unix)]
mod synchronization;
mod virtual_output;

pub use control::SessionsArgs;

#[derive(Debug, Clone, Args)]
pub struct StreamArgs {
    /// Target room/group, on the same LAN as this computer.
    pub room: String,
    /// Capture format used by FFmpeg: pulse for PipeWire/PulseAudio, avfoundation on macOS.
    #[arg(long, default_value = "pulse")]
    pub format: String,
    /// FFmpeg input source (Linux: @DEFAULT_MONITOR@, or a named .monitor).
    #[arg(long, default_value = "@DEFAULT_MONITOR@")]
    pub input: String,
    /// Linux Pulse: create a temporary output and capture only apps routed to it.
    #[arg(long, group = "application_output", conflicts_with_all = ["input", "latency_wav"])]
    pub virtual_output: Option<String>,
    /// After --, launch an app into --virtual-output, or managed mpv into --mpv-output on macOS.
    #[arg(last = true, num_args = 1.., value_name = "COMMAND", requires = "application_output")]
    #[cfg_attr(unix, arg(conflicts_with_all = ["measure_latency", "sync_mpv"]))]
    pub application: Vec<std::ffi::OsString>,
    /// MP3 bitrate, in kbit/s. Higher rates use more bandwidth.
    #[arg(long, default_value_t = 192, value_parser = clap::value_parser!(u16).range(64..=320))]
    pub bitrate: u16,
    /// Path to the locally installed FFmpeg executable.
    #[arg(long, default_value = "ffmpeg")]
    pub ffmpeg: String,
    /// Measure a synchronized stereo WAV instead of streaming (no device I/O).
    #[arg(long)]
    pub latency_wav: Option<std::path::PathBuf>,
    /// Largest acoustic delay to measure; recording must be at least twice as long.
    #[arg(long, default_value_t = 8_000, value_parser = clap::value_parser!(u32).range(21..=14_000))]
    pub max_lag_ms: u32,
    #[cfg(unix)]
    #[command(flatten)]
    pub sync: synchronization::SyncArgs,
}

#[cfg(unix)]
fn avfoundation_audio_input(device: &str) -> bool {
    device.strip_prefix(':').is_some_and(|name| {
        !name.trim().is_empty()
            && !["default", "auto", "none"]
                .iter()
                .any(|default| name.eq_ignore_ascii_case(default))
            && !name.contains(':')
            && !name.chars().any(char::is_control)
    })
}

fn encoder_args(args: &StreamArgs) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-f".into(),
        args.format.clone(),
        "-i".into(),
        args.input.clone(),
        "-vn".into(),
        "-ac".into(),
        "2".into(),
        "-ar".into(),
        "44100".into(),
        "-c:a".into(),
        "libmp3lame".into(),
        "-reservoir".into(),
        "0".into(),
        "-b:a".into(),
        format!("{}k", args.bitrate),
        "-f".into(),
        "mp3".into(),
        "-write_xing".into(),
        "0".into(),
        "-id3v2_version".into(),
        "0".into(),
        "-flush_packets".into(),
        "1".into(),
        "pipe:1".into(),
    ]
}

fn launch_encoder(args: &StreamArgs) -> anyhow::Result<Child> {
    encoder::spawn(Process::new(&args.ffmpeg).args(encoder_args(args))).with_context(|| {
        format!(
            "start {} (install FFmpeg and an MP3 encoder, or pass --ffmpeg)",
            args.ffmpeg
        )
    })
}

/// Address the captured coordinator by identity, not a possibly renamed room.
fn restore_if_still_streaming(
    global: &GlobalArgs,
    source: &str,
    snapshot: &ZoneSnapshot,
    started: bool,
) -> anyhow::Result<snapshot::RestoreReport> {
    let direct = Direct::survey(global)?;
    let network = global.network()?;
    let restored = recovery::restore(
        &*network.transport,
        direct.households()?,
        snapshot,
        source,
        started,
    );
    let room = direct
        .households()?
        .iter()
        .find_map(|h| h.player(&snapshot.coordinator))
        .map_or_else(|| snapshot.coordinator.0.clone(), |p| p.room_name.clone());
    direct.log_done(
        format!("stream: restore {room}'s group"),
        match &restored {
            Ok(r) if r.skipped.is_empty() => "put back what was playing".into(),
            Ok(r) => format!("put back, except {:?}", r.skipped),
            Err(e) => format!("failed: {e}"),
        },
    );
    let report = restored?;
    if !report.skipped.is_empty() {
        eprintln!(
            "fsonos stream: some prior state was left unchanged: {:?}",
            report.skipped
        );
    }
    Ok(report)
}

fn report_measurement(
    json: bool,
    room: &str,
    path: &std::path::Path,
    max_lag_ms: u32,
) -> anyhow::Result<()> {
    let measured = calibration::measure_file(path, max_lag_ms)?;
    crate::emit(
        json,
        &serde_json::json!({
            "room": room,
            "lag_seconds": measured.seconds(),
            "lag_samples": measured.lag_samples,
            "sample_rate": latency::SAMPLE_RATE,
            "correlation": measured.correlation,
            "peak_ratio": measured.peak_ratio,
            "mpv_audio_delay_delta": -measured.seconds(),
            "device_verified": false,
        }),
        |_| {
            format!(
                "Measured acoustic lag: {:.3} s (correlation {:.3}, peak ratio {:.2}).\n\
                 mpv audio-delay correction: -{:.3} s. No device was contacted.\n",
                measured.seconds(),
                measured.correlation,
                measured.peak_ratio,
                measured.seconds()
            )
        },
    )
}

/// The synchronization a stream was asked for (Unix only).
#[cfg(unix)]
type SyncPlan = Option<synchronization::Prepared>;
#[cfg(not(unix))]
type SyncPlan = ();

/// What streaming ends with: the latency synchronization measured (Unix).
#[cfg(unix)]
type Waited = Option<synchronization::Measurement>;
#[cfg(not(unix))]
type Waited = ();

/// The group a stream replaces and the stream it plays instead: what every
/// check before an irreversible step compares the speakers with.
struct Playing<'a> {
    network: &'a crate::config::Network,
    direct: &'a Direct,
    previous: &'a ZoneSnapshot,
    source: &'a str,
    cancel: &'a AtomicBool,
    session: &'a session::Session,
}

impl Playing<'_> {
    /// Whether the original group still plays the stream (and, once
    /// `settled`, plays it now).
    #[cfg(unix)]
    fn verify(&self, settled: bool) -> anyhow::Result<()> {
        recovery::verify_measurement(
            &*self.network.transport,
            self.direct.households()?,
            self.previous,
            self.source,
            settled,
        )
        .map_err(anyhow::Error::msg)
    }
}

/// The group's music, grouping and volumes before the stream replaces them.
fn snapshot_group(
    network: &crate::config::Network,
    direct: &Direct,
    coordinator: &fsonos_types::PlayerId,
) -> anyhow::Result<ZoneSnapshot> {
    snapshot::capture(
        &*network.transport,
        direct.households()?,
        coordinator,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .try_into()?,
    )
    .context("snapshot the group's music and volumes before streaming")
}

/// Replace the group's music with the stream, once capture is live and the
/// group is still the one snapshotted. `attempted` turns true just before
/// the play goes out.
fn start_playback(
    playing: &Playing<'_>,
    stream: &mut broadcast::LiveStream,
    room: &str,
    attempted: &mut bool,
) -> anyhow::Result<()> {
    stream
        .wait_ready(Duration::from_secs(10))
        .context("prepare live audio before replacing the group's music")?;
    recovery::verify_start(
        &*playing.network.transport,
        playing.direct.households()?,
        playing.previous,
    )
    .map_err(anyhow::Error::msg)?;
    stream
        .check()
        .context("confirm live capture before playback")?;
    // Record intent before dispatch: an error can follow an applied URI.
    *attempted = true;
    playing
        .direct
        .run("play", |rooms| {
            if playing.cancel.load(Ordering::Acquire) {
                return Err(fsonos_api::Failure::invalid(
                    "stream cancellation requested before playback admission",
                ));
            }
            fsonos_api::plan::plan_play(
                rooms,
                &PlayRequest {
                    zone: room.to_owned(),
                    source_uri: playing.source.to_owned(),
                    title: Some("Computer audio".into()),
                },
            )
        })
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

/// Once the group plays the stream: launch the foreground application, if
/// one was asked for, only after the speaker reads the audio from the group
/// it had; then stream until stopped. `launched` holds the application for
/// cleanup even when streaming fails.
fn stream_until_stopped(
    playing: &Playing<'_>,
    stream: &mut broadcast::LiveStream,
    launch: Option<&application::Launch>,
    launched: &mut Option<application::Application>,
    sync: SyncPlan,
    stop: &Arc<AtomicBool>,
    room: &str,
) -> anyhow::Result<Waited> {
    if launch.is_some() {
        stream
            .wait_for_reader(Duration::from_secs(10))
            .context("wait for audio delivery before application launch")?;
        #[cfg(unix)]
        playing
            .verify(false)
            .context("confirm the original stream group before application launch")?;
        // The reader may have disconnected while the speaker reads ran.
        stream.wait_for_reader(Duration::ZERO)?;
    }
    *launched = launch
        .map(|launch| application::Application::start(launch, Arc::clone(stop)))
        .transpose()?;
    #[cfg(unix)]
    let sync = sync
        .map(|prepared| {
            prepared.attach_launched(launched.as_ref(), stop, || {
                stream.check().map_err(anyhow::Error::from)
            })
        })
        .transpose()?;
    playing.session.streaming().context("record active stream")?;
    eprintln!("fsonos stream: {room} listening; press Ctrl-C to stop");
    #[cfg(unix)]
    let result = synchronization::wait(stream, sync, Arc::clone(stop), |settled| {
        playing.verify(settled)
    });
    #[cfg(not(unix))]
    let result = {
        let _ = (sync, playing);
        stream.wait_until_stopped().map_err(anyhow::Error::from)
    };
    result
}

/// Stop the foreground application before the speakers are restored or its
/// output removed. A child that was not reaped keeps its output.
fn stop_application(
    launched: &mut Option<application::Application>,
    output: Option<&mut virtual_output::VirtualOutput>,
) -> anyhow::Result<Option<()>> {
    let stopped = launched
        .as_mut()
        .map(application::Application::shutdown)
        .transpose();
    if let Err(error) = &stopped {
        eprintln!("fsonos stream: foreground application ended with an error: {error:#}");
    }
    if launched.as_ref().is_some_and(|app| !app.reaped())
        && let Some(output) = output
    {
        output.retain();
    }
    stopped
}

fn check_cancelled(stop: &AtomicBool) -> anyhow::Result<()> {
    anyhow::ensure!(
        !stop.load(Ordering::Acquire),
        "stream cancellation requested during preparation"
    );
    Ok(())
}

fn remember_error<T>(result: &anyhow::Result<T>, context: &str, outcome: &mut session::Outcome) {
    if let Err(error) = result {
        outcome.errors.push(format!("{context}: {error:#}"));
    }
}

/// Run a registered session; cancellation keeps the audio server alive through
/// the existing ownership-aware restoration, then reaps capture and children.
fn run_session(
    global: &GlobalArgs,
    args: &StreamArgs,
    launch: Option<&application::Launch>,
    sync: SyncPlan,
    stop: &Arc<AtomicBool>,
    session: &session::Session,
    outcome: &mut session::Outcome,
) -> anyhow::Result<Waited> {
    check_cancelled(stop)?;
    let direct = Direct::survey(global)?;
    let target = fsonos_api::plan::resolve(direct.households()?, &args.room)?;
    let coordinator = target.coordinator;
    let network = global.network()?;
    let interface = network.lan.local_address_toward(coordinator.ip)?;
    let previous = snapshot_group(&network, &direct, &coordinator.id)?;
    check_cancelled(stop)?;

    // Bind before touching the speaker; no partial playback on bind failure.
    let listener = TcpListener::bind(SocketAddr::new(interface, 0))
        .context("bind a stream listener on the speaker-facing LAN interface")?;
    let id = fsonos_core::announce::clip::clip_id()?;
    let path = format!("/stream/{id}.mp3");
    let source = format!("x-rincon-mp3radio://{}{path}", listener.local_addr()?);
    let mut output = virtual_output::VirtualOutput::start(args.virtual_output.as_deref(), stop)?;
    let started = check_cancelled(stop).and_then(|()| {
        broadcast::LiveStream::start(launch_encoder(args)?, listener, path, Arc::clone(stop))
            .context("start live capture and the MP3 listener")
    });
    let mut stream = match started {
        Ok(stream) => stream,
        Err(error) => {
            stop_output(&mut output, outcome);
            return Err(error);
        }
    };

    let playing = Playing {
        network: &network,
        direct: &direct,
        previous: &previous,
        source: &source,
        cancel: stop,
        session,
    };
    let mut attempted = false;
    let play = start_playback(&playing, &mut stream, &args.room, &mut attempted);
    outcome.playback_attempted = attempted;
    let was_started = play.is_ok();
    let mut launched = None;
    let result = play.and_then(|()| {
        stream_until_stopped(
            &playing,
            &mut stream,
            launch,
            &mut launched,
            sync,
            stop,
            &args.room,
        )
    });

    remember_error(
        &session.stopping().map_err(Into::into),
        "record stream cleanup",
        outcome,
    );
    let application_stopped = stop_application(&mut launched, output.as_mut());
    if attempted {
        record_restoration(global, &source, &previous, was_started, outcome);
    }
    let stopped = stream.shutdown().context("stop the live MP3 stream");
    stop_output(&mut output, outcome);
    remember_error(
        &application_stopped,
        "finish the foreground application",
        outcome,
    );
    remember_error(&stopped, "stop capture", outcome);
    result
}

fn stop_output(output: &mut Option<virtual_output::VirtualOutput>, outcome: &mut session::Outcome) {
    let result = output
        .as_mut()
        .map(virtual_output::VirtualOutput::shutdown)
        .transpose()
        .context("remove the temporary output");
    remember_error(&result, "remove temporary output", outcome);
}

fn record_restoration(
    global: &GlobalArgs,
    source: &str,
    previous: &ZoneSnapshot,
    started: bool,
    outcome: &mut session::Outcome,
) {
    match restore_if_still_streaming(global, source, previous, started) {
        Ok(report) => {
            outcome.playback_restored = Some(report.skipped.is_empty());
            if !report.skipped.is_empty() {
                outcome.restoration_detail = Some(
                    report
                        .skipped
                        .iter()
                        .map(|(aspect, why)| format!("{aspect:?}: {why}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                );
            }
        }
        Err(error) => {
            let detail = format!("could not restore prior playback: {error:#}");
            eprintln!("fsonos stream: {detail}");
            outcome.playback_restored = Some(false);
            outcome.restoration_detail = Some(detail.clone());
            outcome.errors.push(detail);
        }
    }
}

pub fn run(global: &GlobalArgs, args: &StreamArgs) -> anyhow::Result<()> {
    control::require_local(global)?;
    if args.ffmpeg.is_empty() || args.format.is_empty() || args.input.is_empty() {
        bail!("--ffmpeg, --format and --input must not be empty");
    }
    let prepared_args = virtual_output::prepare(args)?;
    let args = &prepared_args;
    let launch = application::Launch::prepare(args)?;
    if let Some(path) = &args.latency_wav {
        return report_measurement(global.json, &args.room, path, args.max_lag_ms);
    }
    #[cfg(unix)]
    let sync = synchronization::Prepared::from_args(args)?;
    #[cfg(not(unix))]
    let sync = ();
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    let id = fsonos_core::announce::clip::clip_id()?;
    let mut session = session::Session::start(
        &control::data_dir(global)?,
        id.clone(),
        fsonos_core::announce::clip::clip_id()?,
        args.room.clone(),
        Arc::clone(&stop),
    )
    .context("register the local stream session")?;
    eprintln!(
        "fsonos stream: session {id}; inspect with streams status {id}, stop with streams stop {id}"
    );
    let mut outcome = session::Outcome::default();
    let result = run_session(
        global,
        args,
        launch.as_ref(),
        sync,
        &stop,
        &session,
        &mut outcome,
    );
    if let Err(error) = &result {
        outcome.errors.push(format!("streaming: {error:#}"));
    }
    let status = session
        .finish(outcome)
        .context("save final stream outcome")?;
    #[cfg(unix)]
    let measured = result?;
    #[cfg(not(unix))]
    result?;
    if let Some(outcome) = &status.outcome
        && !outcome.errors.is_empty()
    {
        bail!("{}", outcome.errors.join("; "));
    }
    #[cfg(unix)]
    if let Some(measured) = measured {
        let restored = status
            .outcome
            .as_ref()
            .is_some_and(|outcome| outcome.playback_restored == Some(true));
        return measured.emit(global.json, &args.room, restored);
    }
    control::emit(global.json, &status)
}

pub fn sessions(global: &GlobalArgs, args: &SessionsArgs) -> anyhow::Result<()> {
    control::run(global, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_arguments_are_explicit_and_bounded() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: StreamArgs,
        }
        let parsed = Cli::try_parse_from([
            "stream",
            "Room",
            "--latency-wav",
            "aligned.wav",
            "--max-lag-ms",
            "4000",
        ])
        .unwrap();
        assert_eq!(parsed.args.max_lag_ms, 4_000);
        assert!(parsed.args.latency_wav.is_some());
        assert!(Cli::try_parse_from(["stream", "Room", "--max-lag-ms", "0"]).is_err());
        assert!(Cli::try_parse_from(["stream", "Room", "--max-lag-ms", "15000"]).is_err());
        #[cfg(unix)]
        {
            assert!(Cli::try_parse_from(["stream", "Room", "--sync-mpv", "/tmp/mpv"]).is_err());
            assert!(
                Cli::try_parse_from([
                    "stream",
                    "Room",
                    "--sync-input",
                    "paired",
                    "--sync-mpv",
                    "/tmp/mpv",
                    "--latency-wav",
                    "aligned.wav",
                ])
                .is_err()
            );
            let live = Cli::try_parse_from([
                "stream",
                "Room",
                "--sync-input",
                "paired",
                "--sync-mpv",
                "/tmp/mpv",
                "--sync-base-delay",
                "-0.2",
            ])
            .unwrap();
            assert!((live.args.sync.sync_base_delay + 0.2).abs() < 1e-9);
        }
    }

    #[test]
    fn encoder_is_a_local_argument_array_without_a_shell() {
        let args = StreamArgs {
            room: "Office".into(),
            input: "sink.monitor".into(),
            virtual_output: None,
            application: Vec::new(),
            format: "pulse".into(),
            bitrate: 256,
            ffmpeg: "ffmpeg".into(),
            latency_wav: None,
            max_lag_ms: 8_000,
            #[cfg(unix)]
            sync: synchronization::SyncArgs::default(),
        };
        let command = encoder_args(&args);
        assert_eq!(
            command.windows(2).find(|v| v[0] == "-i"),
            Some(&command[6..8])
        );
        assert!(command.contains(&"sink.monitor".to_string()));
        assert!(command.contains(&"256k".to_string()));
        assert_eq!(command.last().unwrap(), "pipe:1");
        for (option, value) in [
            ("-reservoir", "0"),
            ("-write_xing", "0"),
            ("-id3v2_version", "0"),
            ("-flush_packets", "1"),
        ] {
            assert!(
                command
                    .windows(2)
                    .any(|pair| pair[0] == option && pair[1] == value)
            );
        }
    }
}
