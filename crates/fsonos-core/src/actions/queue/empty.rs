//! Undo a first playback replacement on a stopped, empty native queue.

use super::proof::Proof;
use super::{Original, PendingQueueUndo, QueueUndo, later, replacement, unavailable};
use crate::control::queue_removal::{Snapshot, remove_checked};
use crate::snapshot::{Aspect, RestoreReport, SnapshotSource, ZoneSnapshot};
use crate::{CoreError, HouseholdState};
use fsonos_proto::control as soap;
use fsonos_proto::play_mode::set_play_mode;
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::TransportState;
use std::time::Instant;

fn empty_revision(snapshot: &ZoneSnapshot) -> Option<u32> {
    match snapshot.source {
        SnapshotSource::Queue {
            track: 0,
            position_secs: 0,
            update_id,
        } if snapshot.transport_state == TransportState::Stopped
            && snapshot.play_mode.is_some() =>
        {
            Some(update_id)
        }
        _ => None,
    }
}

pub(super) fn capture<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    mut snapshot: ZoneSnapshot,
    at: i64,
) -> Result<PendingQueueUndo, CoreError> {
    let before = Proof::read_empty(t, households, &snapshot, at)?;
    let revision = if matches!(snapshot.source, SnapshotSource::Nothing)
        && snapshot.transport_state == TransportState::Stopped
    {
        // A generic no-source snapshot has no queue-mode bookmark. The
        // independent before/receipt proof binds the inactive queue's mode.
        snapshot.play_mode = before.playback.mode;
        before.revision
    } else {
        empty_revision(&snapshot)
            .ok_or_else(|| unavailable("the original queue is not known to be stopped and empty"))?
    };
    let boot_seq = before
        .binding
        .boot()
        .ok_or_else(|| unavailable("the empty queue has no boot identity"))?;
    let mut levels = snapshot.levels.clone();
    levels.sort_by(|a, b| a.player.0.cmp(&b.player.0));
    if before.revision != revision
        || before.binding.household != snapshot.household
        || !before.uris.is_empty()
        || !before.playback.metadata.is_empty()
        || before.playback.position.unwrap_or(0) != 0
        || before.playback.state != TransportState::Stopped
        || before.playback.mode != snapshot.play_mode
        || snapshot
            .crossfade
            .is_some_and(|enabled| before.playback.crossfade != Some(enabled))
        || levels != before.levels
    {
        return Err(unavailable("the empty queue changed during capture"));
    }
    Ok(PendingQueueUndo {
        snapshot,
        backup: Original::Empty {
            empty_revision: revision,
            boot_seq,
        },
        before,
        expected: None,
        observed: Instant::now(),
    })
}

pub(super) fn validate(saved: &QueueUndo, revision: u32, boot: u32) -> Result<(), CoreError> {
    let original = match saved.version {
        5 => empty_revision(&saved.snapshot) == Some(revision),
        6 => {
            matches!(saved.snapshot.source, SnapshotSource::Nothing)
                && saved.snapshot.transport_state == TransportState::Stopped
                && saved.snapshot.play_mode.is_some()
        }
        _ => false,
    };
    if !original
        || saved.scene.is_some()
        || saved.after.revision == 0
        || saved.after.revision == revision
        || saved.after.binding.coordinator != saved.snapshot.coordinator
        || saved.after.binding.household != saved.snapshot.household
        || saved.after.binding.boot() != Some(boot)
        || saved.after.playback.mode.is_none()
        || !replacement::valid_result(&saved.after)
    {
        return Err(unavailable("inconsistent empty queue replacement receipt"));
    }
    Ok(())
}

/// After an ambiguous reply, continue only if the subsequent ownership read
/// proves the exact state change. An explicit refusal never reaches that read.
fn observable(write: Result<(), ProtoError>) -> Result<(), CoreError> {
    match write {
        Ok(()) | Err(ProtoError::Network { .. } | ProtoError::Malformed(_)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn restore<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    saved: &QueueUndo,
    at: i64,
) -> Result<RestoreReport, CoreError> {
    let started = Instant::now();
    let now = || later(at, started);
    let coordinator = saved.coordinator();
    let original_mode = saved
        .snapshot
        .play_mode
        .ok_or_else(|| unavailable("missing original queue mode"))?;
    let host = saved.after.binding.host(coordinator)?;
    saved.after.confirm(t, households, now())?;
    observable(soap::stop(t, host))?;

    // Stop can reset or retain the playing clock. Every other field (including
    // the group, revision and selected occurrence) must remain ours.
    let (stopped, _) = Proof::read(t, households, coordinator, true, now())?;
    let elapsed = u32::try_from(stopped.at.saturating_sub(saved.after.at)).unwrap_or(0);
    let mut expected = saved.after.clone();
    if stopped.playback.position != Some(0)
        && !expected.playback.time_matches(&stopped.playback, elapsed)
    {
        return Err(unavailable(
            "the playback clock changed while stopping queue undo",
        ));
    }
    expected.at = stopped.at;
    expected.playback.position = stopped.playback.position;
    expected.playback.state = TransportState::Stopped;
    // Old receipts did not record crossfade. Preserve the just-observed
    // setting as execution ownership without inventing a value to restore.
    if expected.playback.crossfade.is_none() {
        expected.playback.crossfade = stopped.playback.crossfade;
    }
    if stopped != expected {
        return Err(unavailable(
            "the stopped queue does not match the replacement",
        ));
    }
    if expected.playback.mode != Some(original_mode) {
        expected.confirm(t, households, now())?;
        observable(set_play_mode(t, host, original_mode))?;
        expected.playback.mode = Some(original_mode);
    }
    if let Some(enabled) = saved.snapshot.crossfade
        && expected.playback.crossfade != Some(enabled)
    {
        expected.confirm(t, households, now())?;
        observable(soap::set_crossfade_mode(t, host, enabled))?;
        expected.playback.crossfade = Some(enabled);
    }
    let count = u32::try_from(expected.uris.len()).map_err(unavailable)?;
    let before = Snapshot {
        revision: expected.revision,
        uris: expected.uris.clone(),
    };
    let removed = remove_checked(t, host, coordinator, &before, 1, count, || {
        expected
            .confirm(t, households, now())
            .map(drop)
            .map_err(|error| ProtoError::Malformed(error.to_string()))
    })
    .map_err(CoreError::from)?;
    let (empty, _) = Proof::read(t, households, coordinator, true, now())?;
    if empty.revision != removed.revision
        || !empty.uris.is_empty()
        || empty.binding != expected.binding
        || empty.levels != expected.levels
        || empty.playback.state != TransportState::Stopped
        || empty.playback.source != expected.playback.source
        || empty.playback.metadata != expected.playback.metadata
        || empty.playback.mode != Some(original_mode)
        || expected
            .playback
            .crossfade
            .is_some_and(|enabled| empty.playback.crossfade != Some(enabled))
        || empty.playback.position.unwrap_or(0) != 0
    {
        return Err(unavailable("the original empty queue was not confirmed"));
    }
    let restored = if matches!(saved.snapshot.source, SnapshotSource::Nothing) {
        // No URI or bookmark was captured. As in the ordinary snapshot
        // restore, the contract for a previously unloaded room is silence.
        vec![Aspect::Group, Aspect::Transport]
    } else {
        vec![
            Aspect::Group,
            Aspect::Source,
            Aspect::Position,
            Aspect::Transport,
        ]
    };
    Ok(RestoreReport {
        restored,
        skipped: Vec::new(),
    })
}
