//! Daemon selection is authoritative: no alternate reads or second writes.

use super::*;
use fsonos_core::clock::SystemClock;
use fsonos_proto::ProtoError;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct NoIo;

impl Transport for NoIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("a daemon reply must not reach standalone speaker I/O")
    }
}

struct Reply {
    answer: Option<Result<Value, Failure>>,
    calls: Mutex<Vec<Value>>,
}

impl Daemon for Reply {
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Option<Result<Value, Failure>> {
        self.calls.lock().unwrap().push(json!([method, path, body]));
        self.answer.clone()
    }
}

fn fixture(answer: Option<Result<Value, Failure>>) -> (Backend, Arc<Reply>) {
    let reply = Arc::new(Reply {
        answer,
        calls: Mutex::default(),
    });
    let backend = Backend::new(
        Box::new(NoIo),
        Box::new(|_| panic!("a daemon reply must not trigger a standalone survey")),
        Policy::default(),
        Client::Unknown,
        Box::new(SystemClock),
    )
    .with_daemon(reply.clone());
    (backend, reply)
}

fn text(result: &FinalCallToolResult) -> String {
    serde_json::to_value(result).unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn control(backend: &Backend, path: &str, body: Value) -> McpResult<FinalCallToolResult> {
    match path {
        "/play" => backend.play(&serde_json::from_value(body).unwrap()),
        "/play/favorite" => backend.play_favorite(
            body["zone"].as_str().unwrap().into(),
            body["favorite"].as_str().unwrap().into(),
        ),
        "/pause" | "/resume" | "/next" | "/previous" => {
            let action = match path {
                "/pause" => TransportAction::Pause,
                "/resume" => TransportAction::Resume,
                "/next" => TransportAction::Next,
                _ => TransportAction::Previous,
            };
            backend.transport(&serde_json::from_value(body).unwrap(), action)
        }
        "/seek" => backend.seek(&serde_json::from_value(body).unwrap()),
        "/volume" => backend.set_volume(&serde_json::from_value(body).unwrap()),
        "/mute" => backend.mute(&serde_json::from_value(body).unwrap()),
        "/group" => backend.group(&serde_json::from_value(body).unwrap()),
        "/ungroup" => backend.ungroup(&serde_json::from_value(body).unwrap()),
        "/party" => backend.group_all(&serde_json::from_value(body).unwrap()),
        _ => panic!("unexpected test route"),
    }
}

fn writes() -> Vec<(&'static str, Value)> {
    vec![
        (
            "/play",
            json!({"zone":"Room@S2", "source_uri":"spotify:track:Exact", "title":"Title"}),
        ),
        (
            "/play/favorite",
            json!({"zone":"Room@S1", "favorite":"FV:2/7"}),
        ),
        ("/pause", json!({"zone":"everywhere"})),
        ("/resume", json!({"zone":"Room@S1"})),
        ("/next", json!({"zone":"downstairs"})),
        ("/previous", json!({"zone":"Room@S2"})),
        ("/seek", json!({"zone":"Room@S1", "by_secs":-15})),
        (
            "/volume",
            json!({"zone":"everywhere", "volume":null, "delta":5, "group":true}),
        ),
        ("/mute", json!({"zone":"Room@S2", "mute":false})),
        ("/group", json!({"zone":"Office@S1", "to":"Room@S1"})),
        ("/ungroup", json!({"zone":"all@S2"})),
        ("/party", json!({"zone":null, "household":"S1"})),
    ]
}

#[test]
fn archive_pages_keep_64_bit_cursors_and_read_only_the_selected_daemon() {
    let page = json!({"items": [{"source_uri": "fixture:late", "played_at": 20}], "next_before": "9007199254740993"});
    let (backend, reply) = fixture(Some(Ok(page.clone())));
    let result = backend
        .listening_history_page(Some("Room / &@S2"), Some("9007199254740995"), 1)
        .unwrap();
    assert_eq!(result.structured_content, Some(page.clone()));
    assert_eq!(serde_json::from_str::<Value>(&text(&result)).unwrap(), page);
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!([
            "GET",
            "/history/page?limit=1&zone=Room%20%2F%20%26%40S2&before=9007199254740995",
            null
        ])]
    );
    for invalid in ["0", "-1", "not-a-cursor", "9223372036854775808"] {
        assert!(
            backend
                .listening_history_page(None, Some(invalid), 1)
                .is_err()
        );
    }
    assert!(backend.listening_history_page(None, None, 501).is_err());
    assert_eq!(reply.calls.lock().unwrap().len(), 1);
}

#[test]
fn archive_search_forwards_literal_text_and_keeps_the_full_cursor() {
    let page = json!({"items": [{"source_uri": "fixture:matching", "played_at": 20}], "next_before": "9007199254740993"});
    let (backend, reply) = fixture(Some(Ok(page.clone())));
    let result = backend
        .search_listening_history_page(
            Some("Room / &@S2"),
            Some("  Björk & 100%_ /+  "),
            Some("9007199254740995"),
            1,
        )
        .unwrap();
    assert_eq!(result.structured_content, Some(page.clone()));
    assert_eq!(serde_json::from_str::<Value>(&text(&result)).unwrap(), page);
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!([
            "GET",
            "/history/page?limit=1&zone=Room%20%2F%20%26%40S2&before=9007199254740995&query=Bj%C3%B6rk%20%26%20100%25_%20%2F%2B",
            null
        ])]
    );
}

#[test]
fn archive_search_validates_before_forwarding_and_does_not_hide_daemon_failures() {
    let empty = json!({"items": [], "next_before": null});
    let (backend, reply) = fixture(Some(Ok(empty.clone())));
    for query in [
        "x".repeat(201),
        "é".repeat(201),
        "two\nlines".into(),
        "with\ttab".into(),
    ] {
        assert!(
            backend
                .search_listening_history_page(None, Some(&query), None, 20)
                .is_err()
        );
    }
    assert!(reply.calls.lock().unwrap().is_empty());
    let query = "é".repeat(200);
    assert!(
        backend
            .search_listening_history_page(None, Some(&query), None, 20)
            .is_ok()
    );
    let cleared = backend
        .search_listening_history_page(None, Some(" \n\t "), None, 20)
        .unwrap();
    assert_eq!(cleared.structured_content, Some(empty));
    assert_eq!(
        reply.calls.lock().unwrap()[1],
        json!(["GET", "/history/page?limit=20", null])
    );

    let (backend, reply) = fixture(Some(Err(Failure::new(
        ErrorCode::NotReady,
        "selected daemon unavailable",
    ))));
    assert!(
        backend
            .search_listening_history_page(Some("Room@S2"), Some("artist"), None, 20)
            .is_err()
    );
    assert_eq!(reply.calls.lock().unwrap().len(), 1);
}

#[test]
fn ordinary_controls_forward_exact_requests_and_preserve_cap_notes() {
    let answer = json!({"done":"daemon acted", "changed":true,
        "notes":[{"code":"VOLUME_CLAMPED", "detail":"Room lowered first"}]});
    for (path, body) in writes() {
        let (backend, reply) = fixture(Some(Ok(answer.clone())));
        let result = control(&backend, path, body.clone()).unwrap();
        assert_eq!(result.structured_content, Some(answer.clone()), "{path}");
        assert!(text(&result).contains("Room lowered first"), "{path}");
        assert_eq!(*reply.calls.lock().unwrap(), [json!(["POST", path, body])]);
    }
}

#[test]
fn ordinary_partial_controls_preserve_the_complete_receipt_and_signal_a_tool_error() {
    let answer = json!({
        "done": "one target completed", "changed": true,
        "batch": {"complete": false, "results": [
            {"household": "S1", "target": "RINCON_TEST_A", "zone": "Study",
             "result": {"status": "succeeded", "done": "command accepted", "changed": true}},
            {"household": "S2", "target": "RINCON_TEST_B", "zone": "Den",
             "result": {"status": "failed", "error": Failure::new(ErrorCode::OutcomeUncertain, "reply lost").body()}}
        ]}
    });
    for (path, body) in writes() {
        let (backend, reply) = fixture(Some(Ok(answer.clone())));
        let result = control(&backend, path, body.clone()).unwrap();
        assert!(
            result.is_error,
            "{path}: partial completion must reach tool consumers"
        );
        assert_eq!(result.structured_content, Some(answer.clone()));
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["POST", path, body])],
            "never replay a partially completed request"
        );
    }
}

#[test]
fn older_daemon_partial_controls_keep_their_typed_failure_signal() {
    let answer = json!({
        "done": "one group paused", "changed": true,
        "notes": [{"code": "SKIPPED", "detail": "another room could not finish"}]
    });
    let (backend, reply) = fixture(Some(Ok(answer.clone())));
    let request = json!({"zone":"everywhere"});
    let result = control(&backend, "/pause", request.clone()).unwrap();
    assert!(result.is_error);
    assert_eq!(result.structured_content, Some(answer));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["POST", "/pause", request])]
    );
}

#[test]
fn sync_tools_preserve_genre_progress_cooldowns_and_completion_from_the_daemon() {
    use fsonos_api::surface::dj_sync::{GenreEnrichmentDto, LibrarySyncDto, SyncedDto};

    let last = SyncedDto {
        at: 1_790_000_000,
        tracks: 100,
        candidates: 80,
        classical: 12,
        retired: 0,
        genre_artists_pending: 99,
        genre_stalled: 0,
        notes: Vec::new(),
    };
    for genres in [
        GenreEnrichmentDto {
            pending: 12,
            completed: 7,
            retry_at: Some(last.at + 900),
            not_before: Some(last.at + 3600),
            ..Default::default()
        },
        GenreEnrichmentDto {
            pending: 8,
            completed: 4,
            running: true,
            ..Default::default()
        },
        GenreEnrichmentDto {
            completed: 8,
            ..Default::default()
        },
        GenreEnrichmentDto {
            requires_refresh: true,
            ..Default::default()
        },
    ] {
        let state = LibrarySyncDto::new(genres.running, Some(last.clone()), None)
            .with_genre_enrichment(Some(genres));
        let answer = serde_json::to_value(&state).unwrap();
        let (backend, reply) = fixture(Some(Ok(answer.clone())));
        for result in [
            backend.dj_sync_status().unwrap(),
            backend.dj_sync().unwrap(),
        ] {
            assert!(!result.is_error);
            assert_eq!(text(&result), state.done);
            assert_eq!(result.structured_content, Some(answer.clone()));
        }
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [
                json!(["GET", "/dj/sync", null]),
                json!(["POST", "/dj/sync", {}])
            ]
        );
    }
}

#[test]
fn sync_tools_preserve_saved_intake_without_turning_a_pause_into_a_failed_result() {
    use fsonos_api::surface::dj_sync::{
        LibrarySyncDto, SavedLibraryIntakeDto, SavedLibraryIntakePhase,
    };

    for phase in [
        SavedLibraryIntakePhase::Reading,
        SavedLibraryIntakePhase::Verifying,
        SavedLibraryIntakePhase::Ready,
    ] {
        let state = LibrarySyncDto::new(false, None, None).with_library_intake(Some(
            SavedLibraryIntakeDto {
                pending: true,
                phase,
                pages: 512,
                tracks: 24_500,
                verified_pages: 96,
                retry_at: Some(1_790_000_900),
                not_before: Some(1_790_003_600),
                ..Default::default()
            },
        ));
        let answer = serde_json::to_value(&state).unwrap();
        let (backend, reply) = fixture(Some(Ok(answer.clone())));
        let result = backend.dj_sync_status().unwrap();
        assert!(!result.is_error);
        assert_eq!(text(&result), state.done);
        assert_eq!(result.structured_content, Some(answer.clone()));
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["GET", "/dj/sync", null])]
        );
        let result = backend.dj_sync().unwrap();
        assert!(!result.is_error);
        assert_eq!(result.structured_content, Some(answer));
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [
                json!(["GET", "/dj/sync", null]),
                json!(["POST", "/dj/sync", {}])
            ]
        );
    }
}

#[test]
fn sync_tools_preserve_followed_artist_verification_and_reconciliation_progress() {
    use fsonos_api::surface::dj_sync::{FollowedArtistsDto, FollowedArtistsPhase, LibrarySyncDto};

    for (phase, verified_pages) in [
        (FollowedArtistsPhase::Reading, 0),
        (FollowedArtistsPhase::Verifying, 8),
        (FollowedArtistsPhase::Ready, 20),
    ] {
        let state = LibrarySyncDto::new(false, None, None).with_followed_artists(Some(
            FollowedArtistsDto {
                pending: true,
                phase,
                pages: 20,
                artists: 1_000,
                verified_pages,
                retry_at: Some(1_790_000_900),
                not_before: Some(1_790_003_600),
                ..Default::default()
            },
        ));
        let answer = serde_json::to_value(&state).unwrap();
        let (backend, reply) = fixture(Some(Ok(answer.clone())));
        for result in [
            backend.dj_sync_status().unwrap(),
            backend.dj_sync().unwrap(),
        ] {
            assert!(!result.is_error);
            assert_eq!(text(&result), state.done);
            assert_eq!(result.structured_content, Some(answer.clone()));
        }
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [
                json!(["GET", "/dj/sync", null]),
                json!(["POST", "/dj/sync", {}])
            ]
        );
    }
}

#[test]
fn every_control_error_and_malformed_success_is_terminal() {
    for answer in [
        Err(Failure::new(ErrorCode::PlayerUnreachable, "reply lost")),
        Err(Failure::new(ErrorCode::NotReady, "DJ owns this queue")),
        Err(Failure::new(ErrorCode::PolicyDenied, "daemon denied")),
        Ok(json!({"not_an_outcome":true})),
    ] {
        for (path, body) in writes() {
            let (backend, reply) = fixture(Some(answer.clone()));
            let error = control(&backend, path, body).unwrap_err();
            let data = error.data.as_ref().unwrap();
            let code = answer
                .as_ref()
                .err()
                .map_or(ErrorCode::OutcomeUncertain, |failure| failure.code);
            assert_eq!(data["code"], code.as_str(), "{path}");
            assert_eq!(data["retryable"], code.retryable(), "{path}");
            if let Err(failure) = &answer {
                assert_eq!(data["hint"], failure.hint, "{path}");
            } else {
                assert_eq!(data["hint"], code.default_hint(), "{path}");
                assert!(!error.message.contains("Retry once"), "{path}");
            }
            assert_eq!(reply.calls.lock().unwrap().len(), 1, "{path}");
        }
    }
}

#[test]
fn malformed_daemon_receipts_distinguish_mutations_from_reads() {
    for (method, code) in [
        ("POST", ErrorCode::OutcomeUncertain),
        ("PUT", ErrorCode::OutcomeUncertain),
        ("DELETE", ErrorCode::OutcomeUncertain),
        ("GET", ErrorCode::Internal),
    ] {
        let failure =
            from_daemon::<OutcomeDto>(Ok(json!({"not_an_outcome":true})), method, "/test")
                .unwrap_err();
        assert_eq!(failure.code, code, "{method}");
        assert_eq!(failure.hint, code.default_hint(), "{method}");
        assert!(!failure.retryable(), "{method}");
    }
}

#[test]
fn typed_daemon_refusals_preserve_their_retry_contract() {
    let refusal = Failure::new(ErrorCode::NotReady, "the daemon is discovering")
        .with_hint("Wait for discovery to finish, then retry.");
    for method in ["POST", "PUT", "DELETE", "GET"] {
        let failure = from_daemon::<OutcomeDto>(Err(refusal.clone()), method, "/test").unwrap_err();
        assert_eq!(failure, refusal, "{method}");
        assert!(failure.retryable(), "{method}");
    }
}

#[test]
fn standalone_controls_still_enforce_local_policy() {
    for (path, body) in writes() {
        let (backend, reply) = fixture(None);
        let error = control(&backend, path, body).unwrap_err();
        assert!(error.message.contains("POLICY_DENIED"), "{path}: {error:?}");
        assert_eq!(reply.calls.lock().unwrap().len(), 1);
    }
}

fn read(backend: &Backend, route: usize) -> McpResult<FinalCallToolResult> {
    match route {
        0 => backend.list_zones(),
        1 => backend.list_rooms(),
        2 => backend.zone("Room / &@S2"),
        3 => backend.zone_state("Room / &@S2"),
        4 => backend.queue("Room / &@S2", 7, 25),
        5 => backend.list_favorites("Room / &@S2"),
        6 => backend.search_library(&SearchRequest {
            query: "Björk & strings?".into(),
            zone: Some("Room / &@S2".into()),
            limit: Some(7),
        }),
        7 => backend.recent_plays(Some("Room / &@S2"), 15),
        8 => backend.recent_actions(&ActionsQuery {
            client: Some("person+tag@example.invalid".into()),
            since: Some(-3),
            limit: Some(5),
        }),
        9 => backend.dj_moods(Some("Room / &@S2")),
        _ => panic!("unexpected read"),
    }
}

#[test]
fn all_house_reads_use_the_daemon_and_never_mask_its_failures() {
    for route in 0..10 {
        for answer in [
            Err(Failure::new(
                ErrorCode::NotReady,
                "the daemon is discovering",
            )),
            Ok(json!({"invalid_reply":true})),
        ] {
            let (backend, reply) = fixture(Some(answer));
            assert!(read(&backend, route).is_err(), "read {route}");
            let calls = reply.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0][0], "GET");
            assert!(calls[0][2].is_null());
        }
    }
}

#[test]
fn list_responses_keep_mcp_envelopes_and_encode_query_values_once() {
    for (route, path, key) in [
        (0, "/zones", "zones"),
        (1, "/rooms", "rooms"),
        (5, "/favorites?zone=Room%20%2F%20%26%40S2", "favorites"),
        (
            6,
            "/library/search?q=Bj%C3%B6rk%20%26%20strings%3F&zone=Room%20%2F%20%26%40S2&limit=7",
            "hits",
        ),
        (7, "/history?limit=15&zone=Room%20%2F%20%26%40S2", "plays"),
        (
            8,
            "/actions?limit=5&client=person%2Btag%40example.invalid&since=-3",
            "actions",
        ),
    ] {
        let (backend, reply) = fixture(Some(Ok(json!([]))));
        let result = read(&backend, route).unwrap();
        assert_eq!(result.structured_content, Some(json!({(key):[]})));
        assert_eq!(*reply.calls.lock().unwrap(), [json!(["GET", path, null])]);
    }
}

#[test]
fn a_read_falls_back_only_when_no_daemon_was_selected() {
    let (backend, reply) = fixture(None);
    let calls = AtomicUsize::new(0);
    let answer: u32 = backend
        .read("/test", || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(7)
        })
        .unwrap();
    assert_eq!(answer, 7);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(reply.calls.lock().unwrap().len(), 1);
}

#[test]
fn undo_receipts_keep_partial_failures_and_signal_errors_without_replay() {
    for partial in [false, true] {
        let mut answer = json!({"summary":"restore finished", "undone":7, "intent":"play"});
        if partial {
            answer["failures"] = json!(["Room: the queue changed", "Office: volume refused"]);
        }
        for checked in [false, true] {
            let (backend, reply) = fixture(Some(Ok(answer.clone())));
            let (result, path, body) = if checked {
                (
                    backend.undo_checked(7),
                    "/undo/checked",
                    json!({"expected_id":7}),
                )
            } else {
                (backend.undo_last(), "/undo", json!({"own_only":true}))
            };
            let result = result.unwrap();
            assert_eq!(result.is_error, partial, "{path}");
            assert_eq!(result.structured_content, Some(answer.clone()));
            assert!(text(&result).contains("restore finished"));
            if partial {
                assert!(text(&result).contains("Not restored: Room: the queue changed"));
                assert!(text(&result).contains("Not restored: Office: volume refused"));
            }
            assert_eq!(
                *reply.calls.lock().unwrap(),
                [json!(["POST", path, body])],
                "retain caller ownership and never replay an undo"
            );
        }
    }
}

#[test]
fn nothing_to_undo_remains_a_successful_daemon_result() {
    let answer = json!({"summary":"nothing to undo"});
    let (backend, reply) = fixture(Some(Ok(answer.clone())));
    let result = backend.undo_last().unwrap();
    assert!(!result.is_error);
    assert_eq!(result.structured_content, Some(answer));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["POST", "/undo", {"own_only":true}])]
    );
}

#[test]
fn failed_or_malformed_undo_never_tries_the_local_action_log() {
    for answer in [
        Err(Failure::new(
            ErrorCode::PlayerUnreachable,
            "restore reply lost",
        )),
        Ok(json!({"undone":7})),
    ] {
        let (backend, reply) = fixture(Some(answer));
        assert!(backend.undo_last().is_err());
        assert_eq!(reply.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn resource_reads_use_daemon_state_and_propagate_failure() {
    let (backend, reply) = fixture(Some(Ok(json!([]))));
    let document: Value = serde_json::from_str(&backend.zones_document().unwrap()).unwrap();
    assert_eq!(document, json!({"zones":[]}));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["GET", "/zones", null])]
    );
    let (backend, reply) = fixture(Some(Err(Failure::new(ErrorCode::NotReady, "not ready"))));
    assert!(backend.zone_document("Room / &@S2").is_err());
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["GET", "/zones/Room%20%2F%20%26%40S2/state", null])]
    );
}

#[test]
fn refresh_returns_the_selected_daemons_diagnostics() {
    let report = json!({
        "players": [],
        "unreachable": [["192.0.2.7", "connection refused"]],
        "ssdp_error": "multicast unavailable"
    });
    let (backend, reply) = fixture(Some(Ok(report.clone())));
    let result = backend.refresh_discovery().unwrap();
    assert_eq!(result.structured_content, Some(report));
    let message = text(&result);
    assert!(message.contains("192.0.2.7: unreachable: connection refused"));
    assert!(message.contains("SSDP discovery failed: multicast unavailable"));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["POST", "/discovery/refresh", {}])]
    );
}

mod extensions;
