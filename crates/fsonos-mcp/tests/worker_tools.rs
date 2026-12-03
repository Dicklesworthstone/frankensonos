//! Common queue, DJ and announcement handlers yield while their daemon call is held.
//! Exercise the generated handlers in both protocol eras, not just Backend.

use fastmcp::{McpContext, McpError, Outcome};
use fastmcp_server::ToolHandler;
use fsonos_api::{ErrorCode, Failure};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_mcp::tools::dj_feedback::DjFeedback;
use fsonos_mcp::tools::dj_prefs::{DjPrefer, DjPreferences};
use fsonos_mcp::tools::dj_rehearse::DjRehearse;
use fsonos_mcp::tools::dj_sync::DjSyncStatus;
use fsonos_mcp::tools::{
    AddToQueue, AddTracksToQueue, AddTracksToSonosPlaylist, Announce, AnnounceStart, Backend,
    Daemon, DjStart, DjSteer, Next, Pause, Previous, Resume, SearchQueue, SearchSonosPlaylist,
    install,
};
use fsonos_proto::{ProtoError, Transport};
use serde_json::{Value, json};
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(5);

struct NoIo;

impl Transport for NoIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("a daemon failure must not replay a queue or DJ operation locally")
    }
}

struct Request {
    method: String,
    path: String,
    body: Option<Value>,
    thread: ThreadId,
    reply: mpsc::Sender<Result<Value, Failure>>,
}

struct HeldDaemon(mpsc::Sender<Request>);

impl Daemon for HeldDaemon {
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Option<Result<Value, Failure>> {
        let (reply, answer) = mpsc::channel();
        self.0
            .send(Request {
                method: method.into(),
                path: path.into(),
                body: body.cloned(),
                thread: std::thread::current().id(),
                reply,
            })
            .unwrap();
        Some(
            answer
                .recv_timeout(WAIT)
                .expect("the request thread must remain free to release the daemon reply"),
        )
    }
}

struct Wake(std::thread::Thread);

impl std::task::Wake for Wake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn waker() -> Waker {
    Waker::from(Arc::new(Wake(std::thread::current())))
}

fn finish<F: Future>(future: F) -> F::Output {
    let wake = waker();
    let mut context = Context::from_waker(&wake);
    let mut future = std::pin::pin!(future);
    let deadline = Instant::now() + WAIT;
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "tool did not finish after its daemon replied"
        );
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

async fn call(tool: &dyn ToolHandler, arguments: Value, modern: bool) -> McpError {
    let runtime = asupersync::runtime::RuntimeBuilder::new()
        .worker_threads(1)
        .build()
        .unwrap();
    let request_cx = runtime.request_cx_with_budget(asupersync::Budget::INFINITE);
    let context = McpContext::new(request_cx.clone(), 1);
    if modern {
        match tool
            .call_final_outcome_async_in_request(&context, &request_cx, arguments)
            .await
        {
            Outcome::Err(error) => error,
            _ => panic!("expected a terminal daemon failure in the final tool outcome"),
        }
    } else {
        match tool.call_async(&context, arguments).await {
            Outcome::Err(error) => error,
            other => panic!("unexpected legacy tool outcome: {other:?}"),
        }
    }
}

struct Case {
    handler: Box<dyn ToolHandler>,
    arguments: Value,
    method: &'static str,
    path: &'static str,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            handler: Box::new(DjStart),
            arguments: json!({
                "zone": "Kitchen@S2", "for_minutes": 120,
                "include_composers": ["Bach"], "exclude_composers": ["Wagner"],
                "include_artists": ["Ensemble A"], "exclude_artists": ["Ensemble B"],
                "include_genres": ["jazz", "classical"], "exclude_genres": ["pop"],
                "periods": ["baroque"], "exclude_periods": ["romantic"],
                "decades": [1960], "exclude_decades": [1980],
                "include_keywords": ["piano"], "exclude_keywords": ["vocal"],
                "min_minutes": 3, "max_minutes": 30, "energy_bias": -1, "allow_long": true, "strict": true
            }),
            method: "POST",
            path: "/dj/start",
        },
        Case {
            handler: Box::new(DjSteer),
            arguments: json!({"zone": "Kitchen@S2", "include_genres": ["jazz"], "strict": true}),
            method: "POST",
            path: "/dj/steer",
        },
        Case {
            handler: Box::new(DjRehearse),
            arguments: json!({"zone": "Kitchen@S2", "include_genres": ["jazz"], "strict": true}),
            method: "POST",
            path: "/dj/rehearse",
        },
        Case {
            handler: Box::new(SearchQueue),
            arguments: json!({"zone": "Kitchen@S2", "query": "Bach strings"}),
            method: "GET",
            path: "/zones/Kitchen%40S2/queue/search?q=Bach%20strings&offset=0&limit=50",
        },
        Case {
            handler: Box::new(SearchSonosPlaylist),
            arguments: json!({"zone":"Kitchen@S2","playlist":"SQ:7","query":"Bach strings"}),
            method: "GET",
            path: "/sonos/playlists/search?zone=Kitchen%40S2&playlist=SQ%3A7&query=Bach%20strings&offset=0&limit=50",
        },
        Case {
            handler: Box::new(AddToQueue),
            arguments: json!({"zone": "Kitchen@S2", "favorite": "17"}),
            method: "POST",
            path: "/queue",
        },
        Case {
            handler: Box::new(AddTracksToQueue),
            arguments: json!({
                "zone": "Kitchen@S2", "next": true,
                "tracks": [
                    {"source_uri": "spotify:track:4uLU6hMCjMI75M1A2tKUQC"},
                    {"source_uri": "spotify:episode:512ojhOuo1ktJprKbVcKyQ", "title": "Episode"},
                    {"source_uri": "spotify:track:4uLU6hMCjMI75M1A2tKUQC"}
                ],
                "expected_revision": "queue-revision"
            }),
            method: "POST",
            path: "/queue/tracks",
        },
        Case {
            handler: Box::new(AddTracksToSonosPlaylist),
            arguments: json!({
                "zone": "Kitchen@S2", "playlist": "SQ:7",
                "expected_revision": "saved-revision",
                "tracks": [
                    {"source_uri": "spotify:track:0000000000000000000001"},
                    {"source_uri": "spotify:episode:0000000000000000000002"},
                    {"source_uri": "spotify:track:0000000000000000000001"}
                ]
            }),
            method: "POST",
            path: "/sonos/playlists/add-tracks",
        },
        Case {
            handler: Box::new(DjFeedback),
            arguments: json!({"signal": "like", "zone": "Kitchen@S2"}),
            method: "POST",
            path: "/dj/feedback",
        },
        Case {
            handler: Box::new(DjPreferences),
            arguments: json!({}),
            method: "GET",
            path: "/dj/preferences",
        },
        Case {
            handler: Box::new(DjPrefer),
            arguments: json!({"key": "energy", "value": "30"}),
            method: "POST",
            path: "/dj/preferences",
        },
        Case {
            handler: Box::new(DjSyncStatus),
            arguments: json!({}),
            method: "GET",
            path: "/dj/sync",
        },
    ]
}

fn transport_cases() -> impl Iterator<Item = Case> {
    let routes: [(Box<dyn ToolHandler>, &str); 4] = [
        (Box::new(Pause), "/pause"),
        (Box::new(Resume), "/resume"),
        (Box::new(Next), "/next"),
        (Box::new(Previous), "/previous"),
    ];
    routes.into_iter().map(|(handler, path)| Case {
        handler,
        arguments: json!({"zone": "Kitchen@S2", "expected_revision": "a".repeat(64)}),
        method: "POST",
        path,
    })
}

fn announcement_cases() -> impl Iterator<Item = Case> {
    let routes: [(Box<dyn ToolHandler>, &str); 4] = [
        (Box::new(Announce), "/announce"),
        (Box::new(AnnounceStart), "/announcements"),
        (Box::new(Announce), "/announce"),
        (Box::new(AnnounceStart), "/announcements"),
    ];
    routes
        .into_iter()
        .enumerate()
        .map(|(index, (handler, path))| {
            let mut arguments = json!({"chime": "bell", "rooms": ["Kitchen@S2"]});
            if index < 2 {
                arguments["expected_revisions"] = json!({"Kitchen@S2": "a".repeat(64)});
            }
            Case {
                handler,
                arguments,
                method: "POST",
                path,
            }
        })
}

#[test]
fn handlers_yield_and_preserve_terminal_daemon_failures_in_both_eras() {
    let (send, requests) = mpsc::channel();
    let backend = Backend::new(
        Box::new(NoIo),
        Box::new(|_| panic!("a selected daemon must not trigger a local survey")),
        Policy::default(),
        Client::McpStdio,
        Box::new(SystemClock),
    )
    .with_daemon(Arc::new(HeldDaemon(send)));
    assert!(install(backend));
    for modern in [false, true] {
        for case in cases()
            .into_iter()
            .chain(transport_cases())
            .chain(announcement_cases())
        {
            drop(call(&*case.handler, case.arguments.clone(), modern));
            assert!(matches!(
                requests.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            let mut waiting = Box::pin(call(&*case.handler, case.arguments.clone(), modern));
            let wake = waker();
            assert!(
                waiting
                    .as_mut()
                    .poll(&mut Context::from_waker(&wake))
                    .is_pending(),
                "{} must yield while the daemon is blocked",
                case.path,
            );
            let request = requests.recv_timeout(WAIT).unwrap();
            assert_eq!(
                (request.method.as_str(), request.path.as_str()),
                (case.method, case.path)
            );
            assert_ne!(request.thread, std::thread::current().id());
            if matches!(case.path, "/pause" | "/resume" | "/next" | "/previous") {
                assert_eq!(request.body.as_ref(), Some(&case.arguments));
            }
            if matches!(case.path, "/announce" | "/announcements") {
                let body = request.body.as_ref().unwrap();
                assert_eq!(body["rooms"], case.arguments["rooms"]);
                assert_eq!(body["chime"], case.arguments["chime"]);
                assert_eq!(
                    body.get("expected_revisions"),
                    case.arguments.get("expected_revisions")
                );
            }
            if case.path == "/dj/start" {
                assert_eq!(
                    request.body,
                    Some(json!({
                        "zone": "Kitchen@S2", "mood": null, "for_secs": 7200,
                        "constraints": {
                            "include_composers": ["Bach"], "exclude_composers": ["Wagner"],
                            "include_artists": ["Ensemble A"], "exclude_artists": ["Ensemble B"],
                            "include_genres": ["jazz", "classical"], "exclude_genres": ["pop"],
                            "periods": ["baroque"], "exclude_periods": ["romantic"],
                            "decades": [1960], "exclude_decades": [1980],
                            "include_keywords": ["piano"], "exclude_keywords": ["vocal"],
                            "min_work_minutes": 3, "max_work_minutes": 30,
                            "energy_bias": -1, "allow_long_works": true, "strict": true
                        }
                    }))
                );
            }
            if matches!(case.path, "/dj/start" | "/dj/steer" | "/dj/rehearse") {
                assert_eq!(
                    request.body.as_ref().unwrap()["constraints"]["strict"],
                    true
                );
            }
            if case.path == "/queue/tracks" {
                assert_eq!(
                    request.body,
                    Some(json!({
                        "zone": "Kitchen@S2", "next": true,
                        "tracks": [
                            {"source_uri": "spotify:track:4uLU6hMCjMI75M1A2tKUQC"},
                            {"source_uri": "spotify:episode:512ojhOuo1ktJprKbVcKyQ", "title": "Episode"},
                            {"source_uri": "spotify:track:4uLU6hMCjMI75M1A2tKUQC"}
                        ],
                        "expected_revision": "queue-revision"
                    }))
                );
            }
            let failure = Failure::new(ErrorCode::PlayerUnreachable, "reply lost after dispatch");
            let expected = McpError::tool_error(failure.tool_text());
            request.reply.send(Err(failure)).unwrap();
            let error = finish(waiting);
            assert_eq!(error.code, expected.code);
            assert_eq!(error.message, expected.message);
            assert!(matches!(
                requests.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
        }
    }
}

#[test]
fn all_selection_tools_expose_optional_boolean_strict_constraints() {
    for handler in [&DjStart as &dyn ToolHandler, &DjSteer, &DjRehearse] {
        let definition = serde_json::to_value(handler.definition()).unwrap();
        let schema = &definition["inputSchema"];
        let strict = &schema["properties"]["strict"];
        assert!(
            !strict.is_null(),
            "strict must appear in the generated tool schema"
        );
        assert!(strict.to_string().contains("boolean"));
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|fields| fields.iter().any(|field| field == "strict"))
        );
    }
}

#[test]
fn transport_tools_accept_optional_audience_revisions() {
    for case in transport_cases() {
        let definition = serde_json::to_value(case.handler.definition()).unwrap();
        let schema = &definition["inputSchema"];
        assert_eq!(schema["required"], json!(["zone"]));
        let revision = &schema["properties"]["expected_revision"];
        assert!(revision.to_string().contains("string"));
    }
}

#[test]
fn announcement_tools_expose_optional_exact_audience_maps() {
    for handler in [&Announce as &dyn ToolHandler, &AnnounceStart] {
        let definition = serde_json::to_value(handler.definition()).unwrap();
        let schema = &definition["inputSchema"];
        let revisions = &schema["properties"]["expected_revisions"];
        assert!(revisions.to_string().contains("object"));
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|fields| { fields.iter().any(|field| field == "expected_revisions") })
        );
    }
}
