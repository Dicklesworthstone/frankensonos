use super::*;
use crate::tools::schedules::tests::{NoSpeakerIo, backend};
use fsonos_api::{ErrorCode, Failure, Surface};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::schedule::Schedule;
use fsonos_core::store::{MemStore, Store, StoredSchedule};
use serde_json::{Value, json};
use std::sync::Arc;

const ID: i64 = 7;
const REVISION: &str = "schedule-v1-observed";

fn invoke(
    backend: &Backend,
    action: &str,
    revision: Option<&str>,
) -> McpResult<FinalCallToolResult> {
    match action {
        "pause" => backend.pause_schedule_if_current(ID, true, revision),
        "resume" => backend.pause_schedule_if_current(ID, false, revision),
        "remove" => backend.remove_schedule_if_current(ID, revision),
        _ => unreachable!(),
    }
}

fn receipt(enabled: bool) -> Value {
    json!({
        "id": ID, "revision": "schedule-v1-confirmed", "when": "daily 08:00",
        "action": "pause", "zone": "Fixture room", "summary": "pause the room",
        "creator": "mcp-stdio", "enabled": enabled
    })
}

#[test]
fn reviewed_management_forwards_the_exact_optional_revision_once() {
    for action in ["pause", "resume", "remove"] {
        for revision in [None, Some(REVISION)] {
            let expected = receipt(action != "pause");
            let (backend, reply) = backend(Some(Ok(expected.clone())));
            let result = invoke(&backend, action, revision).unwrap();
            assert!(!result.is_error);
            assert_eq!(result.structured_content, Some(expected));
            let mut body = json!({"id": ID});
            if let Some(revision) = revision {
                body["expected_revision"] = json!(revision);
            }
            assert_eq!(
                *reply.calls.lock().unwrap(),
                [json!(["POST", format!("/schedules/{action}"), body])]
            );
        }
    }
}

#[test]
fn conflicts_lost_replies_and_malformed_receipts_never_repeat_or_fall_back() {
    for action in ["pause", "resume", "remove"] {
        for answer in [
            Err(Failure::new(
                ErrorCode::ConfigChanged,
                "the routine changed",
            )),
            Err(Failure::new(
                ErrorCode::OutcomeUncertain,
                "reply lost after commit",
            )),
            Err(Failure::new(ErrorCode::PolicyDenied, "not your routine")),
            Err(Failure::new(
                ErrorCode::UnknownSchedule,
                "the routine was removed",
            )),
            Ok(json!({"id": ID, "done": "missing confirmed schedule"})),
        ] {
            let (backend, reply) = backend(Some(answer));
            assert!(invoke(&backend, action, Some(REVISION)).is_err());
            assert_eq!(
                *reply.calls.lock().unwrap(),
                [json!([
                    "POST", format!("/schedules/{action}"),
                    {"id": ID, "expected_revision": REVISION}
                ])]
            );
        }
    }
}

fn stored() -> StoredSchedule {
    StoredSchedule {
        id: ID,
        spec: "daily 08:00".into(),
        action: json!({"kind": "pause", "room": "Fixture room", "fade_secs": 0}).to_string(),
        creator: "mcp-stdio".into(),
        enabled: true,
        created: 1_700_000_000,
        last_fired: None,
    }
}

fn standalone(row: &StoredSchedule, client: Client) -> (Backend, Arc<Surface>) {
    let mut store = MemStore::default();
    assert!(store.put_schedule(row).unwrap());
    let surface = Arc::new(
        Surface::new(
            Box::new(NoSpeakerIo),
            Box::new(|_| panic!("routine management must not discover speakers")),
            Policy::default(),
            Box::new(SystemClock),
        )
        .with_action_log(Box::new(store), "reviewed-routines"),
    );
    (Backend::shared(surface.clone(), client), surface)
}

fn schedule(result: FinalCallToolResult) -> ScheduleDto {
    serde_json::from_value(result.structured_content.unwrap()).unwrap()
}

#[test]
fn standalone_management_preserves_later_edits_enabled_changes_and_claims() {
    let original = stored();
    let revision = Schedule::from_stored(&original).unwrap().revision();
    for changed in [
        StoredSchedule {
            spec: "daily 09:30".into(),
            ..original.clone()
        },
        StoredSchedule {
            enabled: false,
            ..original.clone()
        },
        StoredSchedule {
            last_fired: Some(original.created + 60),
            ..original.clone()
        },
    ] {
        let (backend, surface) = standalone(&changed, Client::McpStdio);
        let before = surface.schedules(&Client::Cli).unwrap();
        for action in ["pause", "resume", "remove"] {
            let error = invoke(&backend, action, Some(&revision)).unwrap_err();
            assert_eq!(error.data.unwrap()["code"], "CONFIG_CHANGED", "{action}");
            assert_eq!(surface.schedules(&Client::Cli).unwrap(), before);
        }
    }
}

#[test]
fn standalone_management_accepts_fresh_reviews_and_requires_them_again_after_each_change() {
    let (backend, surface) = standalone(&stored(), Client::McpStdio);
    let observed = surface.schedules(&Client::Cli).unwrap().remove(0);
    let paused = schedule(invoke(&backend, "pause", Some(&observed.revision)).unwrap());
    assert!(!paused.enabled);
    assert_ne!(paused.revision, observed.revision);
    assert_eq!(paused.creator, observed.creator);
    for action in ["pause", "resume", "remove"] {
        assert!(invoke(&backend, action, Some(&observed.revision)).is_err());
    }
    let unchanged = schedule(invoke(&backend, "pause", Some(&paused.revision)).unwrap());
    assert_eq!(unchanged, paused);
    let resumed = schedule(invoke(&backend, "resume", Some(&paused.revision)).unwrap());
    assert!(resumed.enabled);
    assert_ne!(resumed.revision, paused.revision);
    assert!(resumed.last_fired.is_some());
    let removed = schedule(invoke(&backend, "remove", Some(&resumed.revision)).unwrap());
    assert_eq!(removed, resumed);
    assert!(surface.schedules(&Client::Cli).unwrap().is_empty());
}

#[test]
fn a_current_revision_does_not_grant_ownership_of_another_callers_routine() {
    let row = StoredSchedule {
        creator: "tag:another-agent".into(),
        ..stored()
    };
    let revision = Schedule::from_stored(&row).unwrap().revision();
    let (backend, surface) = standalone(&row, Client::McpStdio);
    let before = surface.schedules(&Client::Cli).unwrap();
    for action in ["pause", "resume", "remove"] {
        let error = invoke(&backend, action, Some(&revision)).unwrap_err();
        assert_eq!(error.data.unwrap()["code"], "POLICY_DENIED");
        assert_eq!(surface.schedules(&Client::Cli).unwrap(), before);
    }
}

#[test]
fn management_tools_advertise_optional_revision_and_no_automatic_retry() {
    let server = fastmcp_server::ServerBuilder::try_new_with_fixed_protocol_policy(
        "reviewed-routines",
        "1.0",
        fastmcp::ProtocolPolicy::Auto,
    )
    .unwrap()
    .tool(PauseSchedule)
    .tool(ResumeSchedule)
    .tool(RemoveSchedule)
    .try_build()
    .unwrap();
    for tool in server.tools() {
        let value = serde_json::to_value(&tool).unwrap();
        assert_eq!(value["inputSchema"]["required"], json!(["id"]));
        assert!(
            value["inputSchema"]["properties"]
                .get("expected_revision")
                .is_some()
        );
        assert_ne!(value["annotations"]["idempotentHint"], true);
        assert_ne!(value["annotations"]["readOnlyHint"], true);
        assert!(
            tool.description
                .as_deref()
                .unwrap()
                .contains("CONFIG_CHANGED")
        );
    }
}
