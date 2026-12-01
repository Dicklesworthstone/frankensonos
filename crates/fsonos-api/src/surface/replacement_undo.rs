//! A successful queue replacement is undoable only with a bounded original
//! backup and the native operation's exact receipt. Unproved attempts remain
//! action-history barriers rather than reference-only playback snapshots.

use std::collections::HashSet;

use fsonos_core::HouseholdState;
use fsonos_core::actions::{self, PendingQueueUndo, QueueUndo};
use fsonos_core::control::QueueReplacement;
use fsonos_core::favorites::FavoriteKind;
use fsonos_core::snapshot::ZoneSnapshot;
use fsonos_proto::didl::SpotifyContainer;
use fsonos_types::PlayerId;

use super::Surface;
use crate::plan::Command;

pub(super) fn replaces(command: &Command) -> bool {
    match command {
        Command::Play { source_uri, .. } => SpotifyContainer::of(source_uri).is_some(),
        Command::PlayTracks { .. }
        | Command::PlaySelection { .. }
        | Command::PlayNativeSelection { .. } => true,
        Command::PlayFavorite { favorite, .. } => favorite.kind == FavoriteKind::Container,
        _ => false,
    }
}

pub(super) fn capture(
    surface: &Surface,
    households: &[HouseholdState],
    command: &Command,
) -> Option<PendingQueueUndo> {
    surface.log.as_ref()?;
    if !replaces(command) {
        return None;
    }
    actions::capture_queue_replacement_undo(
        &*surface.transport,
        households,
        command.addressed()?,
        surface.now(),
    )
    .ok()
}

pub(super) fn confirm(
    surface: &Surface,
    households: &[HouseholdState],
    pending: Option<PendingQueueUndo>,
    caps: &[(PlayerId, u8)],
) -> Option<PendingQueueUndo> {
    let pending = pending?.volume_caps(caps).ok()?;
    pending
        .confirm(&*surface.transport, households, surface.now())
        .ok()?;
    Some(pending)
}

pub(super) fn finish(
    surface: &Surface,
    households: &[HouseholdState],
    pending: Option<PendingQueueUndo>,
    receipt: Option<&QueueReplacement>,
) -> Option<QueueUndo> {
    actions::finish_queue_replacement(
        &*surface.transport,
        households,
        pending?,
        receipt?,
        surface.now(),
    )
    .ok()
}

pub(super) fn attach(
    before: Option<String>,
    households: &[HouseholdState],
    commands: &[Command],
    queues: &[QueueUndo],
    snapshots: &[ZoneSnapshot],
) -> Option<String> {
    let replacements: Vec<_> = commands
        .iter()
        .filter(|command| replaces(command))
        .collect();
    if replacements.is_empty() {
        return before;
    }
    // Each replacement proof owns exactly one whole group between its
    // capture and its readback. A sibling command touching that group
    // can change the baseline before capture or the result after readback.
    let backed: HashSet<_> = queues.iter().map(QueueUndo::coordinator).collect();
    let mut covered = HashSet::new();
    let complete = replacements.len() == queues.len()
        && backed.len() == queues.len()
        && replacements
            .iter()
            .all(|command| command.addressed().is_some_and(|id| backed.contains(id)))
        && commands
            .iter()
            .flat_map(|command| super::affected(households, command))
            .all(|id| {
                if backed.contains(&id) {
                    covered.insert(id)
                } else {
                    snapshots.iter().any(|snapshot| snapshot.coordinator == id)
                }
            });
    if !complete {
        let label = match commands {
            [Command::PlayTracks { selection, .. }] => selection.kind.source_label(),
            [Command::PlaySelection { .. }] => "selected tracks",
            [Command::PlayNativeSelection { .. }] => "selected native tracks",
            _ => "source",
        };
        return Some(actions::before_state_not_undoable(&format!(
            "{label} queue replacement"
        )));
    }
    actions::with_queue_undo(before, queues)
}
