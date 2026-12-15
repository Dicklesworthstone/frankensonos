use super::*;
use crate::tools::Daemon;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_proto::{ProtoError, Transport};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

struct NoSpeakerIo;
impl Transport for NoSpeakerIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("forwarded or unauthorized crossfade must not reach local speakers")
    }
}
struct Reply {
    calls: Mutex<Vec<Value>>,
    answer: Option<Result<Value, Failure>>,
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
fn backend(reply: &Arc<Reply>) -> Backend {
    Backend::new(
        Box::new(NoSpeakerIo),
        Box::new(|_| panic!("no local survey")),
        Policy::default(),
        Client::Unknown,
        Box::new(SystemClock),
    )
    .with_daemon(reply.clone())
}
fn request() -> CrossfadeRequest {
    CrossfadeRequest {
        zone: "Room@S2".into(),
        enabled: true,
        expected_enabled: Some(false),
    }
}
#[test]
fn read_escapes_the_room_and_preserves_observed_false() {
    let state = json!({"zone":"A/B & É","enabled":false,"queue_active":false});
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: Some(Ok(state.clone())),
    });
    let result = backend(&reply).get_crossfade("A/B & É").unwrap();
    assert_eq!(result.structured_content, Some(state));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!([
            "GET",
            "/zones/A%2FB%20%26%20%C3%89/crossfade",
            null
        ])]
    );
}
#[test]
fn changes_preserve_false_preconditions_and_unlogged_receipts() {
    let value = json!({"done":"crossfade on","state":{"zone":"Room","enabled":true,"queue_active":true},
        "changed":true,"recovered":true,"logged":false});
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: Some(Ok(value.clone())),
    });
    let result = backend(&reply).set_crossfade(&request()).unwrap();
    assert_eq!(result.structured_content, Some(value));
    assert_eq!(
        *reply.calls.lock().unwrap(),
        [json!(["POST", "/crossfade", request()])]
    );
}
#[test]
fn failed_or_unreadable_daemon_writes_never_fall_back_locally() {
    for answer in [
        Err(Failure::new(ErrorCode::OutcomeUncertain, "lost receipt")),
        Err(Failure::invalid("changed setting")),
        Ok(json!({"done":"no confirmed setting"})),
    ] {
        let reply = Arc::new(Reply {
            calls: Mutex::default(),
            answer: Some(answer),
        });
        assert!(backend(&reply).set_crossfade(&request()).is_err());
        assert_eq!(
            *reply.calls.lock().unwrap(),
            [json!(["POST", "/crossfade", request()])]
        );
    }
}
#[test]
fn direct_control_still_authorizes_the_actual_caller() {
    let reply = Arc::new(Reply {
        calls: Mutex::default(),
        answer: None,
    });
    let error = backend(&reply).set_crossfade(&request()).unwrap_err();
    assert!(error.message.contains("POLICY_DENIED"));
}
