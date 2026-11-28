//! A read-only preview of all independent DJs selected by a smart room target.

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::dj::SteerConstraints;
use fsonos_api::surface::dj_rehearse::DjRehearseRequest;
use fsonos_api::surface::dj_rehearse_set::DjRehearsalSetDto;

use super::{Backend, respond, with_backend_off_thread};

impl Backend {
    /// The `dj_rehearse` tool, on the running daemon when there is one: its
    /// DJ knows what it has queued ahead.
    pub fn dj_rehearse_set(&self, req: &DjRehearseRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).ok();
        if let Some(answer) = self.on_daemon(
            "POST",
            "/dj/rehearse-set",
            body.as_ref(),
            DjRehearsalSetDto::text,
        ) {
            return answer.map(mark_incomplete);
        }
        respond(|| {
            let set = self.surface.dj_rehearse_set(&self.client, req)?;
            Ok((set.text(), set))
        })
        .map(mark_incomplete)
    }
}

#[tool(
    description = "Rehearse the independent DJs selected by a room, saved alias, all/everywhere or all@S1/all@S2. Groups are deduplicated and planned on one virtual clock, so projected picks in one group affect anti-repeat in the others. Every group keeps its own history, renderer exclusions and current steering deadlines/programs unless the request supplies one shared mood or constraints. Plays, queues, changes and records nothing. The same works/hours/at/mood/constraint/seed fields as dj_rehearse apply, per group. Returns exact group identities with each preview or failure; an incomplete set keeps all successes and isError is true. Use this before starting DJs across rooms. Single-group dj_rehearse keeps its existing contract. Use as_session to preview replacing the saved direction at the simulated start. Filters without a mood follow automatic programs. With no filters or mood this previews clearing steering. for_minutes (1 to 10080) implies as_session and returns to programs after the deadline.",
    annotations(read_only, idempotent)
)]
#[allow(clippy::too_many_arguments)] // dj_steer's steering fields, as agents call them
async fn dj_rehearse_set(
    ctx: &McpContext,
    zone: String,
    works: Option<u32>,
    hours: Option<u32>,
    at: Option<String>,
    mood: Option<String>,
    include_composers: Option<Vec<String>>,
    exclude_composers: Option<Vec<String>>,
    include_artists: Option<Vec<String>>,
    exclude_artists: Option<Vec<String>>,
    include_genres: Option<Vec<String>>,
    exclude_genres: Option<Vec<String>>,
    periods: Option<Vec<String>>,
    exclude_periods: Option<Vec<String>>,
    decades: Option<Vec<u16>>,
    exclude_decades: Option<Vec<u16>>,
    include_keywords: Option<Vec<String>>,
    exclude_keywords: Option<Vec<String>>,
    min_minutes: Option<u32>,
    max_minutes: Option<u32>,
    energy_bias: Option<i8>,
    allow_long: Option<bool>,
    strict: Option<bool>,
    as_session: Option<bool>,
    for_minutes: Option<u32>,
    seed: Option<u64>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = DjRehearseRequest {
        zone,
        works,
        hours,
        at,
        mood,
        constraints: SteerConstraints {
            include_composers: include_composers.unwrap_or_default(),
            exclude_composers: exclude_composers.unwrap_or_default(),
            include_artists: include_artists.unwrap_or_default(),
            exclude_artists: exclude_artists.unwrap_or_default(),
            include_genres: include_genres.unwrap_or_default(),
            exclude_genres: exclude_genres.unwrap_or_default(),
            periods: periods.unwrap_or_default(),
            exclude_periods: exclude_periods.unwrap_or_default(),
            decades: decades.unwrap_or_default(),
            exclude_decades: exclude_decades.unwrap_or_default(),
            include_keywords: include_keywords.unwrap_or_default(),
            exclude_keywords: exclude_keywords.unwrap_or_default(),
            min_work_minutes: min_minutes,
            max_work_minutes: max_minutes,
            energy_bias: energy_bias.unwrap_or(0),
            allow_long_works: allow_long.unwrap_or(false),
            strict: strict.unwrap_or(false),
        },
        as_session: as_session.unwrap_or(false),
        for_secs: for_minutes.map(|minutes| u64::from(minutes) * 60),
        seed,
    };
    with_backend_off_thread(ctx, move |b| b.dj_rehearse_set(&req)).await
}

fn mark_incomplete(mut result: FinalCallToolResult) -> FinalCallToolResult {
    if result
        .structured_content
        .as_ref()
        .and_then(|value| serde_json::from_value::<DjRehearsalSetDto>(value.clone()).ok())
        .is_some_and(|set| !set.complete)
    {
        result.is_error = true;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Daemon;
    use fsonos_api::{ErrorCode, Failure};
    use fsonos_core::clock::SystemClock;
    use fsonos_core::policy::{Client, Policy};
    use fsonos_proto::{ProtoError, Transport};
    use serde_json::{Value, json};
    use std::net::IpAddr;
    use std::sync::{Arc, Mutex};

    struct NoIo;
    impl Transport for NoIo {
        fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
            panic!("a rehearsal cannot contact a speaker")
        }
    }
    struct Reply {
        calls: Mutex<Vec<Value>>,
        response: Value,
    }
    impl Daemon for Reply {
        fn call(
            &self,
            method: &str,
            path: &str,
            body: Option<&Value>,
        ) -> Option<Result<Value, Failure>> {
            self.calls.lock().unwrap().push(json!([method, path, body]));
            Some(Ok(self.response.clone()))
        }
    }
    #[test]
    fn daemon_forwarding_preserves_complete_and_partial_receipts_for_agents() {
        for complete in [true, false] {
            let mut result = json!({"group":{"household":"S2","coordinator":"fixture-den","coordinator_room":"Den","members":[]},
                "rehearsal":{"zone":"Den","from":"2026-11-28T12:00:00Z","seed":7,"works":[],
                    "summary":{"works":0,"minutes":0,"distinct_artists":0,"explicit":0,"hours":[]}}});
            if !complete {
                result["error"] = serde_json::to_value(
                    Failure::new(ErrorCode::DjPoolEmpty, "No later pick matches").body(),
                )
                .unwrap();
            }
            let response = json!({"target":"all","revision":"a".repeat(64),"complete":complete,"groups":[result]});
            let reply = Arc::new(Reply {
                calls: Mutex::new(Vec::new()),
                response: response.clone(),
            });
            let backend = Backend::new(
                Box::new(NoIo),
                Box::new(|_| panic!("daemon was selected")),
                Policy::default(),
                Client::Cli,
                Box::new(SystemClock),
            )
            .with_daemon(reply.clone());
            let request = DjRehearseRequest {
                zone: "all".into(),
                seed: Some(7),
                works: Some(4),
                ..Default::default()
            };
            let returned = backend.dj_rehearse_set(&request).unwrap();
            assert_eq!(returned.is_error, !complete);
            assert_eq!(returned.structured_content, Some(response));
            assert_eq!(
                *reply.calls.lock().unwrap(),
                vec![json!(["POST", "/dj/rehearse-set", request])]
            );
        }
    }
}
