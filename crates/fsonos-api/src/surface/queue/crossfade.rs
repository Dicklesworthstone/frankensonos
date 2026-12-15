//! Coordinator crossfade without changing the source, queue or playback intent.

use super::super::Surface;
use crate::{ErrorCode, Failure};
use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::policy::Client;
use fsonos_core::snapshot::ZoneSnapshot;
use fsonos_core::{CoreError, actions, control};
use fsonos_proto::ProtoError;
use fsonos_proto::control::{get_crossfade_mode, get_media_info, set_crossfade_mode};
use fsonos_proto::topology::ZoneGroupInfo;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub const CROSSFADE_READ: &str = "get_crossfade";
pub const CROSSFADE_WRITE: &str = "set_crossfade";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CrossfadeDto {
    /// The coordinator's room, even when a member was requested.
    pub zone: String,
    pub enabled: bool,
    /// Crossfade affects queue transitions; another source can stay selected.
    pub queue_active: bool,
}

impl CrossfadeDto {
    #[must_use]
    pub fn text(&self) -> String {
        let enabled = if self.enabled { "on" } else { "off" };
        let source = if self.queue_active {
            "queue selected"
        } else {
            "another source selected; applies when playing the queue"
        };
        format!("{}: crossfade {enabled} ({source}).\n", self.zone)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrossfadeRequest {
    pub zone: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_enabled: Option<bool>,
}

impl CrossfadeRequest {
    pub fn validate(&self) -> Result<(), Failure> {
        crate::request::zone_name("zone", &self.zone).map(|_| ())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CrossfadeSetDto {
    pub done: String,
    pub state: CrossfadeDto,
    pub changed: bool,
    /// A failed write response was followed by the requested state read back.
    pub recovered: bool,
    /// A failed log write never invites replay of a confirmed change.
    pub logged: bool,
}

impl CrossfadeSetDto {
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = format!("{}\n", self.done);
        if !self.logged {
            text.push_str("The result was confirmed but was not saved to the action log; do not repeat the change to obtain an undo record.\n");
        }
        text
    }
}

fn protocol(error: ProtoError) -> Failure {
    Failure::from(CoreError::from(error))
}

fn stale() -> Failure {
    Failure::invalid("the group's source or crossfade setting changed before the write")
        .with_hint("Read get_crossfade again and review the current group before changing it.")
}

fn uncertain(error: impl std::fmt::Display) -> Failure {
    Failure::new(
        ErrorCode::OutcomeUncertain,
        format!("crossfade outcome is uncertain: {error}; SetCrossfadeMode was not replayed"),
    )
    .with_hint(
        "Read get_crossfade on the original group before another change; do not retry blindly.",
    )
}

impl Surface {
    pub fn get_crossfade(&self, client: &Client, zone: &str) -> Result<CrossfadeDto, Failure> {
        self.guard(client).authorize(CROSSFADE_READ, true)?;
        crate::request::zone_name("zone", zone)?;
        let result = (|| {
            let (households, group) = self.queue_households(client, zone)?;
            let player = control::locate(&households, &group.coordinator)?;
            let enabled = get_crossfade_mode(&*self.transport, player.ip).map_err(protocol)?;
            let media = get_media_info(&*self.transport, player.ip).map_err(protocol)?;
            self.queue_group_unchanged(player.ip, &group)?;
            Ok(CrossfadeDto {
                zone: player.room_name.clone(),
                enabled,
                queue_active: media.uri == format!("x-rincon-queue:{}#0", player.id.0),
            })
        })();
        result.inspect_err(|failure| self.notice(failure))
    }

    pub fn set_crossfade(
        &self,
        client: &Client,
        req: &CrossfadeRequest,
    ) -> Result<CrossfadeSetDto, Failure> {
        self.authorize_logged(client, CROSSFADE_WRITE)?;
        req.validate()?;
        let _changing = self.log.as_ref().map(|log| {
            log.restoring
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let mut undo = None;
        let mut result = self.change_crossfade(client, req, &mut undo);
        let (decision, text) = match &result {
            Ok(done) => ("allow".to_owned(), done.done.clone()),
            Err(failure) => {
                self.notice(failure);
                let decision = if failure.code == ErrorCode::PolicyDenied {
                    format!("deny: {}", failure.detail)
                } else {
                    "allow".into()
                };
                (decision, format!("failed: {}", failure.detail))
            }
        };
        let logged = self.record(
            client,
            format!("{CROSSFADE_WRITE}: {} {}", req.zone, req.enabled),
            decision,
            text,
            undo,
        );
        if let Ok(done) = &mut result {
            done.logged = logged;
        }
        result
    }

    fn crossfade_context(
        &self,
        host: IpAddr,
        group: &ZoneGroupInfo,
        source: &str,
    ) -> Result<(), Failure> {
        self.queue_group_unchanged(host, group)?;
        if get_media_info(&*self.transport, host)
            .map_err(protocol)?
            .uri
            != source
        {
            return Err(stale());
        }
        Ok(())
    }

    fn crossfade_undo(
        &self,
        host: IpAddr,
        group: &ZoneGroupInfo,
        source: &str,
        enabled: bool,
        snaps: &[ZoneSnapshot],
    ) -> String {
        let barrier = || {
            actions::before_state_not_undoable(
                "crossfade change without a verified matching after-state",
            )
        };
        let Ok(households) = self.households() else {
            return barrier();
        };
        let rooms: Vec<_> = snaps.iter().flat_map(|snap| snap.members.clone()).collect();
        let after = actions::rooms_after(&*self.transport, &households, &rooms);
        // The write was confirmed earlier, but another controller may have
        // changed the group before logging. Never adopt its later state as ours.
        if rooms.is_empty()
            || rooms.iter().any(|player| {
                !after.iter().any(|room| {
                    room.player == *player
                        && room.coordinator == group.coordinator
                        && room.source == source
                        && room.crossfade == Some(enabled)
                })
            })
            || self.crossfade_context(host, group, source).is_err()
        {
            return barrier();
        }
        actions::with_after(actions::before_state(snaps), &after).unwrap_or_else(barrier)
    }

    fn change_crossfade(
        &self,
        client: &Client,
        req: &CrossfadeRequest,
        undo: &mut Option<String>,
    ) -> Result<CrossfadeSetDto, Failure> {
        let (households, group) = self.queue_households(client, &req.zone)?;
        let player = control::locate(&households, &group.coordinator)?;
        let host = player.ip;
        let before = get_crossfade_mode(&*self.transport, host).map_err(protocol)?;
        if req
            .expected_enabled
            .is_some_and(|expected| expected != before)
        {
            return Err(stale());
        }
        let source = get_media_info(&*self.transport, host)
            .map_err(protocol)?
            .uri;
        self.queue_group_unchanged(host, &group)?;
        let state = CrossfadeDto {
            zone: player.room_name.clone(),
            enabled: req.enabled,
            queue_active: source == format!("x-rincon-queue:{}#0", player.id.0),
        };
        if before == req.enabled {
            return Ok(CrossfadeSetDto {
                done: format!(
                    "{}'s crossfade is already {}",
                    state.zone,
                    if before { "on" } else { "off" }
                ),
                state,
                changed: false,
                recovered: false,
                logged: false,
            });
        }
        let (mut snaps, missed) = if self.log.is_some() {
            actions::capture_zones(
                &*self.transport,
                &households,
                std::slice::from_ref(&player.id),
                self.now(),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        self.crossfade_context(host, &group, &source)?;
        if get_crossfade_mode(&*self.transport, host).map_err(protocol)? != before {
            return Err(stale());
        }
        self.guard(client).authorize(CROSSFADE_WRITE, false)?;
        for snap in &mut snaps {
            snap.crossfade = Some(before);
        }
        // A sent write blocks undo of older actions unless its complete before
        // and after state can be retained. No response triggers a second write.
        *undo = Some(actions::before_state_not_undoable(
            "uncertain crossfade change",
        ));
        let sent = set_crossfade_mode(&*self.transport, host, req.enabled);
        self.crossfade_context(host, &group, &source)
            .map_err(uncertain)?;
        let observed = get_crossfade_mode(&*self.transport, host).map_err(uncertain)?;
        self.queue_group_unchanged(host, &group)
            .map_err(uncertain)?;
        if observed != req.enabled {
            if observed == before
                && let Err(error @ ProtoError::SoapFault { .. }) = sent
            {
                *undo = None;
                return Err(protocol(error));
            }
            return Err(uncertain("the requested setting was not confirmed"));
        }
        let recovered = sent.is_err();
        if missed.is_empty() && !snaps.is_empty() {
            *undo = Some(self.crossfade_undo(host, &group, &source, req.enabled, &snaps));
        } else {
            *undo = Some(actions::before_state_not_undoable(
                "crossfade change without a complete playback snapshot",
            ));
        }
        let detail = if recovered {
            " (confirmed by read-back)"
        } else {
            ""
        };
        Ok(CrossfadeSetDto {
            done: format!(
                "{}'s crossfade is {}{detail}",
                state.zone,
                if req.enabled { "on" } else { "off" }
            ),
            state,
            changed: true,
            recovered,
            logged: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsonos_core::clock::SystemClock;
    use fsonos_core::policy::Policy;
    use fsonos_core::snapshot::SnapshotSource;
    use fsonos_core::store::MemStore;
    use fsonos_types::{PlayerId, TransportState};
    use std::sync::{Arc, Mutex};

    #[test]
    fn unavailable_inventory_cannot_return_an_unprotected_crossfade_snapshot() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let surface = Surface::new(
            Box::new(crate::surface::testing::Canned {
                out_args: "",
                sent: Arc::clone(&sent),
            }),
            Box::new(|_| Err(Failure::new(ErrorCode::NotReady, "inventory unavailable"))),
            Policy::default(),
            Box::new(SystemClock),
        )
        .with_action_log(Box::new(MemStore::default()), "test");
        let player = PlayerId("RINCON_TEST".into());
        let mut snap = ZoneSnapshot {
            household: None,
            coordinator: player.clone(),
            members: vec![player.clone()],
            levels: Vec::new(),
            group_volume: None,
            transport_state: TransportState::Stopped,
            play_mode: None,
            crossfade: Some(false),
            source: SnapshotSource::Nothing,
            captured_at: 0,
        };
        let group = ZoneGroupInfo {
            id: "test".into(),
            coordinator: player,
            members: Vec::new(),
        };
        let host = "192.0.2.1".parse().unwrap();
        let specific = surface.crossfade_undo(host, &group, "", true, &[snap.clone()]);
        assert!(!actions::undoable(Some(&specific)));
        for known in [Some(false), Some(true), None] {
            snap.crossfade = known;
            let before = actions::before_state(std::slice::from_ref(&snap));
            let after = surface.with_after(before.clone(), std::slice::from_ref(&snap), &[]);
            if known.is_some() {
                assert!(!actions::undoable(after.as_deref()));
            } else {
                assert_eq!(
                    after, before,
                    "legacy snapshots retain their prior behavior"
                );
            }
        }
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn explicit_booleans_preserve_false_preconditions() {
        let req: CrossfadeRequest =
            serde_json::from_str(r#"{"zone":"Room","enabled":true,"expected_enabled":false}"#)
                .unwrap();
        assert_eq!(req.expected_enabled, Some(false));
        req.validate().unwrap();
        for json in [
            r#"{"zone":"Room"}"#,
            r#"{"zone":"Room","enabled":"false"}"#,
            r#"{"zone":"Room","enabled":false,"expected":true}"#,
        ] {
            assert!(serde_json::from_str::<CrossfadeRequest>(json).is_err());
        }
        assert!(
            CrossfadeRequest {
                zone: " ".into(),
                ..req
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn a_lost_response_is_not_retryable() {
        let failure = uncertain("response lost");
        assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
        assert!(!failure.retryable());
    }
}
