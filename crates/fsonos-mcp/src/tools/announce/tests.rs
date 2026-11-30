use super::*;
use crate::tools::Daemon;
use fsonos_api::{ErrorCode, Failure};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_proto::{ProtoError, Transport};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

const ID: &str = "0123456789abcdef0123456789abcdef";

struct NoIo;
impl Transport for NoIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("daemon announcement jobs must never fall back to local speaker I/O")
    }
}

struct Reply {
    calls: Mutex<Vec<Value>>,
    answer: Result<Value, Failure>,
}
impl Daemon for Reply {
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Option<Result<Value, Failure>> {
        self.calls.lock().unwrap().push(json!([method, path, body]));
        Some(self.answer.clone())
    }
}

fn backend(reply: &Arc<Reply>) -> Backend {
    Backend::new(
        Box::new(NoIo),
        Box::new(|_| panic!("forwarding must not survey")),
        Policy::default(),
        Client::Unknown,
        Box::new(SystemClock),
    )
    .with_daemon(reply.clone())
}

fn job() -> Value {
    json!({"id":ID,"done":"announcement queued","kind":"chime","rooms":["Den@S2"],
        "phase":"queued","created_at":10,"finished_at":null,"cancel_requested":false,
        "can_cancel":true,"progress":[],"result":null,"error":null})
}

fn synchronous_request() -> AnnounceRequest {
    AnnounceRequest {
        chime: Some("bell".into()),
        rooms: vec!["Fixture one@S1".into(), "Fixture two@S2".into()],
        volume: Some(20),
        ..AnnounceRequest::default()
    }
}

fn finished_report() -> Value {
    json!({
        "done": "announced in both households; everything put back",
        "clean": true,
        "households": [
            {"lead": "Fixture one", "rooms": ["Fixture one"],
             "levels": [{"room": "Fixture one", "volume": 20}], "outcome": "finished"},
            {"lead": "Fixture two", "rooms": ["Fixture two"],
             "levels": [{"room": "Fixture two", "volume": 20}], "outcome": "finished"}
        ]
    })
}

#[test]
fn synchronous_announcements_preserve_successful_and_failed_household_receipts() {
    let mut reports = vec![(finished_report(), false)];
    for outcome in ["failed", "never_started", "deadline", "cancelled"] {
        let mut report = finished_report();
        report["clean"] = json!(false);
        report["households"][1]["outcome"] = json!(outcome);
        if outcome == "failed" {
            report["households"][1]["error"] = json!("speaker rejected the clip");
        }
        reports.push((report, true));
    }
    let mut unrestored = finished_report();
    unrestored["clean"] = json!(false);
    unrestored["households"][1]["not_restored"] =
        json!(["Fixture two volume: changed by listener"]);
    reports.push((unrestored, true));
    for (report, incomplete) in reports {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Ok(report.clone()),
        });
        let request = synchronous_request();
        let result = backend(&reply).announce(&request).unwrap();
        assert_eq!(result.is_error, incomplete);
        assert_eq!(result.structured_content, Some(report));
        let content = serde_json::to_string(&result.content).unwrap();
        assert_eq!(content.contains("do not replay"), incomplete);
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["POST", "/announce", request])]
        );
    }
}

#[test]
fn contradictory_or_empty_announcement_reports_cannot_claim_completed_delivery() {
    let mut failed = finished_report();
    failed["households"][1]["outcome"] = json!("failed");
    let mut error = finished_report();
    error["households"][1]["error"] = json!("clip error");
    let mut unrestored = finished_report();
    unrestored["households"][1]["not_restored"] = json!(["previous queue not restored"]);
    let mut empty = finished_report();
    empty["households"] = json!([]);
    let mut unclean = finished_report();
    unclean["clean"] = json!(false);
    for report in [failed, error, unrestored, empty, unclean] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Ok(report.clone()),
        });
        let result = backend(&reply).announce(&synchronous_request()).unwrap();
        assert!(result.is_error);
        assert_eq!(result.structured_content, Some(report));
        assert_eq!(reply.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn failed_or_malformed_synchronous_announcement_replies_never_repeat_delivery() {
    for answer in [
        Err(Failure::new(
            ErrorCode::OutcomeUncertain,
            "reply lost after playback",
        )),
        Err(Failure::new(ErrorCode::PolicyDenied, "not permitted")),
        Ok(json!({"done": "missing household receipt", "clean": true})),
    ] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer,
        });
        assert!(backend(&reply).announce(&synchronous_request()).is_err());
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["POST", "/announce", synchronous_request()])]
        );
    }
}

#[test]
fn start_forwards_once_with_original_target_and_returns_the_retained_job() {
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: Ok(job()),
    });
    let request = AnnounceRequest {
        chime: Some("bell".into()),
        rooms: vec!["Den@S2".into()],
        volume: Some(25),
        ..AnnounceRequest::default()
    };
    let result = backend(&reply).announce_start(&request).unwrap();
    assert_eq!(result.structured_content, Some(job()));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["POST", "/announcements", request])]
    );
}

#[test]
fn list_status_and_cancel_keep_the_same_daemon_job_identity() {
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: Ok(json!([job()])),
    });
    assert_eq!(
        backend(&reply)
            .list_announcements()
            .unwrap()
            .structured_content,
        Some(json!({"announcements":[job()]}))
    );
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["GET", "/announcements", null])]
    );
    for cancel in [false, true] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Ok(job()),
        });
        let backend = backend(&reply);
        let response = if cancel {
            backend.cancel_announcement(ID)
        } else {
            backend.get_announcement(ID)
        }
        .unwrap();
        assert_eq!(response.structured_content, Some(job()));
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [if cancel {
                json!(["POST", format!("/announcements/{ID}/cancel"), {}])
            } else {
                json!(["GET", format!("/announcements/{ID}"), null])
            }]
        );
    }
}

#[test]
fn failed_or_malformed_start_and_cancel_never_replay_locally() {
    for answer in [
        Err(Failure::new(ErrorCode::OutcomeUncertain, "reply lost")),
        Err(Failure::new(ErrorCode::PolicyDenied, "not allowed")),
        Ok(json!({"done":"missing job identity"})),
    ] {
        for cancel in [false, true] {
            let reply = Arc::new(Reply {
                calls: Mutex::default(),
                answer: answer.clone(),
            });
            let backend = backend(&reply);
            let result = if cancel {
                backend.cancel_announcement(ID)
            } else {
                backend.announce_start(&AnnounceRequest {
                    chime: Some("beep".into()),
                    ..AnnounceRequest::default()
                })
            };
            assert!(result.is_err());
            assert_eq!(reply.calls.lock().unwrap().len(), 1);
        }
    }
}

#[test]
fn job_tools_register_with_read_hints_and_required_cancel_identity() {
    let server = fastmcp_server::ServerBuilder::try_new_with_fixed_protocol_policy(
        "announcement-jobs",
        "1.0",
        fastmcp::ProtocolPolicy::Auto,
    )
    .unwrap()
    .tool(AnnounceStart)
    .tool(ListAnnouncements)
    .tool(GetAnnouncement)
    .tool(CancelAnnouncement)
    .tool(AbandonAnnouncementRecovery)
    .try_build()
    .unwrap();
    for tool in server.tools() {
        let value = serde_json::to_value(&tool).unwrap();
        let read = matches!(
            tool.name.as_str(),
            "list_announcements" | "get_announcement"
        );
        assert_eq!(value["annotations"]["readOnlyHint"] == true, read);
        if matches!(
            tool.name.as_str(),
            "get_announcement" | "cancel_announcement" | "abandon_announcement_recovery"
        ) {
            assert!(
                value["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("id"))
            );
        }
        if tool.name == "abandon_announcement_recovery" {
            assert!(
                value["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("confirm_abandon"))
            );
        }
        if tool.name == "announce_start" {
            for key in ["text", "chime", "wav_base64", "voice", "rooms", "volume"] {
                assert!(value["inputSchema"]["properties"].get(key).is_some());
            }
        }
    }
}

#[test]
fn abandon_forwards_the_exact_confirmed_job_without_local_fallback_or_replay() {
    for confirm_abandon in [false, true] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Err(Failure::new(ErrorCode::OutcomeUncertain, "reply lost")),
        });
        assert!(
            backend(&reply)
                .abandon_announcement_recovery(ID, confirm_abandon)
                .is_err()
        );
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!([
                "POST", format!("/announcements/{ID}/abandon"),
                {"confirm_abandon": confirm_abandon}
            ])]
        );
    }
    let mut receipt = job();
    receipt["phase"] = json!("failed");
    receipt["finished_at"] = json!(20);
    receipt["can_cancel"] = json!(false);
    receipt["recovery"] = json!(true);
    receipt["can_abandon_recovery"] = json!(false);
    receipt["done"] = json!("recovery abandoned; playback left as found");
    receipt["result"] = json!({
        "done": "recovery abandoned; playback left as found",
        "clean": false,
        "households": [{
            "lead": "Den", "rooms": ["Den"], "levels": [], "outcome": "failed",
            "error": "recovery abandoned by explicit request",
            "not_restored": ["previous playback and levels were not restored"]
        }]
    });
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: Ok(receipt.clone()),
    });
    assert_eq!(
        backend(&reply)
            .abandon_announcement_recovery(ID, true)
            .unwrap()
            .structured_content,
        Some(receipt)
    );
    assert_eq!(reply.calls.lock().unwrap().len(), 1);
}
