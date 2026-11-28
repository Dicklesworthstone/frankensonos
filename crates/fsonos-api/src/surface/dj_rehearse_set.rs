//! A read-only DJ preview for every independent group in a smart room target.
//! The existing single-group endpoint retains its response and behavior.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::policy::Client;
use fsonos_types::PlayerId;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

use super::dj_rehearse::{DjRehearsalDto, DjRehearseRequest};
use super::players::targets::{TargetGroupDto, resolve_view};
use super::{Surface, no_dj_store, room_view};
use crate::dj::DjSpeakers;
use crate::request::zone_name;
use crate::{ApiError, ErrorCode, Failure};

/// The engine's read-only result for one requested group. A later failure can
/// retain a proposed prefix; it is still an incomplete preview.
pub struct DjRehearsalResult {
    pub rehearsal: Option<DjRehearsalDto>,
    pub error: Option<Failure>,
}

impl DjRehearsalResult {
    #[must_use]
    pub fn failed(error: Failure) -> Self {
        Self {
            rehearsal: None,
            error: Some(error),
        }
    }
}

/// Every requested physical group has a receipt, including an unavailable one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DjRehearsalGroupDto {
    pub group: TargetGroupDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehearsal: Option<DjRehearsalDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

/// `POST /dj/rehearse-set`: simultaneous independent DJs on one virtual clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DjRehearsalSetDto {
    pub target: String,
    /// Physical-group observation, in the same format as `/rooms/resolve`.
    pub revision: String,
    /// Every group produced its bounded preview without failure. As with
    /// single-group rehearsal, a group plans at most 500 works even when its
    /// requested time horizon extends farther.
    pub complete: bool,
    pub groups: Vec<DjRehearsalGroupDto>,
}

impl DjRehearsalSetDto {
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = format!(
            "DJ rehearsal across {}: {} independent groups{}\n",
            self.target,
            self.groups.len(),
            if self.complete { "" } else { " (incomplete)" }
        );
        for result in &self.groups {
            let group = &result.group;
            let _ = writeln!(
                text,
                "\n{}@{}: {}",
                group.coordinator_room,
                group.household,
                group
                    .members
                    .iter()
                    .map(|m| m.room.as_str())
                    .collect::<Vec<_>>()
                    .join(" + ")
            );
            if let Some(rehearsal) = &result.rehearsal {
                text.push_str(&rehearsal.text());
            }
            if let Some(error) = &result.error {
                let _ = writeln!(
                    text,
                    "{}: {}\n{}",
                    error.code.as_str(),
                    error.detail,
                    error.hint
                );
            }
        }
        text
    }
}

impl Surface {
    /// Resolve once, deduplicate physical groups, and plan their hypothetical
    /// picks together. This neither contacts speakers nor records an action.
    pub fn dj_rehearse_set(
        &self,
        client: &Client,
        req: &DjRehearseRequest,
    ) -> Result<DjRehearsalSetDto, Failure> {
        self.guard(client).authorize("dj_rehearse_set", true)?;
        let rehearsal = req.rehearsal(self.clock.now())?;
        let target = zone_name("zone", &req.zone)?;
        let dj = self.dj_engine()?;
        let households = self.households()?;
        let aliases = self.aliases();
        let resolved = resolve_view(&room_view(&households, aliases.as_ref(), client), target)
            .map_err(|error| self.explain(error))?;
        let ids: Vec<_> = resolved
            .groups
            .iter()
            .map(|g| PlayerId(g.coordinator.clone()))
            .collect();
        let speakers: Vec<_> = ids
            .iter()
            .map(|coordinator| DjSpeakers {
                transport: &*self.transport,
                households: &households,
                coordinator,
            })
            .collect();
        let results = self
            .with_dj_store(|store| Ok(dj.rehearse_set(&speakers, store, &rehearsal, &*self.clock)))?
            .ok_or_else(no_dj_store)?;
        if results.len() != resolved.groups.len() {
            return Err(Failure::new(
                ErrorCode::Internal,
                "the DJ returned a different number of group previews than requested",
            ));
        }
        let groups: Vec<_> = resolved
            .groups
            .into_iter()
            .zip(results)
            .map(|(group, result)| DjRehearsalGroupDto {
                group,
                rehearsal: result.rehearsal,
                error: result.error.as_ref().map(Failure::body),
            })
            .collect();
        Ok(DjRehearsalSetDto {
            target: resolved.target,
            revision: resolved.revision,
            complete: groups
                .iter()
                .all(|g| g.error.is_none() && g.rehearsal.is_some()),
            groups,
        })
    }
}
