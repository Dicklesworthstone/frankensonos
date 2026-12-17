//! Runtime hygiene end-to-end checks for `fsonos serve`:
//! 1. An idle daemon stays quiet (no accept-storm CPU or `write` syscall spin)
//!    while still accepting HTTP and MCP requests immediately after sitting idle
//!    and shutting down promptly on SIGINT.
//! 2. Repeated Spotify library refreshes and `GET /doctor` calls keep the
//!    daemon's open `fsonos.db` descriptor count flat instead of leaking two
//!    descriptors per refresh.

mod e2e;

use e2e::{Scenario, http};
use fsonos_sim::SimHousehold;
use fsonos_spotify::client::{CachedToken, TEST_BASE_ENV, TokenCache, requested_scope};
use fsonos_spotify::fake_spotify::{CLIENT_ID, FakeSpotify};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn sync_until(api: &str, wait: Duration, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + wait;
    loop {
        let state = http(api, "GET", "/dj/sync", &[], "")
            .map_or(Value::Null, |(_, _, body)| json_of(&body));
        if done(&state) || Instant::now() >= deadline {
            return state;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(target_os = "linux")]
fn proc_syscw(pid: u32) -> u64 {
    let text = std::fs::read_to_string(format!("/proc/{pid}/io")).expect("read /proc/<pid>/io");
    text.lines()
        .find_map(|line| line.strip_prefix("syscw:")?.trim().parse::<u64>().ok())
        .expect("syscw line in /proc/<pid>/io")
}

#[cfg(target_os = "linux")]
fn proc_cpu_ticks(pid: u32) -> u64 {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read /proc/<pid>/stat");
    let after_comm = text.rsplit_once(')').expect("comm terminator").1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let utime: u64 = fields[11].parse().expect("utime");
    let stime: u64 = fields[12].parse().expect("stime");
    utime + stime
}

#[cfg(target_os = "linux")]
fn proc_fd_summary(pid: u32) -> (usize, usize, std::collections::BTreeMap<String, usize>) {
    let mut total = 0_usize;
    let mut db_fds = 0_usize;
    let mut kinds = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd")).expect("read /proc/<pid>/fd") {
        let Ok(entry) = entry else {
            continue;
        };
        total += 1;
        if let Ok(target) = std::fs::read_link(entry.path()) {
            let text = target.to_string_lossy();
            let key = if target
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "fsonos.db")
            {
                db_fds += 1;
                "fsonos.db".to_owned()
            } else if text.starts_with("socket:") {
                "socket".to_owned()
            } else if text.starts_with("pipe:") {
                "pipe".to_owned()
            } else if text.starts_with("anon_inode:") {
                text.into_owned()
            } else {
                target
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("other")
                    .to_owned()
            };
            *kinds.entry(key).or_insert(0) += 1;
        }
    }
    (total, db_fds, kinds)
}

fn check_mcp_list_zones(s: &mut Scenario, mcp: &str) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "list_zones",
            "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    })
    .to_string();
    let answer = http(
        mcp,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "list_zones"),
        ],
        &body,
    );
    s.check(
        "mcp-after-idle",
        "mcp-http",
        "MCP listener accepts and answers tools/call after idling",
        answer
            .as_ref()
            .is_ok_and(|(code, _, text)| *code == 200 && text.contains("Living Room")),
        format!("{answer:?}"),
    );
}

#[test]
fn idle_serve_keeps_cpu_and_write_syscalls_bounded_while_serving_http_and_mcp() {
    let mut s = Scenario::start("serve_idle_runtime");
    s.sim(SimHousehold::standard());
    let mut daemon = s.spawn(
        "serve",
        &[
            "serve",
            "--http",
            "127.0.0.1:0",
            "--mcp-http",
            "127.0.0.1:0",
        ],
    );
    let ready = daemon
        .wait_line("fsonos serve: ready", Duration::from_secs(20))
        .unwrap_or_default();
    let api = field(&ready, "http")
        .and_then(|u| u.strip_prefix("http://"))
        .unwrap_or("")
        .to_owned();
    let mcp = field(&ready, "mcp")
        .and_then(|u| u.strip_prefix("http://"))
        .and_then(|u| u.strip_suffix("/mcp"))
        .unwrap_or("")
        .to_owned();
    let live = daemon.wait_line("fsonos serve: live", Duration::from_secs(20));
    s.check(
        "live",
        "daemon",
        "serve is up and live",
        !api.is_empty() && !mcp.is_empty() && live.is_some(),
        daemon.seen.join("\n"),
    );

    // Wait past asupersync's ~1.3 s accept-storm onset window and let initial
    // discovery settle before sampling idle CPU and write syscalls.
    std::thread::sleep(Duration::from_secs(4));

    #[cfg(target_os = "linux")]
    {
        let pid = daemon.pid();
        let w1 = proc_syscw(pid);
        let t1 = proc_cpu_ticks(pid);
        let start = Instant::now();
        std::thread::sleep(Duration::from_secs(3));
        let elapsed = start.elapsed().as_secs_f64();
        let w2 = proc_syscw(pid);
        let t2 = proc_cpu_ticks(pid);

        #[allow(clippy::cast_precision_loss)]
        let syscw_per_sec = (w2.saturating_sub(w1) as f64) / elapsed;
        #[allow(clippy::cast_precision_loss)]
        let cpu_pct = (t2.saturating_sub(t1) as f64) / elapsed;
        s.check(
            "idle-syscw",
            "runtime",
            "idle daemon write syscall rate stays below 100/s (no eventfd spin)",
            syscw_per_sec < 100.0,
            format!("syscw/s={syscw_per_sec:.1} over {elapsed:.2}s"),
        );
        s.check(
            "idle-cpu",
            "runtime",
            "idle daemon CPU stays below 20% of one core (no accept storm)",
            cpu_pct < 20.0,
            format!("cpu_pct={cpu_pct:.1}% over {elapsed:.2}s"),
        );
    }

    // Confirm both readiness-gated listeners still serve requests promptly.
    let health = http(&api, "GET", "/health", &[], "");
    s.check(
        "http-after-idle",
        "http",
        "HTTP listener accepts GET /health after idling",
        health
            .as_ref()
            .is_ok_and(|(code, _, body)| *code == 200 && body.contains("\"ok\"")),
        format!("{health:?}"),
    );
    check_mcp_list_zones(&mut s, &mcp);

    let stop_started = Instant::now();
    let code = daemon.interrupt(Duration::from_secs(5));
    s.check(
        "clean-stop",
        "daemon",
        "SIGINT stops the idle daemon cleanly within 5 s",
        code == Some(0),
        format!("exit={code:?} elapsed={:?}", stop_started.elapsed()),
    );
    s.finish();
}

fn write_clock(clock: &std::path::Path, ts: i64) {
    let dt = chrono::DateTime::from_timestamp(ts, 0).unwrap_or_default();
    std::fs::write(clock, dt.to_rfc3339()).unwrap();
}

fn run_refresh_rounds(
    s: &mut Scenario,
    api: &str,
    clock: &std::path::Path,
    now: &mut i64,
    last_at: &mut i64,
) {
    for round in 1..=5_i64 {
        *now += 60;
        write_clock(clock, *now);
        let triggered = http(
            api,
            "POST",
            "/dj/sync",
            &[("Content-Type", "application/json")],
            "{}",
        );
        s.check(
            &format!("trigger-{round}"),
            "http",
            "POST /dj/sync accepted",
            triggered.as_ref().is_ok_and(|(code, _, _)| *code == 200),
            format!("{triggered:?}"),
        );
        let prev = *last_at;
        let done = sync_until(api, Duration::from_secs(30), |state| {
            state["running"] == false && state["last"]["at"].as_i64().is_some_and(|at| at > prev)
        });
        let next_at = done["last"]["at"].as_i64().unwrap_or(0);
        s.check(
            &format!("refresh-{round}"),
            "http",
            "library refresh round advanced last.at without error",
            next_at > prev && done.get("error").is_none(),
            done.to_string(),
        );
        *last_at = next_at;
        let _ = http(api, "GET", "/doctor", &[], "");
        let _ = http(api, "GET", "/zones", &[], "");
    }
}

#[test]
fn repeated_library_refreshes_keep_db_descriptor_count_bounded() {
    let mut s = Scenario::start("serve_refresh_fds");
    s.sim(SimHousehold::standard());
    let fake = FakeSpotify::start();
    {
        let mut state = fake.state.lock().unwrap();
        "fresh-token".clone_into(&mut state.access);
        "refresh-fds".clone_into(&mut state.refresh);
    }
    let base = format!("http://{}", fake.addr);

    let data = s.dir().join("data");
    std::fs::create_dir_all(&data).unwrap();
    TokenCache::in_data_dir(&data)
        .store(&CachedToken {
            access_token: "fresh-token".into(),
            refresh_token: "refresh-fds".into(),
            expires_at: chrono::Utc::now().timestamp() + 3600,
            scope: requested_scope(),
        })
        .unwrap();

    let mut now = chrono::Utc::now().timestamp();
    let clock = s.dir().join("clock");
    write_clock(&clock, now);
    let clock_arg = clock.to_string_lossy().into_owned();

    let mut daemon = s.spawn_env(
        "serve",
        &[
            "serve",
            "--http",
            "127.0.0.1:0",
            "--mcp-http",
            "127.0.0.1:0",
            "--clock-file",
            &clock_arg,
            "--spotify-client-id",
            CLIENT_ID,
        ],
        &[(TEST_BASE_ENV, &base)],
    );
    let ready = daemon
        .wait_line("fsonos serve: ready", Duration::from_secs(20))
        .unwrap_or_default();
    let api = field(&ready, "http")
        .and_then(|u| u.strip_prefix("http://"))
        .unwrap_or("")
        .to_owned();
    let live = daemon.wait_line("fsonos serve: live", Duration::from_secs(20));
    s.check(
        "live",
        "daemon",
        "serve is live with FakeSpotify",
        !api.is_empty() && live.is_some(),
        daemon.seen.join("\n"),
    );

    let initial = sync_until(&api, Duration::from_secs(30), |state| {
        state["running"] == false && state["last"]["at"].as_i64().is_some()
    });
    let mut last_at = initial["last"]["at"].as_i64().unwrap_or(0);
    s.check(
        "initial-refresh",
        "http",
        "initial library refresh completed",
        last_at > 0 && initial.get("error").is_none(),
        initial.to_string(),
    );

    // Warm up one GET /doctor and GET /zones pass so lazy one-time caches
    // (e.g., per-speaker LAN lanes) settle before measuring per-refresh growth.
    let _ = http(&api, "GET", "/doctor", &[], "");
    let _ = http(&api, "GET", "/zones", &[], "");

    #[cfg(target_os = "linux")]
    let (total_before, db_before, kinds_before) = proc_fd_summary(daemon.pid());

    run_refresh_rounds(&mut s, &api, &clock, &mut now, &mut last_at);

    #[cfg(target_os = "linux")]
    {
        let (total_after, db_after, kinds_after) = proc_fd_summary(daemon.pid());
        s.check(
            "db-fd-count",
            "runtime",
            "repeated library refreshes open no additional fsonos.db descriptors",
            db_after == db_before,
            format!("fsonos.db fds: before={db_before} after={db_after}"),
        );
        s.check(
            "total-fd-count",
            "runtime",
            "total open descriptors stay bounded across 5 refreshes and doctor checks",
            total_after <= total_before + 4,
            format!(
                "total fds: before={total_before} ({kinds_before:?}) after={total_after} ({kinds_after:?})"
            ),
        );
    }

    let code = daemon.interrupt(Duration::from_secs(10));
    s.check(
        "stop",
        "daemon",
        "SIGINT stops serve cleanly",
        code == Some(0),
        format!("exit={code:?}"),
    );
    s.finish();
}
