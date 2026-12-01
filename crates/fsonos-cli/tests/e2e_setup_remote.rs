//! An explicitly selected daemon owns setup even when the caller's routes and store are unusable.

use fsonos_core::doctor::{CheckId, CheckResult, Entry, Report};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

#[test]
fn remote_setup_reports_the_daemons_house_without_opening_local_state() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("unused-data");
    let routes = dir.path().join("missing-routes");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let report = Report {
        entries: vec![
            Entry { id: CheckId("lan.ssdp"), title: "Discovery".into(), result: CheckResult::warn("Remote multicast unavailable", "Check the daemon network.") },
            Entry { id: CheckId("lan.households"), title: "Households".into(), result: CheckResult::pass("A remote household answered") },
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
            if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 { break; }
            let path = line.split_whitespace().nth(1).unwrap();
            let body = match path {
                "/health" => json!({ "status": "ok" }),
                "/doctor" => report.to_json(),
                "/rooms" => json!([{ "name": "Remote Kitchen", "zone": "Remote Kitchen", "household": "S1" }]),
                _ => panic!("unexpected setup request: {line}"),
            }.to_string();
            paths.push(path.to_owned());
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        paths
    });
    let result = Command::new(env!("CARGO_BIN_EXE_fsonos"))
        .args(["--daemon-url", &url, "--data-dir"]).arg(&data)
        .arg("--routes").arg(routes)
        .args(["setup", "--json", "--yes", "--skip-spotify"]).output().unwrap();
    drop(std::net::TcpStream::connect(wake).unwrap());
    assert_eq!(server.join().unwrap(), ["/health", "/doctor", "/rooms"]);
    assert_eq!(result.status.code(), Some(6), "{}", String::from_utf8_lossy(&result.stderr));
    let steps: Vec<Value> = std::str::from_utf8(&result.stdout).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(steps.len(), 8);
    assert_eq!(steps[1]["summary"], "Remote multicast unavailable");
    assert_eq!(steps[2]["summary"], "S1: Remote Kitchen");
    assert_eq!(steps[5]["status"], "skip");
    assert!(!data.exists());
}
