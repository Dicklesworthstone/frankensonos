//! The `announce` tool: speak, chime or upload a WAV, then put the music back.

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::surface::announce::{
    AbandonAnnouncementRecoveryRequest, AnnounceDto, AnnounceRequest, AnnouncementJobDto,
};
use std::collections::BTreeMap;

use super::{Backend, from_daemon, respond, with_backend_off_thread};

impl Backend {
    pub fn announce_start(&self, req: &AnnounceRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).ok();
        if let Some(answer) = self.on_daemon(
            "POST",
            "/announcements",
            body.as_ref(),
            |job: &AnnouncementJobDto| job.done.clone(),
        ) {
            return answer;
        }
        respond(|| {
            let job = self.surface.start_announcement(&self.client, req)?;
            Ok((job.done.clone(), job))
        })
    }

    pub fn list_announcements(&self) -> McpResult<FinalCallToolResult> {
        #[derive(serde::Serialize)]
        struct JobsDto {
            announcements: Vec<AnnouncementJobDto>,
        }
        respond(|| {
            let jobs: Vec<AnnouncementJobDto> = self.read("/announcements", || {
                self.surface.list_announcements(&self.client)
            })?;
            let text = if jobs.is_empty() {
                "No retained announcements visible to this caller.\n".into()
            } else {
                jobs.iter().map(AnnouncementJobDto::text).collect()
            };
            Ok((
                text,
                JobsDto {
                    announcements: jobs,
                },
            ))
        })
    }

    pub fn get_announcement(&self, id: &str) -> McpResult<FinalCallToolResult> {
        let path = format!("/announcements/{}", super::segment(id));
        if let Some(answer) = self.on_daemon("GET", &path, None, |job: &AnnouncementJobDto| {
            job.done.clone()
        }) {
            return answer;
        }
        respond(|| {
            let job = self.surface.get_announcement(&self.client, id)?;
            Ok((job.done.clone(), job))
        })
    }

    pub fn cancel_announcement(&self, id: &str) -> McpResult<FinalCallToolResult> {
        let path = format!("/announcements/{}/cancel", super::segment(id));
        if let Some(answer) = self.on_daemon(
            "POST",
            &path,
            Some(&serde_json::json!({})),
            |job: &AnnouncementJobDto| job.done.clone(),
        ) {
            return answer;
        }
        respond(|| {
            let job = self.surface.cancel_announcement(&self.client, id)?;
            Ok((job.done.clone(), job))
        })
    }

    pub fn abandon_announcement_recovery(
        &self,
        id: &str,
        confirm_abandon: bool,
    ) -> McpResult<FinalCallToolResult> {
        let request = AbandonAnnouncementRecoveryRequest { confirm_abandon };
        let body = serde_json::to_value(&request).ok();
        let path = format!("/announcements/{}/abandon", super::segment(id));
        if let Some(answer) =
            self.on_daemon("POST", &path, body.as_ref(), |job: &AnnouncementJobDto| {
                job.done.clone()
            })
        {
            return answer;
        }
        respond(|| {
            let job = self
                .surface
                .abandon_announcement_recovery(&self.client, id, &request)?;
            Ok((job.done.clone(), job))
        })
    }

    /// The `announce` tool: on the daemon when one runs (its media listener
    /// serves the clip to the players), else here.
    pub fn announce(&self, req: &AnnounceRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&fsonos_api::Failure::new(
                fsonos_api::ErrorCode::Internal,
                error.to_string(),
            ))
        })?;
        let mut clean = false;
        let mut result = respond(|| {
            let announced = match self
                .daemon
                .as_ref()
                .and_then(|daemon| daemon.call("POST", "/announce", Some(&body)))
            {
                Some(answer) => from_daemon::<AnnounceDto>(answer, "POST", "/announce")?,
                None => self.surface.announce(&self.client, req)?,
            };
            clean = announced.complete();
            let mut text = announced.done.clone();
            if !clean {
                text.push_str("\nAnnouncement delivery or restoration was incomplete. Inspect the household receipts and current room state before another action; do not replay the announcement automatically.");
            }
            Ok((text, announced))
        })?;
        result.is_error = !clean;
        Ok(result)
    }
}

#[tool(
    description = "Requires the daemon's media listener (fsonos serve). Give exactly one of `text` (local offline speech backend, at most 1000 characters; optional `voice`), `chime` (bell, beep, rise), or `wav_base64` (16-bit PCM WAV bytes as standard padded base64, at most 16 MiB decoded and five minutes; never a file path). Play it in `rooms` (names, aliases or 'all'; every room when omitted), then restore grouping, source, position, volumes and mute. To retain a reviewed physical audience, pass expected_revisions as an object mapping every explicit rooms target to its unchanged resolve_rooms revision. It requires complete coverage; changed recipients or affected groups refuse before admission. Never drop or silently refresh a reviewed revision. `volume` 0-100, default 35, capped per room by the house policy. Waits through playback and restoration. Incomplete delivery or restoration returns isError=true while preserving every household's outcome, error and not_restored receipt. Inspect those receipts and current room state before another action; never automatically replay an incomplete or uncertain announcement. Not undoable through action history."
)]
#[allow(clippy::too_many_arguments)] // explicit source alternatives and audience review fields
async fn announce(
    ctx: &McpContext,
    text: Option<String>,
    chime: Option<String>,
    wav_base64: Option<String>,
    voice: Option<String>,
    rooms: Option<Vec<String>>,
    volume: Option<u32>,
    expected_revisions: Option<BTreeMap<String, String>>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = AnnounceRequest {
        text,
        chime,
        wav_base64,
        voice,
        rooms: rooms.unwrap_or_default(),
        volume: volume.map(i64::from),
        expected_revisions,
    };
    with_backend_off_thread(ctx, move |b| b.announce(&req)).await
}

#[tool(
    description = "Start an announcement in the daemon without holding this call through playback. Give the same one source and room/volume fields as announce. Optional expected_revisions maps every explicit rooms target to its unchanged resolve_rooms revision, binding admission to the reviewed physical recipients and affected groups; never drop or silently refresh a reviewed revision. Returns a job id immediately after bounded admission; accepted does not mean heard or restored. Inspect get_announcement or list_announcements, and use cancel_announcement to cancel queued or active delivery. Existing per-client/global limits and quiet-hour caps apply. Never repeat an uncertain start: inspect the job list first. Queued jobs without a playback checkpoint are process-local. Checkpointed playback retains durable recovery and terminal receipts across daemon restart under bounded retention; restart never repeats delivery. After a lost reply or restart, inspect retained jobs before starting another clip."
)]
#[allow(clippy::too_many_arguments)] // explicit source alternatives and audience review fields
async fn announce_start(
    ctx: &McpContext,
    text: Option<String>,
    chime: Option<String>,
    wav_base64: Option<String>,
    voice: Option<String>,
    rooms: Option<Vec<String>>,
    volume: Option<u32>,
    expected_revisions: Option<BTreeMap<String, String>>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = AnnounceRequest {
        text,
        chime,
        wav_base64,
        voice,
        rooms: rooms.unwrap_or_default(),
        volume: volume.map(i64::from),
        expected_revisions,
    };
    with_backend_off_thread(ctx, move |backend| backend.announce_start(&req)).await
}

#[tool(
    description = "Read up to 64 active/recent announcement jobs visible to this caller, newest first. Includes queued/preparing/playing/restoring stages, cancellation intent and final restoration receipts; no speech text or uploaded audio. Ordinary callers see their own jobs; the local CLI and configured owner may inspect all. Includes retained interrupted recovery after daemon restart: recovery=true identifies those jobs and can_abandon_recovery reports whether abandonment may currently be available. Read-only; never starts, restores or repeats playback.",
    annotations(read_only, idempotent)
)]
async fn list_announcements(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::list_announcements).await
}

#[tool(
    description = "Read one retained announcement by its exact returned id, including durable recovery receipts after daemon restart. Cancellation requested is not completion: continue reading until completed, cancelled or failed and inspect the final restoration report. For recovery=true, failed delivery can still include successful restoration; read result and not_restored. can_abandon_recovery is advisory: abandon_announcement_recovery rechecks authority and requires explicit confirmation to leave current playback unrestored. Read-only; unknown/expired or another caller's job returns NO_MATCH.",
    annotations(read_only, idempotent)
)]
async fn get_announcement(
    ctx: &McpContext,
    id: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| backend.get_announcement(&id)).await
}

#[tool(
    description = "Request cancellation of your exact announcement job, or any job when acting as the owner. Waiting work is released without speaker writes. Active playback is stopped only while the daemon still owns its announcement source/group, then normal restoration continues; manual changes are preserved. The returned status may still be playing/restoring. Read get_announcement until terminal and inspect not_restored. Repeating cancellation or cancelling a finished job never repeats Stop or playback. Imported recovery has no original delivery worker to cancel: inspect get_announcement and use abandon_announcement_recovery only when deliberately leaving current playback unrestored."
)]
async fn cancel_announcement(
    ctx: &McpContext,
    id: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| backend.cancel_announcement(&id)).await
}

#[tool(
    description = "Explicitly abandon your interrupted announcement recovery, or any recovery as the configured owner. Give the exact job id and confirm_abandon=true after deciding to keep current playback and manage the rooms yourself. Sends no speaker commands: it does not stop the clip or restore the previous source, grouping, position or levels. Durably retires all still-unclaimed household records for this job together, retains incomplete receipts and permits new announcements. Claimed/in-progress cleanup refuses without abandoning any household; ordinary cancel_announcement keeps its restoration behavior. Repeating a completed request returns the retained final receipt. If a response is lost, read get_announcement before another intent."
)]
async fn abandon_announcement_recovery(
    ctx: &McpContext,
    id: String,
    confirm_abandon: bool,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| {
        backend.abandon_announcement_recovery(&id, confirm_abandon)
    })
    .await
}

#[cfg(test)]
mod tests;
