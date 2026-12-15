//! Restore a source without replaying uncertain writes or the whole snapshot.
//! The one transient-402 retry stays inside the source step, before Seek or
//! Play can run. A changed source, group or queue during settling cancels it.

use super::{RestoreOp, SnapshotSource, ZoneSnapshot, queue_update_id, run};
use crate::topology::read_at;
use crate::{CoreError, HouseholdState};
use fsonos_proto::control::{self as soap, MediaInfo};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;
use std::time::Duration;

mod silent;

/// A just-finished announcement can briefly refuse a source with UPnP 402.
const SETTLE: Duration = Duration::from_millis(750);

struct Target {
    uri: String,
    metadata: String,
    revision: Option<u32>,
}

impl Target {
    fn snapshot<T: Transport + ?Sized>(
        t: &T,
        host: IpAddr,
        snap: &ZoneSnapshot,
    ) -> Result<Self, CoreError> {
        Ok(match &snap.source {
            // An empty original source is restored by Stop, without selecting
            // an empty URI. Keep the currently selected source bound while
            // restoring its independent setting before that Stop.
            SnapshotSource::Nothing => {
                let media = soap::get_media_info(t, host)?;
                let revision = media
                    .uri
                    .starts_with("x-rincon-queue:")
                    .then(|| queue_update_id(t, host))
                    .transpose()?;
                Self {
                    uri: media.uri,
                    metadata: media.uri_metadata,
                    revision,
                }
            }
            SnapshotSource::Queue { update_id, .. } => Self {
                uri: format!("x-rincon-queue:{}#0", snap.coordinator.0),
                metadata: String::new(),
                revision: Some(*update_id),
            },
            SnapshotSource::Uri { uri, metadata, .. } => Self {
                uri: uri.clone(),
                metadata: if crate::tv_input::is_tv_input_uri(uri) {
                    String::new()
                } else {
                    metadata.clone()
                },
                revision: None,
            },
        })
    }

    fn of(snap: &ZoneSnapshot, op: &RestoreOp) -> Option<Self> {
        match op {
            RestoreOp::PlayQueue => Some(Self {
                uri: format!("x-rincon-queue:{}#0", snap.coordinator.0),
                metadata: String::new(),
                revision: match snap.source {
                    SnapshotSource::Queue { update_id, .. } => Some(update_id),
                    _ => None,
                },
            }),
            RestoreOp::SetUri { uri, metadata } => Some(Self {
                uri: uri.clone(),
                metadata: metadata.clone(),
                revision: None,
            }),
            _ => None,
        }
    }

    fn matches(&self, media: &MediaInfo) -> bool {
        media.uri == self.uri
            && (self.metadata.trim().is_empty()
                || media.uri_metadata.trim() == self.metadata.trim()
                || fsonos_proto::didl::equivalent_metadata(&media.uri_metadata, &self.metadata))
    }

    fn queue_unchanged<T: Transport + ?Sized>(&self, t: &T, host: IpAddr) -> Result<(), CoreError> {
        if let Some(expected) = self.revision
            && queue_update_id(t, host)? != expected
        {
            return Err(unproven("the queue changed during snapshot restoration"));
        }
        Ok(())
    }

    fn confirmed<T: Transport + ?Sized>(
        &self,
        t: &T,
        host: IpAddr,
        coordinator: &PlayerId,
        members: &[PlayerId],
    ) -> Result<bool, CoreError> {
        if !self.matches(&soap::get_media_info(t, host)?) {
            return Ok(false);
        }
        self.queue_unchanged(t, host)?;
        if group(t, host, coordinator)?.as_slice() != members {
            return Ok(false);
        }
        self.queue_unchanged(t, host)?;
        // A source switch during the preceding reads must not authorize Seek.
        Ok(self.matches(&soap::get_media_info(t, host)?))
    }
}

struct Anchor {
    media: MediaInfo,
    track: u32,
    track_uri: String,
    state: TransportState,
    members: Vec<PlayerId>,
}

impl Anchor {
    fn same_source(&self, after: &Self) -> bool {
        super::same_media(&self.media, &after.media) && self.members == after.members
    }

    fn agrees(&self, after: &Self) -> bool {
        self.same_source(after)
            && self.track == after.track
            && self.track_uri == after.track_uri
            && self.state == after.state
    }

    fn read<T: Transport + ?Sized>(
        t: &T,
        host: IpAddr,
        coordinator: &PlayerId,
    ) -> Result<Self, CoreError> {
        let media = soap::get_media_info(t, host)?;
        let position = soap::get_position_info(t, host)?;
        Ok(Self {
            media,
            track: position.track,
            track_uri: position.uri,
            state: soap::get_transport_info(t, host)?.state,
            members: group(t, host, coordinator)?,
        })
    }
}

fn group<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    coordinator: &PlayerId,
) -> Result<Vec<PlayerId>, CoreError> {
    let topology = read_at(t, host, coordinator)?;
    if !crate::topology::coordinator_at(&topology, host, coordinator)? {
        return Err(unproven(
            "the snapshot player no longer owns its control address",
        ));
    }
    let group = topology
        .groups
        .iter()
        .find(|g| g.coordinator == *coordinator)
        .ok_or_else(|| unproven("the snapshot player no longer leads its group"))?;
    let mut members: Vec<_> = group.members.iter().map(|m| m.uuid.clone()).collect();
    members.sort_by_key(|p| p.0.clone());
    Ok(members)
}

fn unproven(why: &str) -> CoreError {
    ProtoError::Malformed(why.into()).into()
}

fn restore_tv<T: Transport + ?Sized>(
    t: &T,
    household: &HouseholdState,
    snap: &ZoneSnapshot,
    op: &RestoreOp,
    uri: &str,
    vet: &dyn Fn(&RestoreOp) -> Result<RestoreOp, String>,
) -> Result<(), CoreError> {
    if !crate::tv_input::is_local_tv_input_uri(uri, &snap.coordinator) {
        return Err(CoreError::TargetChanged(
            "the captured TV input does not belong to the snapshot coordinator".into(),
        ));
    }
    let houses = std::slice::from_ref(household);
    let player = crate::control::locate(houses, &snap.coordinator)?;
    let prepared = crate::tv_input::PreparedTvInput::prepare(t, player)?;
    // Group restoration may have just run, or may have been excluded by the
    // caller. Only the captured rooms may hear the live input.
    let mut fresh = HouseholdState::default();
    fresh.apply_topology(&read_at(t, player.ip, &snap.coordinator)?);
    let members = super::member_rooms(&fresh, &snap.coordinator);
    if members.len() != snap.members.len() || !members.iter().all(|id| snap.members.contains(id)) {
        return Err(CoreError::TargetChanged(
            "the TV room's current group differs from the captured audience".into(),
        ));
    }
    if !vet(op).is_ok_and(|approved| approved == *op) {
        return Err(unproven("TV input restoration authorization changed"));
    }
    prepared.select(t, houses, &snap.coordinator)
}

pub(super) fn restore<T: Transport + ?Sized>(
    t: &T,
    household: &HouseholdState,
    host: IpAddr,
    snap: &ZoneSnapshot,
    op: &RestoreOp,
    vet: &dyn Fn(&RestoreOp) -> Result<RestoreOp, String>,
) -> Result<(), CoreError> {
    if let RestoreOp::SetCrossfade(enabled) = op {
        return restore_crossfade(t, household, host, snap, *enabled, vet);
    }
    if let RestoreOp::SetUri { uri, .. } = op
        && (snap.source.tv_input_uri().is_some() || crate::tv_input::is_tv_input_uri(uri))
    {
        if snap.source.tv_input_uri() != Some(uri.as_str()) {
            return Err(unproven(
                "the authorized TV input differs from the snapshot",
            ));
        }
        return restore_tv(t, household, snap, op, uri, vet);
    }
    let Some(target) = Target::of(snap, op) else {
        return run(t, household, host, &snap.coordinator, op);
    };
    let before = Anchor::read(t, host, &snap.coordinator)?;
    let silent = matches!(
        snap.transport_state,
        TransportState::Paused | TransportState::Stopped
    );
    let before = if silent {
        silent::prepare(t, household, host, &snap.coordinator, before, vet)?
    } else {
        before
    };
    target.queue_unchanged(t, host)?;
    // These reads can outlive the caller's ownership proof. Recheck the
    // same approved operation after them, immediately before its write.
    if !vet(op).is_ok_and(|approved| approved == *op) {
        return Err(unproven("source restoration authorization changed"));
    }
    if silent {
        silent::before_selection(t, host, &snap.coordinator, &before)?;
    }
    let first = run(t, household, host, &snap.coordinator, op);
    let result = match first {
        Err(error @ CoreError::Proto(ProtoError::SoapFault { code: 402, .. })) => {
            std::thread::sleep(SETTLE);
            // This is a definite refusal, not an indeterminate write. Still,
            // retry only against the context the first attempt observed.
            let unchanged = target.queue_unchanged(t, host).is_ok()
                && Anchor::read(t, host, &snap.coordinator)
                    .is_ok_and(|after| before.agrees(&after))
                && vet(op).is_ok_and(|approved| approved == *op)
                && (!silent
                    || silent::before_selection(t, host, &snap.coordinator, &before).is_ok());
            if !unchanged {
                return Err(error);
            }
            run(t, household, host, &snap.coordinator, op)
        }
        result => result,
    };
    match result {
        Ok(()) => {
            if target.confirmed(t, host, &snap.coordinator, &before.members)? {
                Ok(())
            } else {
                Err(unproven(
                    "the snapshot source was not confirmed after its write",
                ))
            }
        }
        Err(error) => {
            let ambiguous = matches!(
                &error,
                CoreError::Proto(ProtoError::Network { .. } | ProtoError::Malformed(_))
                    | CoreError::Uncertain(_)
            );
            if ambiguous
                && target
                    .confirmed(t, host, &snap.coordinator, &before.members)
                    .unwrap_or(false)
            {
                // Read-back proves the effect. Do not reset this source again.
                Ok(())
            } else {
                Err(error)
            }
        }
    }?;
    if silent {
        silent::after_selection(t, host, &snap.coordinator, &target, &before.members)?;
    }
    if matches!(op, RestoreOp::PlayQueue)
        && let Some(mode) = snap.play_mode
    {
        // Ordering is part of restoring this queue source. Recheck the same
        // source authorization before its setting, and do not resume unless
        // both the setting and the original queue/group still agree.
        if !vet(op).is_ok_and(|approved| approved == *op) {
            return Err(unproven("queue restoration authorization changed"));
        }
        super::play_mode::restore(t, host, &snap.coordinator, mode)?;
        if !target.confirmed(t, host, &snap.coordinator, &before.members)? {
            return Err(unproven("the queue changed while restoring its play mode"));
        }
        if silent {
            silent::after_selection(t, host, &snap.coordinator, &target, &before.members)?;
        }
    }
    Ok(())
}

/// Restore only a known setting after its source has been established. The
/// surrounding guard can reject changed ownership immediately before the write.
/// A lost reply is reconciled by observation, never by a second Set.
fn restore_crossfade<T: Transport + ?Sized>(
    t: &T,
    household: &HouseholdState,
    host: IpAddr,
    snap: &ZoneSnapshot,
    enabled: bool,
    vet: &dyn Fn(&RestoreOp) -> Result<RestoreOp, String>,
) -> Result<(), CoreError> {
    if snap.crossfade != Some(enabled) {
        return Err(unproven(
            "the crossfade setting differs from its captured value",
        ));
    }
    let target = Target::snapshot(t, host, snap)?;
    let topology = read_at(t, host, &snap.coordinator)?;
    if !crate::topology::coordinator_at(&topology, host, &snap.coordinator)? {
        return Err(unproven(
            "the snapshot player no longer owns its control address",
        ));
    }
    if !snap.members.is_empty() {
        let expected: Vec<_> = snap
            .members
            .iter()
            .filter(|player| household.rooms.iter().any(|room| room.primary == **player))
            .collect();
        let mut current_household = HouseholdState::default();
        current_household.apply_topology(&topology);
        let current = super::member_rooms(&current_household, &snap.coordinator);
        if current.len() != expected.len()
            || !current.iter().all(|player| expected.contains(&player))
        {
            return Err(unproven(
                "the captured group changed before crossfade restoration",
            ));
        }
    }
    let current_group = topology
        .groups
        .iter()
        .find(|group| group.coordinator == snap.coordinator)
        .ok_or_else(|| unproven("the snapshot player no longer leads its group"))?;
    let mut members: Vec<_> = current_group
        .members
        .iter()
        .map(|member| member.uuid.clone())
        .collect();
    members.sort_by_key(|player| player.0.clone());
    if !target.confirmed(t, host, &snap.coordinator, &members)? {
        return Err(unproven("the source changed before crossfade restoration"));
    }
    let before = soap::get_crossfade_mode(t, host)?;
    if !target.confirmed(t, host, &snap.coordinator, &members)? {
        return Err(unproven(
            "the source or group changed during the crossfade read",
        ));
    }
    if before == enabled {
        return if soap::get_crossfade_mode(t, host)? == enabled {
            Ok(())
        } else {
            Err(unproven("the crossfade setting changed during restoration"))
        };
    }
    let op = RestoreOp::SetCrossfade(enabled);
    if !vet(&op).is_ok_and(|approved| approved == op) {
        return Err(unproven("crossfade restoration authorization changed"));
    }
    if !target.confirmed(t, host, &snap.coordinator, &members)?
        || soap::get_crossfade_mode(t, host)? != before
    {
        return Err(unproven(
            "source, group or crossfade changed before restoration",
        ));
    }
    let result = soap::set_crossfade_mode(t, host, enabled);
    if let Err(error) = &result
        && !matches!(error, ProtoError::Network { .. } | ProtoError::Malformed(_))
    {
        return result.map_err(CoreError::from);
    }
    let confirmed = soap::get_crossfade_mode(t, host).is_ok_and(|actual| actual == enabled)
        && target
            .confirmed(t, host, &snap.coordinator, &members)
            .unwrap_or(false)
        && soap::get_crossfade_mode(t, host).is_ok_and(|actual| actual == enabled);
    if confirmed {
        Ok(())
    } else {
        Err(result.err().map_or_else(
            || unproven("the crossfade setting was not confirmed after restoration"),
            CoreError::from,
        ))
    }
}
