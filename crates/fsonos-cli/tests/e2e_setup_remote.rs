//! An explicitly selected daemon owns setup even when the caller's routes and store are unusable.

use fsonos_core::doctor::{CheckId, CheckResult, Entry, Report};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Command;

#[test]
fn remote_setup_reports_the_daemons_house_without_opening_local_state() {
    check(false);
}

#[test]
fn remote_test_play_posts_the_track_once_and_uses_the_daemons_verdict() {
    check(true);
}

fn check(play: bool) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("unused-data");
    let routes = dir.path().join("missing-routes");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let report = Report {
        entries: vec![
            Entry {
                id: CheckId("lan.ssdp"),
                title: "Discovery".into(),
                result: CheckResult::warn(
                    "Remote multicast unavailable",
                    "Check the daemon network.",
                ),
            },
            Entry {
                id: CheckId("lan.households"),
                title: "Households".into(),
                result: CheckResult::pass("A remote household answered"),
            },
        ],
    };
    // The child makes synchronous requests. Dropping its last socket after the
    // run wakes the accept loop even if a regression omits an expected read.
    let wake = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            let mut input = BufReader::new(&stream);
            if input.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let path = line.split_whitespace().nth(1).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                if input.read_line(&mut header).unwrap() == 0 || header.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("Content-Length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut payload = vec![0; length];
            input.read_exact(&mut payload).unwrap();
            let body = match path {
                "/health" => json!({ "status": "ok" }),
                "/doctor" => report.to_json(),
                "/rooms" => json!([{ "name": "Remote Kitchen", "zone": "Remote Kitchen", "household": "S1" }]),
                "/setup/test-play" if play => {
                    assert!(line.starts_with("POST "));
                    assert_eq!(serde_json::from_slice::<Value>(&payload).unwrap(),
                        json!({ "room": "Remote Kitchen", "track": "spotify:track:0123456789ABCDEFGHIJKL" }));
                    json!({ "status": "fail", "summary": "Remote renderer failed", "remedies": ["Link Spotify in the remote household."] })
                }
                _ => panic!("unexpected setup request: {line}"),
            }.to_string();
            paths.push(path.to_owned());
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        paths
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fsonos"));
    cmd.args(["--daemon-url", &url, "--data-dir"])
        .arg(&data)
        .arg("--routes")
        .arg(routes)
        .args(["setup", "--json", "--yes", "--skip-spotify"]);
    if play {
        cmd.args([
            "--test-play",
            "Remote Kitchen",
            "--test-track",
            "https://open.spotify.com/track/0123456789ABCDEFGHIJKL",
        ]);
    }
    let result = cmd.output().unwrap();
    drop(std::net::TcpStream::connect(wake).unwrap());
    let mut expected = vec!["/health", "/doctor", "/rooms"];
    if play {
        expected.push("/setup/test-play");
    }
    assert_eq!(server.join().unwrap(), expected);
    assert_eq!(
        result.status.code(),
        Some(if play { 7 } else { 6 }),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let steps: Vec<Value> = std::str::from_utf8(&result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(steps.len(), 8);
    assert_eq!(steps[1]["summary"], "Remote multicast unavailable");
    assert_eq!(steps[2]["summary"], "S1: Remote Kitchen");
    if play {
        assert_eq!(steps[5]["summary"], "Remote renderer failed");
        assert_eq!(steps[5]["status"], "fail");
        assert_eq!(
            steps[5]["remedies"][0],
            "Link Spotify in the remote household."
        );
    } else {
        assert_eq!(steps[5]["status"], "skip");
    }
    assert!(!data.exists());
}
