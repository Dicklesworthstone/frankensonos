#![cfg(unix)]

use clap::Parser;

use super::*;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: StreamArgs,
}

fn command_line() -> Vec<&'static str> {
    vec![
        "stream",
        "Room",
        "--format",
        "avfoundation",
        "--input",
        ":Program Loopback",
        "--sync-launched-mpv",
        "--mpv-output",
        "coreaudio/TestLoopback",
        "--sync-input",
        ":Room Calibration",
        "--sync-channels",
        "1,3",
        "--",
        "/definitely-not-present/mpv",
        "a movie.mkv",
    ]
}

#[test]
fn explicit_coreaudio_uids_remain_literal_and_defaults_are_rejected() {
    for device in ["coreaudio/TestLoopback", "coreaudio/Device UID:α / 42"] {
        assert_eq!(Output::parse_coreaudio_device(device).unwrap(), device);
    }
    for invalid in [
        "",
        "auto",
        "coreaudio",
        "coreaudio/",
        "coreaudio/auto",
        "coreaudio/default",
        "coreaudio/ UID ",
        "coreaudio/UID\nother",
        "coreaudio/UID\0other",
        "pulse/movie",
        "coreaudio_exclusive/TestLoopback",
    ] {
        assert!(
            Output::parse_coreaudio_device(invalid).is_err(),
            "{invalid:?}"
        );
    }
    assert!(Output::parse_coreaudio_device(&format!("coreaudio/{}", "x".repeat(1_025))).is_err());
}

#[test]
fn macos_preflight_prepares_a_paired_capture_and_owned_launch_without_io() {
    let args = Cli::try_parse_from(command_line()).unwrap().args;
    assert_eq!(
        Output::coreaudio(&args).unwrap(),
        Output::CoreAudio("coreaudio/TestLoopback".into())
    );
    assert!(args.virtual_output.is_none());
    let prepared = crate::streaming::virtual_output::prepare(&args)
        .and_then(|args| super::super::Launch::prepare(&args))
        .and_then(|launch| {
            assert!(launch.as_ref().unwrap().managed_mpv);
            crate::streaming::synchronization::Prepared::from_args(&args)
        });
    assert_eq!(prepared.is_ok(), cfg!(target_os = "macos"));
}

#[test]
fn coreaudio_launch_rejects_missing_default_mixed_and_unpaired_capture_configuration() {
    let args = Cli::try_parse_from(command_line()).unwrap().args;
    for alter in [
        |args: &mut StreamArgs| args.sync.sync_launched_mpv = false,
        |args: &mut StreamArgs| args.sync.mpv_output = None,
        |args: &mut StreamArgs| args.sync.mpv_output = Some("auto".into()),
        |args: &mut StreamArgs| args.virtual_output = Some("movie".into()),
        |args: &mut StreamArgs| args.format = "pulse".into(),
        |args: &mut StreamArgs| args.input = "@DEFAULT_MONITOR@".into(),
        |args: &mut StreamArgs| args.input = ":auto".into(),
        |args: &mut StreamArgs| args.input = ":default".into(),
        |args: &mut StreamArgs| args.input = ":".into(),
        |args: &mut StreamArgs| args.input = "video:microphone".into(),
        |args: &mut StreamArgs| args.sync.sync_input = Some(":auto".into()),
        |args: &mut StreamArgs| args.sync.sync_input = Some(":default".into()),
        |args: &mut StreamArgs| args.sync.sync_input = Some(args.input.clone()),
        |args: &mut StreamArgs| args.sync.sync_input = None,
        |args: &mut StreamArgs| args.sync.sync_mpv = Some("/unused".into()),
        |args: &mut StreamArgs| args.sync.sync_microphone = Some("room_mic".into()),
        |args: &mut StreamArgs| args.sync.sync_probe = Some("movie".into()),
        |args: &mut StreamArgs| args.sync.measure_probe = Some("movie".into()),
        |args: &mut StreamArgs| args.sync.measure_latency = true,
        |args: &mut StreamArgs| args.latency_wav = Some("unused.wav".into()),
        |args: &mut StreamArgs| args.application.clear(),
    ] {
        let mut invalid = args.clone();
        alter(&mut invalid);
        assert!(Output::coreaudio(&invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn parser_requires_managed_mpv_and_disallows_pulse_options_with_coreaudio() {
    for removed in ["--sync-launched-mpv", "--sync-input", "--mpv-output"] {
        let mut values = command_line();
        let position = values.iter().position(|value| *value == removed).unwrap();
        values.remove(position);
        if removed != "--sync-launched-mpv" {
            values.remove(position);
        }
        assert!(Cli::try_parse_from(values).is_err(), "{removed}");
    }
    for (flag, value) in [
        ("--virtual-output", "movie"),
        ("--sync-microphone", "room_mic"),
        ("--sync-probe", "movie"),
        ("--measure-probe", "movie"),
        ("--sync-mpv", "/unused"),
    ] {
        let mut values = command_line();
        let position = values.iter().position(|value| *value == "--").unwrap();
        values.splice(position..position, [flag, value]);
        assert!(Cli::try_parse_from(values).is_err(), "{flag}");
    }
}
