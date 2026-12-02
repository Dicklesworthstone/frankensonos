//! A normal SIGINT must not cut off an already accepted speaker command.
//! The real daemon holds one SOAP mutation at a localhost proxy, closes new
//! work on both HTTP and MCP, then completes that mutation exactly once.

mod e2e;

use e2e::request_gate::RequestGate;
use e2e::{HttpAnswer, Scenario, http};
use fsonos_core::store::{ActionFilter, FILE_NAME, SqliteStore, Store};
use fsonos_proto::control::get_volume;
use fsonos_sim::SimHousehold;
use serde_json::{Value, json};
use std::time::Duration;

const ROOM: &str = "Living Room";

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
}

fn volume(api: &str, level: u8) -> std::io::Result<HttpAnswer> {
    http(
        api,
        "POST",
        "/volume",
        &[("Content-Type", "application/json")],
        &json!({ "zone": ROOM, "volume": level }).to_string(),
    )
}

fn mcp_volume(mcp: &str, level: u8) -> std::io::Result<HttpAnswer> {
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {
            "name": "set_volume",
            "arguments": { "zone": ROOM, "volume": level },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    });
    http(
        mcp,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "set_volume"),
        ],
        &call.to_string(),
    )
}

fn verify_completed(s: &mut Scenario, code: Option<i32>, answer: std::io::Result<HttpAnswer>) {
    let observed = get_volume(&s.lan(), s.ip(ROOM));
    s.check(
        "finished",
        "sim",
        "the accepted mutation completes before a clean daemon exit",
        code == Some(0) && observed.as_ref().is_ok_and(|level| *level == 13),
        format!("exit {code:?}, volume {observed:?}, reply {answer:?}"),
    );
    // The proxy can forward a held write after the daemon exits. Only the
    // daemon can record its completed result, so speaker state alone is not
    // evidence that shutdown kept the admitted worker alive until completion.
    let store = SqliteStore::open(&s.dir().join("data").join(FILE_NAME)).unwrap();
    let actions = store.recent_actions(&ActionFilter::default()).unwrap();
    let receipts: Vec<_> = actions
        .iter()
        .filter(|logged| {
            logged.action.surface == "serve" && logged.action.intent.starts_with("set_volume")
        })
        .collect();
    s.check(
        "durable-receipt",
        "store",
        "the daemon persisted the accepted command's successful result before exit",
        receipts.len() == 1
            && receipts[0].action.decision == "allow"
            && receipts[0].action.result.ends_with("volume is 13"),
        format!("{receipts:?}"),
    );
    let mutations = s
        .sim_handle()
        .unwrap()
        .soap_log()
        .into_iter()
        .filter(|entry| entry.action == "SetVolume")
        .count();
    s.check(
        "exactly-once",
        "sim",
        "only the admitted write reached a speaker; shutdown never replays it",
        mutations == 1,
        format!("{mutations} SetVolume calls"),
    );
}

fn shutdown_with_accepted_mutation(mcp_request: bool) {
    let surface = if mcp_request { "mcp" } else { "http" };
    let mut s = Scenario::start(&format!("shutdown-{surface}"));
    s.sim(SimHousehold::standard());
    let gate = RequestGate::routed(&s, ROOM, "#SetVolume");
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
        .expect("the daemon listens");
    let api = field(&ready, "http")
        .and_then(|url| url.strip_prefix("http://"))
        .expect("the HTTP listener")
        .to_owned();
    let mcp = field(&ready, "mcp")
        .and_then(|url| url.strip_prefix("http://"))
        .and_then(|url| url.strip_suffix("/mcp"))
        .expect("the MCP listener")
        .to_owned();
    assert!(
        daemon
            .wait_line("fsonos serve: live", Duration::from_secs(20))
            .is_some()
    );
    let (request_api, request_mcp) = (api.clone(), mcp.clone());
    let accepted = std::thread::spawn(move || {
        if mcp_request {
            mcp_volume(&request_mcp, 13)
        } else {
            volume(&request_api, 13)
        }
    });
    assert!(
        gate.wait(Duration::from_secs(5)).is_some(),
        "the admitted command reached its held SOAP write"
    );
    // Send the signal without waiting for completion: the command is held.
    let _ = daemon.interrupt(Duration::ZERO);
    assert!(
        daemon
            .wait_line("fsonos serve: stopping", Duration::from_secs(5))
            .is_some()
    );
    s.check(
        "draining",
        surface,
        "the daemon remains alive while an accepted mutation is held",
        daemon.running(),
        daemon.seen.join("\n"),
    );
    let refused = volume(&api, 14);
    s.check(
        "refuse-http",
        "http",
        "new HTTP commands are refused before execution during shutdown",
        refused.as_ref().is_ok_and(|(status, _, body)| {
            *status == 503
                && serde_json::from_str::<Value>(body)
                    .is_ok_and(|value| value["code"] == "NOT_READY")
        }),
        format!("{refused:?}"),
    );
    let refused = mcp_volume(&mcp, 15);
    s.check(
        "refuse-mcp",
        "mcp",
        "new MCP commands share the same closed admission",
        refused
            .as_ref()
            .is_ok_and(|(_, _, body)| body.contains("NOT_READY")),
        format!("{refused:?}"),
    );
    s.check(
        "still-draining",
        surface,
        "the daemon is still alive after refusing new work while the admitted write is held",
        daemon.running(),
        daemon.seen.join("\n"),
    );
    gate.release();
    // A response can race transport shutdown. The persisted receipt and
    // speaker state prove completion even when the caller loses its response.
    let answer = accepted.join().expect("the request worker returns");
    let code = daemon.interrupt(Duration::from_secs(10));
    verify_completed(&mut s, code, answer);
    drop(gate);
    s.finish();
}

#[test]
fn shutdown_finishes_an_accepted_http_command() {
    shutdown_with_accepted_mutation(false);
}

#[test]
fn shutdown_finishes_an_accepted_mcp_command() {
    shutdown_with_accepted_mutation(true);
}
