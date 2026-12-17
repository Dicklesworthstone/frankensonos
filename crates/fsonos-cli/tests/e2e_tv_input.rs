//! TV/SPDIF input selection, undo, scenes, and scheduled routines end to end
//! against the virtual Sonos household (`SimModel::Beam` + `SimModel::One`).

mod e2e;

use chrono::{DateTime, FixedOffset, Local, TimeDelta, Timelike};
use e2e::{Run, Scenario};
use fsonos_api::OutcomeDto;
use fsonos_proto::content::{QUEUE, browse_all};
use fsonos_proto::control as soap;
use fsonos_sim::{SimHousehold, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

const MUSIC_A: &str = "x-rincon-mp3radio://stream.example.org/spotify-prior";
const MUSIC_B: &str = "x-rincon-mp3radio://stream.example.org/sonos-music";
const QUEUED_TRACK: &str = "http://media.example.org/retained.mp3";

fn setup(name: &str) -> Scenario {
    let mut scenario = Scenario::start(name);
    let sim = scenario.sim(SimHousehold::builder().s2([
        SimPlayerSpec::new("Theater", SimModel::Beam),
        SimPlayerSpec::new("Office", SimModel::One),
        SimPlayerSpec::new("Guest", SimModel::Beam),
    ]));
    let lan = sim.lan();
    let theater = sim.player("Theater").unwrap();
    let office = sim.player("Office").unwrap();
    let guest = sim.player("Guest").unwrap();
    // Guest is a home-theater speaker currently grouped as a follower under Office.
    soap::join_group(&lan, guest.ip, &PlayerId(office.uuid.clone())).unwrap();
    // Theater starts playing music with a retained queue entry.
    soap::add_uri_to_queue(&lan, theater.ip, QUEUED_TRACK, "", false).unwrap();
    soap::set_av_transport_uri(&lan, theater.ip, MUSIC_A, "").unwrap();
    soap::play(&lan, theater.ip).unwrap();
    scenario
}

fn call(scenario: &mut Scenario, route: &str, step: &str, args: &[&str]) -> Run {
    let missing = scenario.dir().join("no-client-seeds.toml");
    let mut command = vec![route, "--json"];
    if route == "--daemon" {
        command.extend(["--seeds", missing.to_str().unwrap()]);
    }
    command.extend_from_slice(args);
    scenario.cli(step, &command)
}

fn tv_uri(scenario: &Scenario, room: &str) -> String {
    let uuid = scenario
        .sim_handle()
        .unwrap()
        .player(room)
        .unwrap()
        .uuid
        .clone();
    format!("x-sonos-htastream:{uuid}:spdif")
}

fn eventually(within: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if probe() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn set_clock(path: &Path, at: DateTime<FixedOffset>) {
    std::fs::write(path, at.to_rfc3339()).expect("write clock file");
}

fn exercise_direct_or_daemon(scenario: &mut Scenario, route: &str) {
    let host = scenario.ip("Theater");
    let expected_tv = tv_uri(scenario, "Theater");
    let queue_before = browse_all(&scenario.lan(), host, QUEUE).unwrap();

    // 1. Switch from active music stream back to TV/SPDIF via --tv.
    let switched = call(scenario, route, "tv-select", &["play", "Theater", "--tv"]);
    assert!(switched.ok(), "{switched:?}");
    let outcome: OutcomeDto = serde_json::from_str(&switched.stdout).unwrap();
    let media_after = soap::get_media_info(&scenario.lan(), host).unwrap().uri;
    let queue_after = browse_all(&scenario.lan(), host, QUEUE).unwrap();
    scenario.check(
        "tv-select",
        "cli",
        "play --tv switches a home theater coordinator to its SPDIF URI without modifying its queue",
        outcome.changed && media_after == expected_tv && queue_after == queue_before,
        format!("uri={media_after} stdout={}", switched.stdout),
    );

    // 2. now-playing surfaces "TV audio" without queue position.
    let now = call(scenario, route, "tv-now-playing", &["now-playing"]);
    assert!(now.ok(), "{now:?}");
    let now_json: Value = serde_json::from_str(&now.stdout).unwrap();
    let theater = now_json["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["zone"]["coordinator_room"] == "Theater")
        .unwrap();
    scenario.check(
        "tv-now-playing",
        "cli",
        "now-playing reports TV audio with no queue position",
        theater["track"]["title"] == "TV audio" && theater["track"]["queue_position"].is_null(),
        &now.stdout,
    );

    // 3. Undo after switching music -> TV restores the prior music and queue.
    let undone_music = call(scenario, route, "tv-undo-to-music", &["undo"]);
    scenario.check(
        "tv-undo-to-music",
        "cli",
        "undo after --tv restores the previous music source and keeps the queue",
        undone_music.ok()
            && soap::get_media_info(&scenario.lan(), host).unwrap().uri == MUSIC_A
            && soap::get_transport_info(&scenario.lan(), host)
                .unwrap()
                .state
                == TransportState::Playing
            && browse_all(&scenario.lan(), host, QUEUE).unwrap() == queue_before,
        format!("{} {}", undone_music.stdout, undone_music.stderr),
    );

    exercise_spdif_and_refusals(scenario, route, host, &expected_tv);
}

fn exercise_spdif_and_refusals(
    scenario: &mut Scenario,
    route: &str,
    host: std::net::IpAddr,
    expected_tv: &str,
) {
    // 4. --spdif alias selects the same TV/SPDIF input.
    let spdif = call(
        scenario,
        route,
        "spdif-select",
        &["play", "Theater", "--spdif"],
    );
    scenario.check(
        "spdif-select",
        "cli",
        "play --spdif aliases --tv and selects the speaker's optical/TV input",
        spdif.ok() && soap::get_media_info(&scenario.lan(), host).unwrap().uri == expected_tv,
        format!("{} {}", spdif.stdout, spdif.stderr),
    );

    // 5. Playing music away from TV then running undo restores TV/SPDIF cleanly.
    let away = call(
        scenario,
        route,
        "play-away-from-tv",
        &["play", "Theater", MUSIC_B],
    );
    assert!(away.ok(), "{away:?}");
    assert_eq!(
        soap::get_media_info(&scenario.lan(), host).unwrap().uri,
        MUSIC_B
    );
    let undone_tv = call(scenario, route, "undo-back-to-tv", &["undo"]);
    scenario.check(
        "undo-back-to-tv",
        "cli",
        "undo after leaving TV restores the SPDIF input cleanly",
        undone_tv.ok() && soap::get_media_info(&scenario.lan(), host).unwrap().uri == expected_tv,
        format!("{} {}", undone_tv.stdout, undone_tv.stderr),
    );

    // 6. Negative controls: non-HT speaker and grouped follower HT speaker are refused cleanly.
    let office_refused = call(
        scenario,
        route,
        "tv-non-ht-refused",
        &["play", "Office", "--tv"],
    );
    let guest_refused = call(
        scenario,
        route,
        "tv-follower-refused",
        &["play", "Guest", "--tv"],
    );
    scenario.check(
        "tv-refusals",
        "cli",
        "non-home-theater rooms and grouped follower rooms are refused without changing Theater",
        !office_refused.ok()
            && !guest_refused.ok()
            && soap::get_media_info(&scenario.lan(), host).unwrap().uri == expected_tv,
        format!(
            "office={} guest={}",
            office_refused.stderr, guest_refused.stderr
        ),
    );
}

#[test]
fn tv_input_selection_and_undo_work_through_direct_and_daemon_cli() {
    let mut direct = setup("tv-input-direct");
    exercise_direct_or_daemon(&mut direct, "--direct");
    direct.finish();

    let mut daemon_s = setup("tv-input-daemon");
    let mut daemon = daemon_s.spawn("serve", &["serve", "--http", "127.0.0.1:0"]);
    assert!(
        daemon
            .wait_line("fsonos serve: live", Duration::from_secs(20))
            .is_some()
    );
    exercise_direct_or_daemon(&mut daemon_s, "--daemon");
    drop(daemon);
    daemon_s.finish();
}

#[test]
fn tv_input_scenes_and_scheduled_routines_execute_through_daemon() {
    let mut s = setup("tv-input-routines-scenes");
    let host = s.ip("Theater");
    let expected_tv = tv_uri(&s, "Theater");
    let queue_before = browse_all(&s.lan(), host, QUEUE).unwrap();

    let clock = s.dir().join("clock.txt");
    let t0 = Local::now().fixed_offset();
    set_clock(&clock, t0);
    let clock_arg = clock.to_string_lossy().into_owned();
    let mut daemon = s.spawn(
        "serve",
        &["serve", "--http", "127.0.0.1:0", "--clock-file", &clock_arg],
    );
    assert!(
        daemon
            .wait_line("fsonos serve: live", Duration::from_secs(20))
            .is_some()
    );

    exercise_tv_scene(&mut s, host, &expected_tv, &queue_before);
    exercise_tv_routine(&mut s, host, &expected_tv, &queue_before, &clock, t0);

    let code = daemon.interrupt(Duration::from_secs(10));
    s.check(
        "daemon-exit",
        "daemon",
        "serve exits cleanly on SIGINT",
        code == Some(0),
        format!("{code:?}"),
    );
    s.finish();
}

fn exercise_tv_scene(
    s: &mut Scenario,
    host: std::net::IpAddr,
    expected_tv: &str,
    queue_before: &[fsonos_proto::didl::DidlObject],
) {
    // Select TV, capture it in a scene, switch back to music, then recall the TV scene.
    assert!(call(s, "--daemon", "tv-for-scene", &["play", "Theater", "--tv"]).ok());
    let saved_scene = call(
        s,
        "--daemon",
        "scene-save-tv",
        &["scene", "save", "computer-audio"],
    );
    assert!(saved_scene.ok(), "{saved_scene:?}");
    let scene_json: Value = serde_json::from_str(&saved_scene.stdout).unwrap();
    let theater_group = scene_json["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["coordinator"] == "Theater")
        .unwrap();
    s.check(
        "scene-save-tv",
        "cli",
        "scene save captures the active TV/SPDIF input as tv_input without forcing play state",
        theater_group["source"]["kind"] == "tv_input" && theater_group["playing"].is_null(),
        &saved_scene.stdout,
    );

    assert!(
        call(
            s,
            "--daemon",
            "music-before-scene",
            &["play", "Theater", MUSIC_B]
        )
        .ok()
    );
    assert_eq!(soap::get_media_info(&s.lan(), host).unwrap().uri, MUSIC_B);

    let applied = call(
        s,
        "--daemon",
        "scene-apply-tv",
        &["scene", "apply", "computer-audio"],
    );
    s.check(
        "scene-apply-tv",
        "cli",
        "scene apply switches Theater from music back to its TV/SPDIF input",
        applied.ok()
            && soap::get_media_info(&s.lan(), host).unwrap().uri == expected_tv
            && browse_all(&s.lan(), host, QUEUE).unwrap() == queue_before,
        format!("{} {}", applied.stdout, applied.stderr),
    );
}

fn exercise_tv_routine(
    s: &mut Scenario,
    host: std::net::IpAddr,
    expected_tv: &str,
    queue_before: &[fsonos_proto::didl::DidlObject],
    clock: &Path,
    t0: DateTime<FixedOffset>,
) {
    // Switch back to music, schedule a TV/SPDIF routine, edit with the `spdif` alias, and fire it.
    assert!(
        call(
            s,
            "--daemon",
            "music-before-routine",
            &["play", "Theater", MUSIC_A]
        )
        .ok()
    );
    assert_eq!(soap::get_media_info(&s.lan(), host).unwrap().uri, MUSIC_A);

    let first = (t0 + TimeDelta::hours(2)).with_second(0).unwrap();
    let when = format!("daily {:02}:{:02}", first.hour(), first.minute());
    let added = call(
        s,
        "--daemon",
        "schedule-add-tv",
        &["schedule", "add", &when, "tv-input", "Theater"],
    );
    assert!(added.ok(), "{added:?}");
    let added_json: Value = serde_json::from_str(&added.stdout).unwrap();
    let id = added_json["id"].as_i64().unwrap().to_string();
    let revision = added_json["revision"].as_str().unwrap().to_owned();
    s.check(
        "schedule-add-tv",
        "cli",
        "schedule add tv-input creates a tv_input routine",
        added_json["action"] == "tv_input" && added_json["zone"] == "Theater",
        &added.stdout,
    );

    let edited = call(
        s,
        "--daemon",
        "schedule-edit-spdif",
        &[
            "schedule",
            "edit",
            &id,
            "--expected-revision",
            &revision,
            &when,
            "spdif",
            "Theater",
        ],
    );
    s.check(
        "schedule-edit-spdif",
        "cli",
        "schedule edit accepts the spdif alias and preserves action tv_input",
        edited.ok()
            && serde_json::from_str::<Value>(&edited.stdout)
                .is_ok_and(|v| v["action"] == "tv_input" && v["zone"] == "Theater"),
        format!("{} {}", edited.stdout, edited.stderr),
    );

    set_clock(clock, first + TimeDelta::seconds(5));
    let switched = eventually(Duration::from_secs(15), || {
        soap::get_media_info(&s.lan(), host).is_ok_and(|media| media.uri == expected_tv)
    });
    s.check(
        "schedule-fire-tv",
        "sim",
        "daemon scheduler fires the tv_input routine and switches Theater from music back to SPDIF",
        switched && browse_all(&s.lan(), host, QUEUE).unwrap() == queue_before,
        format!("uri={:?}", soap::get_media_info(&s.lan(), host)),
    );
}
