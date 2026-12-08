//! `fsonos mcp` speaks MCP over stdio. Spawns the real binary, initializes a
//! session, lists the tools, round-trips `echo`, and checks that a control
//! tool the house policy denies answers a coded tool error (on the 2024-11-05
//! era) without touching the network.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Session {
    fn start() -> Self {
        Self::start_in(&std::env::temp_dir().join("fsonos-mcp-stdio-default"))
    }

    /// Start `fsonos mcp` with `data_dir` as its data directory.
    fn start_in(data_dir: &Path) -> Self {
        Self::spawn(data_dir, &[])
    }

    /// Start `fsonos mcp <args>` with the default data directory.
    fn start_with(args: &[&str]) -> Self {
        Self::spawn(&std::env::temp_dir().join("fsonos-mcp-stdio-default"), args)
    }

    fn spawn(data_dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fsonos"))
            .arg("mcp")
            .args(args)
            .env_remove("FSONOS_MCP_PROFILE")
            .env("RUST_LOG", "warn")
            .env("FSONOS_DATA_DIR", data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn fsonos mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{msg}").expect("write request");
        stdin.flush().expect("flush");
    }

    /// Next JSON-RPC message carrying `id` (skips notifications / log lines).
    fn response(&self, id: u64) -> Value {
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(20))
                .expect("server answered within 20s");
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                panic!("non-JSON on MCP stdout: {line}");
            };
            if msg["id"] == id {
                return msg;
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn echo_tool_round_trips_over_stdio() {
    let mut s = Session::start();

    s.send(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "fsonos-test", "version": "0"}
        }
    }));
    let init = s.response(1);
    assert_eq!(init["result"]["serverInfo"]["name"], "fsonos", "{init}");
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05", "{init}");
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    s.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let list = s.response(2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert!(tools.iter().any(|t| t["name"] == "echo"), "{list}");

    let text = "Ada\u{2019}s Studio \u{2014} hello";
    s.send(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": text}}
    }));
    let call = s.response(3);
    assert_ne!(call["result"]["isError"], true, "{call}");
    assert_eq!(call["result"]["content"][0]["text"], text, "{call}");
}

fn initialize(s: &mut Session) {
    s.send(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "fsonos-test", "version": "0"}
        }
    }));
    s.response(1);
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
}

/// `--profile essentials` offers just the tools most agent tasks need,
/// a far shorter tools/list than the full set (both sizes are printed).
#[test]
fn the_essentials_profile_offers_only_the_essential_tools() {
    let list = |args: &[&str]| {
        let mut s = Session::start_with(args);
        initialize(&mut s);
        s.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        s.response(2)
    };
    let names = |list: &Value| -> Vec<String> {
        let mut names: Vec<String> = list["result"]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    };
    let full = list(&[]);
    let essentials = list(&["--profile", "essentials"]);
    let mut want: Vec<String> = fsonos_mcp::ESSENTIALS
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
    want.sort();
    assert_eq!(names(&essentials), want, "{essentials}");
    let every = names(&full);
    assert!(want.iter().all(|n| every.contains(n)), "{every:?}");
    let bytes = |list: &Value| list["result"].to_string().len();
    let (all, few) = (bytes(&full), bytes(&essentials));
    eprintln!(
        "tools/list: full {} tools, {all} bytes (~{} tokens); essentials {} tools, {few} bytes \
         (~{} tokens)",
        every.len(),
        all / 4,
        want.len(),
        few / 4
    );
    assert!(few * 3 < all, "essentials {few} bytes, full {all}");
}

#[test]
fn control_tools_are_advertised_with_their_arguments() {
    let mut s = Session::start();
    initialize(&mut s);
    s.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let list = s.response(2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let tool = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no {name} tool: {list}"))
    };
    assert_tool_descriptions(tools);
    assert_control_schemas(tool("set_volume"), tool("group"), tool("announce"));
    let edit = tool("update_schedule");
    assert_tool_arguments(
        edit,
        &["id", "expected_revision", "schedule"],
        &["id", "expected_revision", "schedule"],
    );
    assert_ne!(edit["annotations"]["readOnlyHint"], true);
    assert_ne!(edit["annotations"]["idempotentHint"], true);
    assert_tool_arguments(
        tool("configure_rooms"),
        &["expected_revision", "change"],
        &["expected_revision", "change"],
    );
    assert_eq!(
        tool("list_zones")["annotations"]["readOnlyHint"],
        true,
        "{list}"
    );
    assert_dj_start_and_steer_schemas(tool("dj_start"), tool("dj_steer"));
    assert_eq!(
        tool("dj_status")["annotations"]["readOnlyHint"],
        true,
        "{list}"
    );
    assert_music_tool_schemas(tools);
}

fn assert_music_tool_schemas(tools: &[Value]) {
    let tool = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    let rehearse = tool("dj_rehearse");
    assert_eq!(rehearse["annotations"]["readOnlyHint"], true, "{rehearse}");
    assert_tool_arguments(
        rehearse,
        &["zone", "works", "hours", "at", "mood", "seed"],
        &["zone"],
    );
    let queue_search = tool("search_queue");
    assert_eq!(queue_search["annotations"]["readOnlyHint"], true);
    assert_eq!(queue_search["annotations"]["idempotentHint"], true);
    assert_tool_arguments(
        queue_search,
        &["zone", "query", "offset", "limit", "expected_revision"],
        &["zone", "query"],
    );
    let queue_tracks = tool("add_tracks_to_queue");
    assert_ne!(queue_tracks["annotations"]["readOnlyHint"], true);
    assert_tool_arguments(
        queue_tracks,
        &["zone", "tracks", "next", "expected_revision"],
        &["zone", "tracks"],
    );
    let playlist = tool("playlist_contents");
    assert_eq!(playlist["annotations"]["readOnlyHint"], true);
    assert_eq!(playlist["annotations"]["idempotentHint"], true);
    assert_tool_arguments(
        playlist,
        &["playlist_uri", "offset", "limit", "q", "expected_revision"],
        &["playlist_uri"],
    );
    assert_native_playlist_schemas(
        tool("list_sonos_playlists"),
        tool("play_sonos_playlist"),
        tool("save_sonos_playlist"),
        tool("add_to_queue"),
    );
    for (name, fields) in [
        (
            "rename_sonos_playlist",
            vec!["zone", "playlist", "expected_revision", "title"],
        ),
        (
            "remove_sonos_playlist",
            vec!["zone", "playlist", "expected_revision"],
        ),
    ] {
        let schema = tool(name);
        assert_tool_arguments(schema, &fields, &fields);
        assert_ne!(schema["annotations"]["readOnlyHint"], true);
        assert_ne!(schema["annotations"]["idempotentHint"], true);
    }
    let inputs = tool("list_line_in");
    assert_tool_arguments(inputs, &["zone"], &["zone"]);
    assert_eq!(inputs["annotations"]["readOnlyHint"], true);
    assert_eq!(inputs["annotations"]["idempotentHint"], true);
    let input_play = tool("play_line_in");
    assert_tool_arguments(input_play, &["zone", "source"], &["zone", "source"]);
    assert_ne!(input_play["annotations"]["readOnlyHint"], true);
    assert_ne!(input_play["annotations"]["idempotentHint"], true);
    let native_contents = tool("sonos_playlist_contents");
    assert_eq!(native_contents["annotations"]["readOnlyHint"], true);
    assert_eq!(native_contents["annotations"]["idempotentHint"], true);
    assert_tool_arguments(
        native_contents,
        &["zone", "playlist", "offset", "limit", "expected_revision"],
        &["zone", "playlist"],
    );
    let selected = tool("sonos_playlist_track");
    assert_tool_arguments(
        selected,
        &["zone", "playlist", "position", "expected_revision", "mode"],
        &["zone", "playlist", "position", "expected_revision", "mode"],
    );
    assert_ne!(selected["annotations"]["readOnlyHint"], true);
    assert_ne!(selected["annotations"]["idempotentHint"], true);
    let selection = tool("sonos_playlist_tracks");
    assert_tool_arguments(
        selection,
        &[
            "zone",
            "playlist",
            "positions",
            "expected_revision",
            "mode",
            "expected_queue_revision",
        ],
        &["zone", "playlist", "positions", "expected_revision", "mode"],
    );
    assert_ne!(selection["annotations"]["readOnlyHint"], true);
    assert_ne!(selection["annotations"]["idempotentHint"], true);
    let composition = tool("append_sonos_playlist_tracks");
    assert_tool_arguments(
        composition,
        &[
            "zone",
            "playlist",
            "expected_revision",
            "source_revision",
            "positions",
            "source_playlist",
        ],
        &[
            "zone",
            "playlist",
            "expected_revision",
            "source_revision",
            "positions",
        ],
    );
    assert_ne!(composition["annotations"]["readOnlyHint"], true);
    assert_ne!(composition["annotations"]["idempotentHint"], true);
}

fn assert_tool_descriptions(tools: &[Value]) {
    let tool = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    for name in [
        "list_zones",
        "play",
        "pause",
        "resume",
        "next",
        "previous",
        "seek",
        "set_volume",
        "mute",
        "group",
        "ungroup",
        "dj_start",
        "dj_skip",
        "dj_stop",
        "dj_steer",
        "dj_status",
        "dj_moods",
        "dj_rehearse",
        "search_queue",
        "browse_library",
        "playlist_contents",
        "list_sonos_playlists",
        "list_line_in",
        "play_line_in",
        "tv_input",
        "sonos_playlist_contents",
        "sonos_playlist_track",
        "sonos_playlist_tracks",
        "play_sonos_playlist",
        "save_sonos_playlist",
        "rename_sonos_playlist",
        "remove_sonos_playlist",
        "append_sonos_playlist_tracks",
        "update_schedule",
        "room_configuration",
        "configure_rooms",
        "add_to_queue",
        "add_tracks_to_queue",
        "announce",
    ] {
        let t = tool(name);
        assert!(
            t["description"].as_str().is_some_and(|d| d.len() > 20),
            "{t}"
        );
    }
}

fn assert_native_playlist_schemas(list: &Value, play: &Value, save: &Value, queue: &Value) {
    assert_eq!(list["annotations"]["readOnlyHint"], true);
    assert_eq!(list["annotations"]["idempotentHint"], true);
    assert_tool_arguments(list, &["zone"], &["zone"]);
    assert_tool_arguments(play, &["zone", "playlist"], &["zone", "playlist"]);
    assert_tool_arguments(save, &["zone", "title"], &["zone", "title"]);
    assert_ne!(save["annotations"]["readOnlyHint"], true);
    assert_ne!(save["annotations"]["idempotentHint"], true);
    assert_tool_arguments(
        queue,
        &[
            "zone",
            "source_uri",
            "favorite",
            "playlist",
            "title",
            "next",
        ],
        &["zone"],
    );
}

fn assert_tool_arguments(tool: &Value, arguments: &[&str], required: &[&str]) {
    let schema = &tool["inputSchema"];
    for arg in arguments {
        assert!(
            schema["properties"].get(*arg).is_some(),
            "tool lacks {arg}: {tool}"
        );
    }
    assert_eq!(schema["required"], json!(required), "{tool}");
}

fn assert_control_schemas(volume: &Value, group: &Value, announcement: &Value) {
    assert_tool_arguments(volume, &["zone", "volume", "delta", "group"], &["zone"]);
    assert_eq!(group["inputSchema"]["required"], json!(["zone", "to"]));
    for arg in ["text", "chime", "wav_base64", "voice", "rooms", "volume"] {
        assert!(
            announcement["inputSchema"]["properties"].get(arg).is_some(),
            "announce lacks {arg}: {announcement}"
        );
    }
    assert!(
        announcement["inputSchema"]["properties"]
            .get("file")
            .is_none()
    );
}

fn assert_dj_start_and_steer_schemas(start: &Value, steer: &Value) {
    let steer = &steer["inputSchema"];
    for arg in [
        "mood",
        "include_composers",
        "energy_bias",
        "for_minutes",
        "clear",
    ] {
        assert!(
            steer["properties"].get(arg).is_some(),
            "dj_steer lacks {arg}: {steer}"
        );
    }
    assert_eq!(steer["required"], json!(["zone"]), "{steer}");
    let start = &start["inputSchema"];
    for (name, schema) in steer["properties"].as_object().unwrap() {
        if name != "clear" {
            assert_eq!(
                &start["properties"][name], schema,
                "dj_start must expose the same {name} argument as dj_steer"
            );
        }
    }
    assert!(start["properties"].get("clear").is_none());
    assert_eq!(start["required"], json!(["zone"]), "{start}");
}

#[test]
fn a_denied_tool_answers_policy_denied_before_any_speaker_io() {
    let dir = std::env::temp_dir().join(format!("fsonos-mcp-policy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("data dir");
    std::fs::write(
        dir.join("policy.toml"),
        "[clients.\"mcp-stdio\"]\ndeny = [\"pause\"]\n",
    )
    .expect("policy.toml");
    let mut s = Session::start_in(&dir);
    initialize(&mut s);
    s.send(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "pause", "arguments": {"zone": "Den"}}
    }));
    let call = s.response(2);
    assert_eq!(call["result"]["isError"], true, "{call}");
    let text = call["result"]["content"][0]["text"].as_str().expect("text");
    assert!(
        text.starts_with("POLICY_DENIED: mcp-stdio may not use pause"),
        "{call}"
    );
}
