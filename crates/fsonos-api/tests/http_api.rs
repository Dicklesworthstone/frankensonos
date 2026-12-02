//! The HTTP API over a real loopback socket: zones, control, the house
//! policy, and the coded failures, against a canned speaker transport.

use asupersync::Cx;
use asupersync::http::Client as HttpClient;
use asupersync::runtime::{Runtime, RuntimeBuilder, reactor::create_reactor};
use fastapi::{ServerConfig, TcpServer};
use fsonos_api::{Surface, WebPolicy};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::{HouseholdState, Room};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{Generation, Player, PlayerId, ZoneGroup};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[path = "http_api/dj_rehearse_set.rs"]
mod dj_rehearse_set;
#[path = "http_api/reviewed_transport.rs"]
mod reviewed_transport;
#[path = "http_api/room_configuration.rs"]
mod room_configuration;
#[path = "http_api/scene_revisions.rs"]
mod scene_revisions;
#[path = "http_api/schedule_update.rs"]
mod schedule_update;
#[path = "http_api/schema_enums.rs"]
mod schema_enums;
#[path = "http_api/source_control.rs"]
mod source_control;

fn runtime() -> Runtime {
    RuntimeBuilder::current_thread()
        .with_reactor(create_reactor().expect("reactor"))
        .blocking_threads(0, 4)
        .build()
        .expect("runtime")
}

const GROUPED_HOUSE: &str = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_LIV" ID="g">
  <ZoneGroupMember UUID="RINCON_LIV" ZoneName="Living Room" SWGen="2"
    Location="http://192.0.2.10:1400/xml/device_description.xml"/>
  <ZoneGroupMember UUID="RINCON_KIT" ZoneName="Kitchen" SWGen="2"
    Location="http://192.0.2.11:1400/xml/device_description.xml"/>
</ZoneGroup></ZoneGroups>"#;

/// Answers topology with [`house`]'s layout and other actions with success
/// and `out_args`; records actions.
struct Canned {
    out_args: &'static str,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Transport for Canned {
    fn soap_post(&self, _: IpAddr, _: &str, action: &str, _: &str) -> Result<String, ProtoError> {
        let action = action
            .trim_matches('"')
            .rsplit('#')
            .next()
            .unwrap_or_default()
            .to_string();
        self.sent.lock().unwrap().push(action.clone());
        let out_args = if action == "GetZoneGroupState" {
            fsonos_proto::soap::args_xml(&[("ZoneGroupState", GROUPED_HOUSE)])
        } else {
            self.out_args.to_string()
        };
        Ok(format!(
            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
             <u:{action}Response xmlns:u=\"urn:x\">{}</u:{action}Response></s:Body></s:Envelope>",
            out_args
        ))
    }
}

/// The device accepted a command, but the worker failed before returning it.
struct PanicAfterWrite(Canned);

impl Transport for PanicAfterWrite {
    fn soap_post(
        &self,
        ip: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let result = self.0.soap_post(ip, path, action, body);
        if action.trim_matches('"').ends_with("#Next") {
            panic!("worker failed after the device accepted Next");
        }
        result
    }
}

/// One S2 household: `Living Room` coordinating `Kitchen`.
fn house() -> Vec<HouseholdState> {
    let id = |s: &str| PlayerId(s.into());
    let player = |pid: &str, room: &str| Player {
        id: id(pid),
        room_name: room.into(),
        ip: if pid == "RINCON_LIV" {
            "192.0.2.10"
        } else {
            "192.0.2.11"
        }
        .parse()
        .unwrap(),
        model: String::new(),
        generation: Generation::S2,
    };
    let room = |name: &str, pid: &str| Room {
        name: name.into(),
        primary: id(pid),
        players: vec![id(pid)],
        missing: Vec::new(),
        coordinator: id("RINCON_LIV"),
    };
    vec![HouseholdState {
        players: vec![
            player("RINCON_LIV", "Living Room"),
            player("RINCON_KIT", "Kitchen"),
        ],
        groups: vec![ZoneGroup {
            coordinator: id("RINCON_LIV"),
            members: vec![id("RINCON_LIV"), id("RINCON_KIT")],
        }],
        rooms: vec![
            room("Living Room", "RINCON_LIV"),
            room("Kitchen", "RINCON_KIT"),
        ],
        ..Default::default()
    }]
}

/// The API over the canned transport and [`house`], answering every caller
/// as `client`.
fn app(
    out_args: &'static str,
    sent: &Arc<Mutex<Vec<String>>>,
    client: &Client,
    web: &WebPolicy,
) -> fastapi::App {
    app_with(
        out_args,
        sent,
        Policy::default(),
        &fsonos_api::Identity::fixed(client.clone()),
        web,
    )
}

/// [`app`] under `policy`, identifying callers by `identity`.
fn app_with(
    out_args: &'static str,
    sent: &Arc<Mutex<Vec<String>>>,
    policy: Policy,
    identity: &fsonos_api::Identity,
    web: &WebPolicy,
) -> fastapi::App {
    let surface = Surface::new(
        Box::new(Canned {
            out_args,
            sent: Arc::clone(sent),
        }),
        Box::new(|_| Ok(house())),
        policy,
        Box::new(SystemClock),
    );
    fsonos_api::app(&Arc::new(surface), identity, web)
}

struct Api {
    addr: SocketAddr,
    server: Arc<TcpServer>,
    thread: Option<JoinHandle<()>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Api {
    /// The API on an ephemeral loopback port, answering as `client`.
    fn start(out_args: &'static str, client: &Client) -> Self {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
        let app = app(out_args, &sent, client, &web);
        Self::serve(app, sent, &web)
    }

    /// `app` on an ephemeral loopback port.
    fn serve(app: fastapi::App, sent: Arc<Mutex<Vec<String>>>, web: &WebPolicy) -> Self {
        let app = Arc::new(app);
        let config = ServerConfig::new("127.0.0.1:0").with_allowed_hosts(web.hosts().to_vec());
        let server = Arc::new(TcpServer::new(config));
        let (addr_tx, addr_rx) = mpsc::channel();
        let thread = {
            let server = Arc::clone(&server);
            thread::spawn(move || {
                runtime().block_on(async move {
                    let cx = Cx::current().expect("ambient Cx");
                    let listener = asupersync::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind loopback");
                    addr_tx
                        .send(listener.local_addr().expect("local addr"))
                        .expect("report addr");
                    let _ = server.serve_on_app(&cx, listener, app).await;
                });
            })
        };
        let addr = addr_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("server ready");
        Self {
            addr,
            server,
            thread: Some(thread),
            sent,
        }
    }

    fn get(&self, path: &str) -> (u16, Value) {
        self.call(path, None)
    }

    fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        self.call(path, Some(body.to_string()))
    }

    fn call(&self, path: &str, body: Option<String>) -> (u16, Value) {
        let url = format!("http://{}{path}", self.addr);
        let (status, bytes) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = HttpClient::default_for_runtime(&cx);
            let request = match body {
                Some(body) => http
                    .post(url)
                    .header("Content-Type", "application/json")
                    .body(body),
                None => http.get(url),
            };
            let resp = request.send(&cx).await.expect("HTTP round trip");
            (resp.status, resp.body)
        });
        let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!(
                "{path}: non-JSON body {:?}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (status, value)
    }

    /// A raw request with exactly these headers; returns the status code
    /// and the body.
    fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(self.addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        for (name, value) in headers {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("Connection: close\r\nContent-Length: ");
        request.push_str(&body.len().to_string());
        request.push_str("\r\n\r\n");
        request.push_str(body);
        stream.write_all(request.as_bytes()).expect("send");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        let status = answer
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let body = answer
            .split_once("\r\n\r\n")
            .map_or("", |(_, b)| b)
            .to_string();
        (status, body)
    }

    fn host(&self) -> String {
        self.addr.to_string()
    }

    fn actions(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

/// Give the ordinary read and explicit scan different results so a cached
/// inventory cannot accidentally satisfy the refresh.
fn discovery_api(policy: Policy) -> (Api, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let surface = Surface::new(
        Box::new(Canned {
            out_args: "",
            sent: Arc::clone(&sent),
        }),
        Box::new(|_| Ok(house())),
        policy,
        Box::new(SystemClock),
    )
    .with_discovery(Box::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        let mut households = house();
        households[0].players[0].model = "Freshly observed".into();
        Ok(fsonos_core::inventory::Survey {
            households,
            unreachable: vec![("192.0.2.12".into(), "device timed out".into())],
            ssdp_error: Some("multicast unavailable".into()),
            ..Default::default()
        })
    }));
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let identity = fsonos_api::Identity::fixed(Client::LoopbackHttp);
    let app = fsonos_api::app(&Arc::new(surface), &identity, &web);
    (Api::serve(app, sent, &web), calls)
}

#[test]
fn discovery_refresh_returns_diagnostics_and_updates_the_inventory() {
    use std::sync::atomic::Ordering;
    let (api, calls) = discovery_api(Policy::default());
    let (status, initial) = api.get("/players");
    assert_eq!(status, 200, "{initial}");
    let (status, invalid) = api.post("/discovery/refresh", &json!({"seeds": ["192.0.2.20"]}));
    assert_eq!(status, 422, "{invalid}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (status, found) = api.post("/discovery/refresh", &json!({}));
    assert_eq!(status, 200, "{found}");
    assert_eq!(
        found["unreachable"],
        json!([["192.0.2.12", "device timed out"]])
    );
    assert_eq!(found["ssdp_error"], "multicast unavailable");
    assert_ne!(found["players"], initial);
    let (status, players) = api.get("/players");
    assert_eq!(status, 200);
    assert_eq!(players, found["players"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn discovery_refresh_checks_both_permissions_before_contacting_the_lan() {
    use std::sync::atomic::Ordering;
    for tool in ["list_players", "refresh_discovery"] {
        let policy =
            Policy::from_toml(&format!("[clients.\"loopback-http\"]\ndeny = [\"{tool}\"]"))
                .unwrap();
        let (api, calls) = discovery_api(policy);
        let (status, denied) = api.post("/discovery/refresh", &json!({}));
        assert_eq!(status, 403, "{tool}: {denied}");
        assert_eq!(denied["code"], "POLICY_DENIED");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn a_worker_panic_after_a_control_reports_an_uncertain_outcome_without_retrying() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let surface = Surface::new(
        Box::new(PanicAfterWrite(Canned {
            out_args: "",
            sent: Arc::clone(&sent),
        })),
        Box::new(|_| Ok(house())),
        Policy::default(),
        Box::new(SystemClock),
    );
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let app = fsonos_api::app(
        &Arc::new(surface),
        &fsonos_api::Identity::fixed(Client::Cli),
        &web,
    );
    let api = Api::serve(app, sent, &web);
    let (status, body) = api.post("/next", &json!({"zone":"Kitchen"}));
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["code"], "OUTCOME_UNCERTAIN");
    assert_eq!(body["retryable"], false);
    assert!(body["hint"].as_str().unwrap().contains("do not"));
    assert_eq!(
        api.actions()
            .iter()
            .filter(|action| *action == "Next")
            .count(),
        1,
        "the dispatched command is never replayed"
    );
    assert_eq!(api.get("/health").0, 200, "the listener stays available");
}

#[test]
fn a_read_worker_panic_remains_an_internal_failure() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let surface = Surface::new(
        Box::new(Canned {
            out_args: "",
            sent: Arc::clone(&sent),
        }),
        Box::new(|_| panic!("the inventory read failed")),
        Policy::default(),
        Box::new(SystemClock),
    );
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let app = fsonos_api::app(
        &Arc::new(surface),
        &fsonos_api::Identity::fixed(Client::Cli),
        &web,
    );
    let api = Api::serve(app, sent, &web);
    let (status, body) = api.get("/zones");
    assert_eq!(status, 500, "{body}");
    assert_eq!(body["code"], "INTERNAL");
    assert!(api.actions().is_empty());
}

#[test]
fn announcement_job_routes_distinguish_empty_history_and_invalid_or_retired_ids() {
    let api = Api::start("", &Client::LoopbackHttp);
    assert_eq!(api.get("/announcements"), (200, json!([])));
    let id = "0123456789abcdef0123456789abcdef";
    for (status, body) in [
        api.get(&format!("/announcements/{id}")),
        api.post(&format!("/announcements/{id}/cancel"), &json!({})),
    ] {
        assert_eq!(status, 404, "{body}");
        assert_eq!(body["code"], "NO_MATCH");
    }
    for (status, body) in [
        api.get("/announcements/not-a-job"),
        api.post("/announcements/not-a-job/cancel", &json!({})),
        api.post(
            &format!("/announcements/{id}/cancel"),
            &json!({"rooms":["Kitchen"]}),
        ),
    ] {
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["code"], "INVALID_ARGUMENT");
    }
    assert!(api.sent.lock().unwrap().is_empty());
}

#[test]
fn announcement_job_writes_authorize_before_any_speaker_io() {
    let api = Api::start("", &Client::Unknown);
    for (path, request) in [
        (
            "/announcements",
            json!({"chime":"bell","rooms":["Kitchen"]}),
        ),
        (
            "/announcements/0123456789abcdef0123456789abcdef/cancel",
            json!({}),
        ),
    ] {
        let (status, body) = api.post(path, &request);
        assert_eq!(status, 403, "{body}");
        assert_eq!(body["code"], "POLICY_DENIED");
    }
    assert!(api.sent.lock().unwrap().is_empty());
}

#[test]
fn announcement_job_routes_publish_typed_status_and_cancellation_schemas() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, doc) = api.get("/openapi.json");
    assert_eq!(status, 200);
    for (path, method, operation) in [
        ("/announcements", "post", "announce_start"),
        ("/announcements", "get", "list_announcements"),
        ("/announcements/{id}", "get", "get_announcement"),
        ("/announcements/{id}/cancel", "post", "cancel_announcement"),
    ] {
        let route = &doc["paths"][path][method];
        assert_eq!(route["operationId"], operation);
        assert!(route["responses"]["200"].is_object(), "{path}: {route}");
    }
    assert!(
        doc["paths"]["/announce"]["post"].is_object(),
        "legacy synchronous route remains available"
    );
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.shutdown();
        drop(std::net::TcpStream::connect(self.addr));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn zones_list_and_one_zone_by_percent_encoded_name() {
    let api = Api::start(
        "<CurrentTransportState>PLAYING</CurrentTransportState>",
        &Client::LoopbackHttp,
    );
    let (status, zones) = api.get("/zones");
    assert_eq!(status, 200, "{zones}");
    assert_eq!(zones[0]["members"], json!(["Living Room", "Kitchen"]));
    assert_eq!(zones[0]["transport_state"], "playing");

    let (status, zone) = api.get("/zones/living%20room");
    assert_eq!(status, 200, "{zone}");
    assert_eq!(zone["coordinator_room"], "Living Room");

    let (status, err) = api.get("/zones/Kitchn");
    assert_eq!(status, 404, "{err}");
    assert_eq!(err["code"], "UNKNOWN_ROOM");
    assert_eq!(err["suggestions"], json!(["Kitchen@S2"]));
}

#[test]
fn state_routes_expose_renderer_failures_without_changing_playback() {
    for (reply, status) in [
        (
            "<CurrentTransportState>STOPPED</CurrentTransportState><CurrentTransportStatus>ERROR_OCCURRED</CurrentTransportStatus>",
            Some("ERROR_OCCURRED"),
        ),
        (
            "<CurrentTransportState>STOPPED</CurrentTransportState><CurrentTransportStatus>OK</CurrentTransportStatus>",
            Some("OK"),
        ),
        (
            "<CurrentTransportState>STOPPED</CurrentTransportState>",
            None,
        ),
    ] {
        let api = Api::start(reply, &Client::LoopbackHttp);
        let (code, state) = api.get("/zones/Kitchen/state");
        assert_eq!(code, 200, "{state}");
        assert_eq!(state["transport_state"], "stopped");
        assert_eq!(
            state.get("transport_status").and_then(Value::as_str),
            status
        );
        assert_eq!(state["zone"]["coordinator_room"], "Living Room");
        assert!(
            api.sent
                .lock()
                .unwrap()
                .iter()
                .all(|action| action.starts_with("Get"))
        );
    }
}

#[test]
fn now_playing_reads_the_track_once_for_a_group_and_never_changes_the_speakers() {
    let api = Api::start(
        "<CurrentTransportState>PLAYING</CurrentTransportState><CurrentTransportStatus>OK</CurrentTransportStatus><Track>3</Track><TrackURI>test:music</TrackURI>",
        &Client::LoopbackHttp,
    );
    let (status, report) = api.get("/now-playing");
    assert_eq!(status, 200, "{report}");
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0]["zone"]["members"],
        json!(["Living Room", "Kitchen"])
    );
    assert_eq!(groups[0]["zone"]["transport_state"], "playing");
    assert_eq!(groups[0]["track"]["uri"], "test:music");
    assert_eq!(groups[0]["track"]["queue_position"], 3);
    assert_eq!(api.actions(), ["GetTransportInfo", "GetPositionInfo"]);
}

#[test]
fn control_routes_address_the_coordinator() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, out) = api.post("/pause", &json!({ "zone": "Kitchen" }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["done"], "paused Living Room's group");
    assert_eq!(out["changed"], true);
    let (status, _) = api.post("/group", &json!({ "zone": "Kitchen", "to": "Living Room" }));
    assert_eq!(status, 200);
    let (status, out) = api.post("/ungroup", &json!({ "zone": "Kitchen" }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(
        api.actions(),
        [
            "GetZoneGroupState",
            "Pause",
            "GetZoneGroupState",
            "SetAVTransportURI",
        ],
        "ungroup: the room joins itself (docs/PROTOCOL.md §6)"
    );
}

#[test]
fn control_routes_accept_a_set_of_rooms() {
    // Living Room and Kitchen share a group: pausing everywhere pauses it once.
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, out) = api.post("/pause", &json!({ "zone": "everywhere" }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["done"], "paused Living Room's group");
    assert_eq!(api.actions(), ["GetZoneGroupState", "Pause"]);
    // Ungrouping everywhere takes the member out; Living Room plays on.
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, out) = api.post("/ungroup", &json!({ "zone": "everywhere" }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["done"], "Kitchen plays on its own");
    // Muting all reaches each room's own player.
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, out) = api.post("/mute", &json!({ "zone": "all", "mute": true }));
    assert_eq!(status, 200, "{out}");
    let actions = api.actions();
    assert_eq!(
        actions.iter().filter(|a| *a == "SetMute").count(),
        2,
        "{actions:?}"
    );
}

#[test]
fn fades_ramp_volume_and_fade_out_before_pausing() {
    // A ramp sends the level in steps, not one jump.
    let api = Api::start("<CurrentVolume>10</CurrentVolume>", &Client::LoopbackHttp);
    let (status, out) = api.post(
        "/volume/fade",
        &json!({ "zone": "Kitchen", "volume": 30, "fade_secs": 1 }),
    );
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["done"], "ramped Kitchen's volume to 30 over 1s");
    let sets = api.actions().iter().filter(|a| *a == "SetVolume").count();
    assert!(sets > 1, "a ramp, not a jump: {sets}");
    // A fade out pauses the group after the fade.
    let api = Api::start("<CurrentVolume>10</CurrentVolume>", &Client::LoopbackHttp);
    let (status, out) = api.post("/pause/fade", &json!({ "zone": "Kitchen", "fade_secs": 1 }));
    assert_eq!(status, 200, "{out}");
    assert!(
        api.actions().iter().any(|a| a == "Pause"),
        "{:?}",
        api.actions()
    );
    // No fade: each speaker ramps itself, and the call answers at once.
    let api = Api::start(
        "<CurrentVolume>10</CurrentVolume><RampTime>20</RampTime>",
        &Client::LoopbackHttp,
    );
    let (status, out) = api.post("/volume/fade", &json!({ "zone": "Kitchen", "volume": 30 }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(
        out["done"],
        "ramping Kitchen's volume to 30 at each speaker's own pace (about 20s)"
    );
    let actions = api.actions();
    assert!(actions.iter().any(|a| a == "RampToVolume"), "{actions:?}");
    assert!(!actions.iter().any(|a| a == "SetVolume"), "{actions:?}");
    // Out-of-range fades and a missing level are refused.
    for bad in [
        json!({ "zone": "Kitchen", "volume": 30, "fade_secs": 61 }),
        json!({ "zone": "Kitchen", "volume": 130, "fade_secs": 5 }),
    ] {
        let (status, err) = api.post("/volume/fade", &bad);
        assert_eq!(status, 422, "{bad}: {err}");
        assert_eq!(err["code"], "INVALID_ARGUMENT", "{bad}");
    }
}

#[test]
fn agents_over_http_are_volume_capped_with_a_note() {
    let api = Api::start("<CurrentVolume>60</CurrentVolume>", &Client::LoopbackHttp);
    let (status, out) = api.post("/volume", &json!({ "zone": "Kitchen", "volume": 100 }));
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["volume"], 70);
    assert_eq!(out["notes"][0]["code"], "VOLUME_CLAMPED");
    assert_eq!(
        api.actions(),
        [
            "GetZoneGroupState",
            "GetVolume",
            "GetZoneGroupState",
            "SetVolume"
        ]
    );
}

#[test]
fn bad_requests_are_coded() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, err) = api.post("/pause", &json!({ "room": "Kitchen" }));
    assert_eq!(status, 422, "{err}");
    assert_eq!(err["code"], "INVALID_ARGUMENT");
    assert!(
        err["detail"]
            .as_str()
            .unwrap()
            .contains("unknown field `room`")
    );
    let (status, err) = api.post("/volume", &json!({ "zone": "Kitchen", "volume": 101 }));
    assert_eq!(
        (status, err["code"].as_str()),
        (422, Some("INVALID_ARGUMENT"))
    );
    let (status, err) = api.post("/dj/start", &json!({ "zone": "Kitchen" }));
    assert_eq!(
        (status, err["code"].as_str()),
        (501, Some("NOT_IMPLEMENTED"))
    );
    assert_eq!(api.actions(), Vec::<String>::new());
}

#[test]
fn playlist_save_rejects_overwrite_payloads_bad_titles_and_unknown_callers_before_speaker_io() {
    let api = Api::start("", &Client::LoopbackHttp);
    for body in [
        json!({"zone":"Kitchen", "title":"Mix", "object_id":"SQ:1"}),
        json!({"zone":"Kitchen", "title":"Mix", "overwrite":true}),
        json!({"zone":"Kitchen", "title":"Mix", "metadata":"untrusted"}),
        json!({"zone":"Kitchen", "title":""}),
        json!({"zone":"Kitchen", "title":"A\nB"}),
        json!({"zone":"Kitchen", "title":"é".repeat(512)}),
        json!({"zone":" ", "title":"Mix"}),
    ] {
        let (status, failure) = api.post("/sonos/playlists/save", &body);
        assert_eq!(status, 422, "{body}: {failure}");
        assert_eq!(failure["code"], "INVALID_ARGUMENT");
    }
    assert!(api.actions().is_empty());
    let unknown = Api::start("", &Client::Unknown);
    let (status, failure) = unknown.post(
        "/sonos/playlists/save",
        &json!({"zone":"Kitchen", "title":"Mix"}),
    );
    assert_eq!(status, 403, "{failure}");
    assert_eq!(failure["code"], "POLICY_DENIED");
    assert!(unknown.actions().is_empty());
}

#[test]
fn unknown_callers_may_read_but_not_control() {
    let api = Api::start("", &Client::Unknown);
    let (status, _) = api.get("/zones");
    assert_eq!(status, 200);
    let (status, err) = api.post("/pause", &json!({ "zone": "Kitchen" }));
    assert_eq!(status, 403, "{err}");
    assert_eq!(err["code"], "POLICY_DENIED");
    assert_eq!(err["retryable"], false);
    // Reading the zone's state is all an unknown caller caused.
    assert_eq!(api.actions(), ["GetTransportInfo"]);
}

#[test]
fn native_input_routes_reject_invalid_requests_before_speaker_io() {
    let api = Api::start("", &Client::LoopbackHttp);
    for path in [
        "/line-in",
        "/line-in?zone=",
        "/line-in?zone=Den&zone=Other",
        "/line-in?zone=Den&mode=append",
    ] {
        let (status, body) = api.get(path);
        assert_eq!(status, 422, "{path}: {body}");
        assert_eq!(body["code"], "INVALID_ARGUMENT");
    }
    for body in [
        json!({"zone":"Den"}),
        json!({"zone":"Den", "source":""}),
        json!({"zone":"Den", "source":"Office", "mode":"append"}),
        json!({"zone":"Den", "source":"Office", "source_uri":"x-rincon-stream:arbitrary"}),
    ] {
        let (status, reply) = api.post("/line-in/play", &body);
        assert_eq!(status, 422, "{body}: {reply}");
    }
    assert!(api.sent.lock().unwrap().is_empty());
    let unknown = Api::start("", &Client::Unknown);
    let (status, body) = unknown.post(
        "/line-in/play",
        &json!({"zone":"Kitchen", "source":"Office"}),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "POLICY_DENIED");
    assert!(unknown.sent.lock().unwrap().is_empty());
}

#[test]
fn a_tailnet_caller_is_named_by_the_tailnet() {
    // As on a tailnet listener: callers are `unknown` unless the tailnet
    // names them. The namer stands in for Tailscale's WhoIs and knows this
    // test's (loopback) peer, so the server must hand it the caller's
    // address (the RemoteAddr patch in vendor/fastapi-http).
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let start = |name: Option<&'static str>| {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let identity =
            fsonos_api::Identity::fixed(Client::Unknown).with_tailnet(move |peer: IpAddr| {
                name.filter(|_| peer.is_loopback()).map(str::to_owned)
            });
        let app = app_with("", &sent, Policy::default(), &identity, &web);
        Api::serve(app, sent, &web)
    };
    let named = start(Some("grace@example.com"));
    let (status, policy) = named.get("/policy");
    assert_eq!(
        (status, policy["you"].as_str()),
        (200, Some("grace@example.com"))
    );
    let (status, out) = named.post("/pause", &json!({ "zone": "Kitchen" }));
    assert_eq!(status, 200, "a named caller has its own policy: {out}");
    drop(named);

    let unnamed = start(None);
    let (_, policy) = unnamed.get("/policy");
    assert_eq!(policy["you"], "unknown");
    let (status, err) = unnamed.post("/pause", &json!({ "zone": "Kitchen" }));
    assert_eq!(
        status, 403,
        "a caller the tailnet can't name stays read-only: {err}"
    );
}

#[test]
fn a_foreign_host_is_refused_dns_rebinding() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, _) = api.raw("GET", "/zones", &[("Host", "evil.example")], "");
    assert_eq!(status, 400, "a Host the listener does not own is refused");
    let (status, _) = api.raw(
        "GET",
        "/health",
        &[("Host", &format!("localhost:{}", api.addr.port()))],
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(api.actions(), Vec::<String>::new());
}

#[test]
fn writes_must_be_json_so_no_preflight_posts_fail() {
    let api = Api::start("", &Client::LoopbackHttp);
    let host = api.host();
    let (status, body) = api.raw(
        "POST",
        "/pause",
        &[("Host", &host), ("Content-Type", "text/plain")],
        r#"{"zone":"Kitchen"}"#,
    );
    assert_eq!(status, 415, "{body}");
    assert!(body.contains("UNSUPPORTED_MEDIA_TYPE"), "{body}");
    let (status, _) = api.raw("POST", "/undo", &[("Host", &host)], "");
    assert_eq!(status, 415, "even an empty write needs the JSON type");
    assert_eq!(api.actions(), Vec::<String>::new());
}

#[test]
fn only_the_daemons_own_origins_may_call() {
    let api = Api::start("", &Client::LoopbackHttp);
    let host = api.host();
    let (status, body) = api.raw(
        "GET",
        "/zones",
        &[("Host", &host), ("Origin", "https://evil.example")],
        "",
    );
    assert_eq!(status, 403, "{body}");
    assert!(
        body.contains("UNTRUSTED_ORIGIN") && !body.contains("Access-Control"),
        "{body}"
    );
    let (status, body) = api.raw(
        "POST",
        "/pause",
        &[
            ("Host", &host),
            ("Origin", "https://localhost"),
            ("Content-Type", "application/json"),
        ],
        r#"{"zone":"Kitchen"}"#,
    );
    assert_eq!(status, 200, "the daemon's own origin may call: {body}");
    assert_eq!(api.actions(), ["GetZoneGroupState", "Pause"]);
}

#[test]
fn the_openapi_document_describes_every_route() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, doc) = api.get("/openapi.json");
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["info"]["title"], "FrankenSonos");

    // Every route the app serves is documented, and named.
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let served = app("", &Arc::default(), &Client::LoopbackHttp, &web);
    let mut documented = 0;
    for (method, path) in served.routes().filter(|(_, p)| *p != "/openapi.json") {
        let op = &doc["paths"][path][method.as_str().to_lowercase()];
        assert!(op["operationId"].is_string(), "{method:?} {path}: {op}");
        assert!(op["responses"]["200"].is_object(), "{path}: no 200 answer");
        assert!(
            op["responses"]["404"].is_object(),
            "{path}: no error answers"
        );
        documented += 1;
    }
    assert!(documented >= 20, "only {documented} routes documented");

    // Operation ids are the MCP tools' names.
    assert_eq!(doc["paths"]["/volume"]["post"]["operationId"], "set_volume");
    assert_eq!(doc["paths"]["/undo"]["post"]["operationId"], "undo_last");
    assert_eq!(
        doc["paths"]["/zones/{room}/state"]["get"]["operationId"],
        "get_zone_state"
    );
    assert_native_playlist_openapi(&doc);
    assert_eq!(
        doc["paths"]["/line-in"]["get"]["operationId"],
        "list_line_in"
    );
    assert_eq!(
        doc["paths"]["/line-in/play"]["post"]["operationId"],
        "play_line_in"
    );
    let native = &doc["paths"]["/line-in/play"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let native = native["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(native, |name| &doc["components"]["schemas"][name]);
    assert_eq!(native["required"], json!(["zone", "source"]));
    assert!(native["properties"].get("source_uri").is_none());

    // Bodies have their schemas, with the required fields.
    let body = &doc["paths"]["/volume"]["post"]["requestBody"];
    assert_eq!(body["required"], true);
    let schema = &body["content"]["application/json"]["schema"];
    let volume = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    for field in ["zone", "volume", "delta", "group"] {
        assert!(volume["properties"][field].is_object(), "{field}: {volume}");
    }
    assert_eq!(volume["required"], json!(["zone"]), "{volume}");

    let schema =
        &doc["paths"]["/announce"]["post"]["requestBody"]["content"]["application/json"]["schema"];
    let announcement = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert!(announcement["properties"]["wav_base64"].is_object());
    assert!(announcement["properties"].get("file").is_none());

    let batch = &doc["paths"]["/queue/tracks"]["post"];
    assert_eq!(batch["operationId"], "add_tracks_to_queue");
    let schema = &batch["requestBody"]["content"]["application/json"]["schema"];
    let selection = schema["$ref"]
        .as_str()
        .and_then(|reference| reference.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    for field in ["zone", "tracks", "next", "expected_revision"] {
        assert!(
            selection["properties"][field].is_object(),
            "{field}: {selection}"
        );
    }
    let required = selection["required"].as_array().unwrap();
    assert_eq!(required.len(), 2);
    assert!(required.contains(&json!("zone")));
    assert!(required.contains(&json!("tracks")));

    let play = &doc["paths"]["/play/tracks"]["post"];
    assert_eq!(play["operationId"], "play_tracks");
    let schema = &play["requestBody"]["content"]["application/json"]["schema"];
    let selection = schema["$ref"]
        .as_str()
        .and_then(|reference| reference.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    for field in ["zone", "tracks", "expected_revision"] {
        assert!(
            selection["properties"][field].is_object(),
            "{field}: {selection}"
        );
    }
    assert!(selection["properties"].get("next").is_none());
    let required = selection["required"].as_array().unwrap();
    assert_eq!(required.len(), 2);
    assert!(required.contains(&json!("zone")));
    assert!(required.contains(&json!("tracks")));

    // Error answers carry the wire codes.
    let not_found = doc["paths"]["/zones/{room}"]["get"]["responses"]["404"]["description"]
        .as_str()
        .unwrap();
    assert!(not_found.contains("UNKNOWN_ROOM"), "{not_found}");
    assert!(
        doc["paths"]["/pause"]["post"]["responses"]["415"].is_object(),
        "writes document 415"
    );
    assert!(
        doc["paths"]["/zones"]["get"]["responses"]["415"].is_null(),
        "reads are never refused for their media type"
    );
    let text = doc.to_string();
    assert!(
        text.contains("\"INVALID_ARGUMENT\""),
        "error codes by wire name"
    );
    assert!(!text.contains("\"InvalidArgument\""), "not by variant name");

    // The document is served behind the same browser rules as the rest.
    let (status, _) = api.raw(
        "GET",
        "/openapi.json",
        &[("Host", &api.host()), ("Origin", "https://evil.example")],
        "",
    );
    assert_eq!(status, 403);
}

fn assert_native_playlist_openapi(doc: &Value) {
    assert_eq!(
        doc["paths"]["/sonos/playlists/tracks"]["post"]["operationId"],
        "sonos_playlist_tracks"
    );
    let schema = &doc["paths"]["/sonos/playlists/tracks"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let selection = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert_eq!(
        selection["required"],
        json!(["zone", "playlist", "positions", "expected_revision", "mode"])
    );
    assert_eq!(selection["properties"].as_object().unwrap().len(), 6);
    assert!(
        selection["properties"]
            .get("expected_queue_revision")
            .is_some()
    );
    assert_eq!(
        doc["paths"]["/sonos/playlists/track"]["post"]["operationId"],
        "sonos_playlist_track"
    );
    let schema = &doc["paths"]["/sonos/playlists/track"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let selected = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert_eq!(
        selected["required"],
        json!(["zone", "playlist", "position", "expected_revision", "mode"])
    );
    assert_eq!(selected["properties"].as_object().unwrap().len(), 5);
    assert_eq!(
        doc["paths"]["/sonos/playlists/contents"]["get"]["operationId"],
        "sonos_playlist_contents"
    );
    let contents = &doc["paths"]["/sonos/playlists/contents"]["get"];
    let names: Vec<_> = contents["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|parameter| parameter["name"].as_str())
        .collect();
    for parameter in ["zone", "playlist", "offset", "limit", "expected_revision"] {
        assert!(
            names.contains(&parameter),
            "missing {parameter}: {contents}"
        );
    }
    assert_eq!(
        doc["paths"]["/sonos/playlists"]["get"]["operationId"],
        "list_sonos_playlists"
    );
    assert_eq!(
        doc["paths"]["/sonos/playlists/play"]["post"]["operationId"],
        "play_sonos_playlist"
    );
    assert_eq!(
        doc["paths"]["/sonos/playlists/save"]["post"]["operationId"],
        "save_sonos_playlist"
    );
    let schema = &doc["paths"]["/sonos/playlists/play"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let playlist = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert_eq!(playlist["required"], json!(["zone", "playlist"]));
    assert!(playlist["properties"].get("metadata").is_none());
    let schema = &doc["paths"]["/sonos/playlists/save"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let save = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert_eq!(save["required"], json!(["zone", "title"]));
    assert_eq!(save["properties"].as_object().unwrap().len(), 2);
    let schema =
        &doc["paths"]["/queue"]["post"]["requestBody"]["content"]["application/json"]["schema"];
    let queue = schema["$ref"]
        .as_str()
        .and_then(|r| r.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    assert!(queue["properties"]["playlist"].is_object());
    assert_eq!(queue["required"], json!(["zone"]));
}

#[test]
fn saved_playlist_contents_rejects_invalid_or_ambiguous_queries_before_speaker_io() {
    let api = Api::start("", &Client::Cli);
    for query in [
        "zone=Den",
        "playlist=SQ%3A7",
        "zone=Den&playlist=SQ%3A7&limit=0",
        "zone=Den&playlist=SQ%3A7&limit=101",
        "zone=Den&playlist=SQ%3A7&offset=1",
        "zone=Den&playlist=Evening&expected_revision=old",
        "zone=Den&playlist=SQ%3A7&limit=-1",
        "zone=Den&playlist=SQ%3A7&offset=4294967296",
        "zone=Den&playlist=SQ%3A7&offset=4294967295",
        "zone=Den&playlist=SQ%3A7&zone=Other",
        "zone=Den&playlist=SQ%3A7&metadata=untrusted",
        "zone=Den&playlist=SQ%3A7&offset",
        "zone=Den&playlist=SQ%3A7&expected_revision=%20",
    ] {
        let (status, body) = api.get(&format!("/sonos/playlists/contents?{query}"));
        assert_eq!(status, 422, "{query}: {body}");
        assert_eq!(body["code"], "INVALID_ARGUMENT", "{query}: {body}");
    }
    assert!(
        api.actions().is_empty(),
        "invalid reads must not survey or browse speakers"
    );
}

#[test]
fn selected_saved_tracks_reject_missing_proofs_and_raw_metadata_before_speaker_io() {
    let api = Api::start("", &Client::Cli);
    let valid = json!({"zone":"Kitchen", "playlist":"SQ:7", "position":3, "expected_revision":"observed", "mode":"next"});
    for field in ["playlist", "position", "expected_revision", "mode"] {
        let mut body = valid.clone();
        body.as_object_mut().unwrap().remove(field);
        let (status, error) = api.post("/sonos/playlists/track", &body);
        assert_eq!(status, 422, "{field}: {error}");
        assert_eq!(error["code"], "INVALID_ARGUMENT");
    }
    for (field, value) in [
        ("playlist", json!("Evening")),
        ("position", json!(0)),
        ("position", json!(100001)),
        ("expected_revision", json!(" ")),
        ("mode", json!("replace")),
        ("uri", json!("http://untrusted.example/track")),
        ("metadata", json!("<untrusted/>")),
    ] {
        let mut body = valid.clone();
        body[field] = value;
        let (status, error) = api.post("/sonos/playlists/track", &body);
        assert_eq!(status, 422, "{body}: {error}");
        assert_eq!(error["code"], "INVALID_ARGUMENT");
    }
    assert!(api.actions().is_empty());
    let blocked = Api::start("", &Client::Unknown);
    let (status, error) = blocked.post("/sonos/playlists/track", &valid);
    assert_eq!(status, 403, "{error}");
    assert_eq!(error["code"], "POLICY_DENIED");
    assert!(blocked.actions().is_empty());
}

#[test]
fn native_batch_http_rejects_invalid_selections_and_checks_mode_permission_before_io() {
    let api = Api::start("", &Client::Cli);
    let valid = json!({"zone":"Kitchen", "playlist":"SQ:7", "positions":[3,1,3], "expected_revision":"observed", "mode":"next"});
    for (field, value) in [
        ("positions", json!([])),
        ("positions", json!([0])),
        ("positions", json!(vec![1; 11])),
        ("positions", json!([1, 100001])),
        ("playlist", json!("Evening")),
        ("expected_revision", json!(" ")),
        ("expected_queue_revision", json!("")),
        ("mode", json!("replace")),
        ("metadata", json!("<untrusted/>")),
        ("source_uri", json!("http://example.invalid/track")),
    ] {
        let mut body = valid.clone();
        body[field] = value;
        let (status, error) = api.post("/sonos/playlists/tracks", &body);
        assert_eq!(status, 422, "{body}: {error}");
        assert_eq!(error["code"], "INVALID_ARGUMENT");
    }
    assert!(api.actions().is_empty());
    let blocked = Api::start("", &Client::Unknown);
    for mode in ["play", "next", "append"] {
        let mut body = valid.clone();
        body["mode"] = json!(mode);
        let (status, error) = blocked.post("/sonos/playlists/tracks", &body);
        assert_eq!(status, 403, "{body}: {error}");
        assert_eq!(error["code"], "POLICY_DENIED");
    }
    assert!(blocked.actions().is_empty());
}

/// http.rs's route table names every route the app serves (8hhv.2): a
/// route added without its row fails here.
#[test]
fn the_route_table_names_every_route() {
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let served = app("", &Arc::default(), &Client::LoopbackHttp, &web);
    let table: Vec<&str> = include_str!("../src/http.rs")
        .lines()
        .take_while(|line| line.starts_with("//!"))
        .filter(|line| line.starts_with("//! | "))
        .collect();
    let documented: Vec<&str> = table
        .iter()
        .flat_map(|line| line.split('`'))
        .flat_map(str::split_whitespace)
        .filter(|word| word.starts_with('/'))
        .map(|word| word.split('?').next().unwrap_or(word).trim_end_matches(','))
        .collect();
    let missing: Vec<String> = served
        .routes()
        .filter(|(_, path)| !documented.contains(path))
        .map(|(method, path)| format!("{method:?} {path}"))
        .collect();
    assert!(
        missing.is_empty(),
        "rows to add to http.rs's table: {missing:#?}"
    );
}

/// A scene PUT with a body sends it as JSON (8hhv.2); one with none saves
/// the house as it is, and the OpenAPI document says so.
#[test]
fn a_scene_body_must_be_json() {
    let api = Api::start("", &Client::LoopbackHttp);
    let host = api.host();
    let (status, body) = api.raw(
        "PUT",
        "/scenes/Evening",
        &[("Host", &host), ("Content-Type", "text/plain")],
        "{\"groups\": []}",
    );
    assert_eq!(status, 415, "{body}");
    assert!(body.contains("UNSUPPORTED_MEDIA_TYPE"), "{body}");
    let (_, doc) = api.get("/openapi.json");
    assert!(
        doc["paths"]["/scenes/{name}"]["put"]["responses"]["415"].is_object(),
        "a PUT documents 415"
    );
}

#[test]
fn the_event_stream_needs_the_live_model() {
    // This surface surveys on demand; only `fsonos serve`'s has events.
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, err) = api.get("/events");
    assert_eq!(status, 501, "{err}");
    assert_eq!(err["code"], "NOT_IMPLEMENTED");
    assert!(err["hint"].as_str().unwrap().contains("fsonos serve"));
    let (status, err) = api.get("/events?since=soon");
    assert_eq!(
        (status, err["code"].as_str()),
        (501, Some("NOT_IMPLEMENTED"))
    );
}

#[test]
fn search_and_history_validate_and_answer_empty_without_a_store() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (status, err) = api.get("/library/search");
    assert_eq!(
        (status, err["code"].as_str()),
        (422, Some("INVALID_ARGUMENT"))
    );
    let (status, hits) = api.get("/library/search?q=goldberg+gould");
    assert_eq!((status, hits), (200, json!([])));
    let (status, err) = api.get("/library/search?q=x&limit=500");
    assert_eq!(
        (status, err["code"].as_str()),
        (422, Some("INVALID_ARGUMENT"))
    );
    let (status, plays) = api.get("/history");
    assert_eq!((status, plays), (200, json!([])));
    let (status, plays) = api.get("/history?limit=500");
    assert_eq!((status, plays), (200, json!([])));
    let (status, _) = api.get("/history?limit=501");
    assert_eq!(status, 422);
    let (status, page) = api.get("/history/page?limit=500");
    assert_eq!(
        (status, page),
        (200, json!({"items": [], "next_before": null}))
    );
    for query in ["before=0", "before=-1", "before=lost", "limit=501"] {
        assert_eq!(api.get(&format!("/history/page?{query}")).0, 422);
    }
    let (status, err) = api.get("/history?limit=0");
    assert_eq!(
        (status, err["code"].as_str()),
        (422, Some("INVALID_ARGUMENT"))
    );
}

#[test]
fn history_pages_keep_duplicates_and_apply_the_same_coordinator_filter() {
    use fsonos_core::store::{MemStore, Store};

    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut store = MemStore::default();
    for (zone, uri, at) in [
        ("RINCON_LIV", "same", 10),
        ("another-group", "other", 15),
        ("RINCON_LIV", "same", 10),
    ] {
        store.record_play(zone, uri, at).unwrap();
    }
    let surface = Surface::new(
        Box::new(Canned {
            out_args: "",
            sent: Arc::clone(&sent),
        }),
        Box::new(|_| Ok(house())),
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(store), "history-test");
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let app = fsonos_api::app(
        &Arc::new(surface),
        &fsonos_api::Identity::fixed(Client::LoopbackHttp),
        &web,
    );
    let api = Api::serve(app, sent, &web);
    let path = "/history/page?zone=Kitchen&limit=1";
    let (status, first) = api.get(path);
    assert_eq!(status, 200);
    assert_eq!(first["items"][0]["source_uri"], "same");
    assert_eq!(first["items"][0]["room"], "Living Room");
    let cursor = first["next_before"].as_str().unwrap();
    let (status, second) = api.get(&format!("{path}&before={cursor}"));
    assert_eq!(status, 200);
    assert_eq!(second["items"], first["items"]);
    assert!(second["next_before"].is_null());
    assert!(api.sent.lock().unwrap().is_empty());
}

#[test]
fn history_search_queries_validate_before_speaker_io() {
    let api = Api::start("", &Client::LoopbackHttp);
    for query in [
        format!("query={}", "x".repeat(201)),
        "query=first%0Asecond".into(),
        "query=first%09second".into(),
        "query=%00".into(),
        "query=%7F".into(),
        "query=first%C2%85second".into(),
    ] {
        let (status, error) = api.get(&format!("/history/page?zone=Kitchen&{query}"));
        assert_eq!(
            (status, error["code"].as_str()),
            (422, Some("INVALID_ARGUMENT")),
            "{query}: {error}"
        );
    }
    let path = format!("/history/page?query={}", "%F0%9F%8E%B5".repeat(200));
    let (status, page) = api.get(&path);
    assert_eq!(
        (status, page),
        (200, json!({"items": [], "next_before": null})),
        "the query limit counts Unicode characters"
    );
    assert!(
        api.actions().is_empty(),
        "history validation and empty reads do not contact speakers"
    );
}

fn history_search_api() -> Api {
    use fsonos_core::store::{MemStore, PlayName, Store};

    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut store = MemStore::default();
    let named_uri = "custom:old-catalog-item";
    for (zone, at) in [
        ("RINCON_LIV", 10),
        ("offline-group", 15),
        ("RINCON_LIV", 10),
    ] {
        store.record_play(zone, named_uri, at).unwrap();
    }
    store
        .name_play(
            &PlayName {
                source_uri: named_uri.into(),
                title: "100% Étude _ Night".into(),
                artist: Some("Ångström Quartet".into()),
            },
            20,
        )
        .unwrap();
    let unnamed_uri = "custom:only-known-by-uri%literal";
    store.record_play("RINCON_LIV", unnamed_uri, 5).unwrap();
    for index in 0..600 {
        store
            .record_play(
                "RINCON_LIV",
                &format!("custom:recent-{index}"),
                1_000 + index,
            )
            .unwrap();
    }
    let surface = Surface::new(
        Box::new(Canned {
            out_args: "",
            sent: Arc::clone(&sent),
        }),
        Box::new(|_| Ok(house())),
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(store), "history-search-test");
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let app = fsonos_api::app(
        &Arc::new(surface),
        &fsonos_api::Identity::fixed(Client::LoopbackHttp),
        &web,
    );
    Api::serve(app, sent, &web)
}

#[test]
fn history_search_pages_find_deep_matches_without_changing_recent_history() {
    let api = history_search_api();
    let named_uri = "custom:old-catalog-item";
    let unnamed_uri = "custom:only-known-by-uri%literal";
    let (status, recent) = api.get("/history?limit=500");
    assert_eq!(status, 200);
    assert_eq!(recent.as_array().unwrap().len(), 500);
    assert!(
        recent
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["source_uri"] != named_uri)
    );
    let (status, unfiltered) = api.get("/history/page?limit=500");
    assert_eq!(status, 200);
    assert_eq!(unfiltered["items"], recent);
    assert!(unfiltered["next_before"].is_string());

    let path = "/history/page?zone=Kitchen&query=quArTeT&limit=1";
    let (status, first) = api.get(path);
    assert_eq!(status, 200, "{first}");
    assert_eq!(
        first["items"],
        json!([{
            "source_uri": named_uri, "played_at": 10, "title": "100% Étude _ Night",
            "artist": "Ångström Quartet", "room": "Living Room"
        }])
    );
    let cursor = first["next_before"].as_str().unwrap();
    let (status, second) = api.get(&format!("{path}&before={cursor}"));
    assert_eq!(status, 200, "{second}");
    assert_eq!(
        second["items"], first["items"],
        "repeated listens and equal timestamps stay separate"
    );
    assert!(second["next_before"].is_null());

    for query in ["quArTeT", "%C3%89TUDE", "%C3%A5NGSTR%C3%96M", "%5F"] {
        let (status, page) = api.get(&format!("/history/page?query={query}&limit=20"));
        assert_eq!(status, 200, "{query}: {page}");
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "{query}: {page}");
        assert!(rows.iter().all(|row| row["source_uri"] == named_uri));
        assert!(
            rows[1]["room"].is_null(),
            "all groups includes the offline coordinator"
        );
        assert!(page["next_before"].is_null());
    }
    let (status, literal) = api.get("/history/page?query=%25&limit=20");
    assert_eq!(status, 200);
    assert_eq!(
        literal["items"].as_array().unwrap().len(),
        4,
        "percent is literal, not a wildcard"
    );
    let (status, unknown) = api.get("/history/page?query=only-known-by-uri&limit=20");
    assert_eq!(status, 200);
    let rows = unknown["items"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["source_uri"], unnamed_uri);
    assert_eq!(rows[0]["played_at"], 5);
    assert_eq!(rows[0]["room"], "Living Room");
    assert!(rows[0]["title"].is_null());
    assert!(rows[0]["artist"].is_null());
    assert!(unknown["next_before"].is_null());

    assert_eq!(
        api.get("/history/page?query=%20%20&limit=500"),
        (200, unfiltered),
        "blank text is an unfiltered page"
    );
    assert_eq!(
        api.get("/history?limit=500"),
        (200, recent),
        "legacy recent history remains an array with its original contents"
    );
    assert!(
        api.actions().is_empty(),
        "searching and paging never contact speakers"
    );
}

#[test]
fn behind_serve_the_login_header_is_the_caller() {
    // Loopback callers may not pause; the tailnet user Ada may.
    let policy = Policy::from_toml(
        "[clients.\"loopback-http\"]\ndeny = [\"pause\"]\n\n[clients.\"ada@example.com\"]\nallow = [\"pause\"]\n",
    )
    .unwrap();
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let identity = fsonos_api::Identity::behind_serve(Client::LoopbackHttp);
    let api = Api::serve(
        app_with("", &sent, policy, &identity, &web),
        Arc::clone(&sent),
        &web,
    );
    let host = api.host();
    let pause = |login: Option<&str>| {
        let mut headers = vec![
            ("Host", host.as_str()),
            ("Content-Type", "application/json"),
        ];
        if let Some(login) = login {
            headers.push(("Tailscale-User-Login", login));
        }
        api.raw("POST", "/pause", &headers, r#"{"zone":"Kitchen"}"#)
            .0
    };
    assert_eq!(pause(None), 403, "loopback-http is denied pause");
    assert_eq!(
        pause(Some("ada@example.com")),
        200,
        "Ada, via Serve, may pause"
    );
    assert_eq!(
        pause(Some("eve@example.com")),
        200,
        "an unlisted login gets the defaults"
    );
    assert_eq!(
        api.actions(),
        ["GetZoneGroupState", "Pause", "GetZoneGroupState", "Pause"]
    );
}
