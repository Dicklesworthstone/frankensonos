//! A buffered stop is not permission to restart a queue the owner has left.

use std::collections::HashSet;

use fsonos_core::control::SourceDestination;
use fsonos_core::playback::PlayerPlayback;
use fsonos_proto::Transport;
use fsonos_proto::content::{BrowseFlag, BrowseSnapshot, QUEUE, browse, browse_snapshot};
use fsonos_proto::control as soap;
use fsonos_types::TransportState;

use super::{FeedError, QueueFeed, Speakers, host_of};
use crate::feed::recovery::Group;

pub(in crate::feed) enum Observation {
    Ordinary,
    Changed,
    Stopped(Box<StoppedQueue>),
}

/// The stopped selection that authorized refilling, before any appends.
pub(in crate::feed) struct StoppedQueue {
    group: Group,
    pub(in crate::feed) destination: SourceDestination,
    pub(in crate::feed) position: soap::PositionInfo,
    pub(in crate::feed) revision: u32,
}

pub(in crate::feed) enum Selection {
    Unchanged,
    GroupChanged,
    PlaybackChanged,
}

impl StoppedQueue {
    pub(in crate::feed) fn selection<T: Transport + ?Sized>(
        &self,
        at: &Speakers<'_, T>,
    ) -> Result<Selection, FeedError> {
        if Group::read(at)?.as_ref() != Some(&self.group) {
            return Ok(Selection::GroupChanged);
        }
        let host = host_of(at)?;
        let current = soap::get_position_info(at.transport, host)?;
        let unchanged = current.track == self.position.track
            && current.position_secs == self.position.position_secs
            && same_track(&current.uri, &self.position.uri)
            && SourceDestination::read(at.transport, host, at.coordinator)? == self.destination
            && stopped_without_error(at.transport, host)?;
        Ok(if unchanged {
            Selection::Unchanged
        } else {
            Selection::PlaybackChanged
        })
    }
}

/// Only the existing dry-queue/retry predicate adds observations. Evaluate it
/// on a provisional feed: neither failed reads nor stale notifications consume
/// the recovery cursor, record a play, or discard the owner's retained works.
pub(in crate::feed) fn observe<T: Transport + ?Sized>(
    feed: &QueueFeed,
    at: &Speakers<'_, T>,
    event: &PlayerPlayback,
) -> Result<Observation, FeedError> {
    // Ordinary pushed state must not clone the whole retained queue either.
    if event.transport != Some(TransportState::Stopped)
        || (feed.dry_end.is_none() && !feed.ran_dry(event))
    {
        return Ok(Observation::Ordinary);
    }
    let Some((end, _)) = feed.clone().dry(event) else {
        return Ok(Observation::Ordinary);
    };
    if feed.coordinator() != *at.coordinator {
        return Ok(Observation::Changed);
    }
    let host = host_of(at)?;
    let own_queue = format!("x-rincon-queue:{}#0", at.coordinator.0);
    // Playback caps use the supplied household snapshot. A newly joined
    // room must reach that snapshot before an automatic restart may sound.
    let Some(group) = Group::read(at)? else {
        return Ok(Observation::Changed);
    };
    if soap::get_media_info(at.transport, host)?.uri != own_queue
        || !stopped_without_error(at.transport, host)?
    {
        return Ok(Observation::Changed);
    }
    let destination = SourceDestination::read(at.transport, host, at.coordinator)?;
    let queue = browse_snapshot(at.transport, host, QUEUE)?;
    if !owned_end(feed, &queue, end) {
        return Ok(Observation::Changed);
    }
    let position = soap::get_position_info(at.transport, host)?;
    let current = position
        .track
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| queue.objects.get(index))
        .and_then(|object| object.res.as_ref());
    // Exhaustion resets the queue to its first item. A refused final Play
    // can leave its successor selected. A different stopped seek is the owner's.
    if (position.track != 1 && end.checked_add(1) != Some(position.track))
        || current.is_none_or(|resource| !same_track(&resource.uri, &position.uri))
        || event.queue_position != Some(position.track)
        || !event
            .track_uri
            .as_deref()
            .is_some_and(|uri| same_track(uri, &position.uri))
    {
        return Ok(Observation::Changed);
    }
    // A read can race a pause, seek, source switch or coordinator handoff.
    // Recheck around the observation; never send Play to obtain the evidence.
    if Group::read(at)?.as_ref() != Some(&group)
        || soap::get_media_info(at.transport, host)?.uri != own_queue
    {
        return Ok(Observation::Changed);
    }
    let revision = browse(at.transport, host, QUEUE, BrowseFlag::DirectChildren, 0, 1)?;
    if revision.update_id != queue.update_id
        || usize::try_from(revision.total_matches).ok() != Some(queue.objects.len())
        || revision.number_returned != 1
        || revision.objects.len() != 1
        || revision.objects.first() != queue.objects.first()
    {
        return Ok(Observation::Changed);
    }
    let after = soap::get_position_info(at.transport, host)?;
    if after.track != position.track
        || after.position_secs != position.position_secs
        || !same_track(&after.uri, &position.uri)
        || soap::get_media_info(at.transport, host)?.uri != own_queue
        || !stopped_without_error(at.transport, host)?
    {
        return Ok(Observation::Changed);
    }
    Ok(Observation::Stopped(Box::new(StoppedQueue {
        group,
        destination,
        position,
        revision: queue.update_id,
    })))
}

fn stopped_without_error<T: Transport + ?Sized>(
    transport: &T,
    host: std::net::IpAddr,
) -> Result<bool, FeedError> {
    let observed = soap::get_transport_info(transport, host)?;
    Ok(observed.state == TransportState::Stopped && observed.status != "ERROR_OCCURRED")
}

/// Preserve exact occurrences. Reassigning an old claim to an identical later
/// copy would let an owner edit silently become permission to restart playback.
fn owned_end(feed: &QueueFeed, queue: &BrowseSnapshot, end: u32) -> bool {
    if u32::try_from(queue.objects.len()).ok() != feed.left_at() {
        return false;
    }
    let mut positions = HashSet::new();
    for movement in feed
        .played
        .iter()
        .chain(&feed.queued)
        .flat_map(|work| &work.movements)
        .filter(|movement| movement.added && movement.position.is_some())
    {
        let position = movement.position.expect("filtered positioned movement");
        if !positions.insert(position) {
            return false;
        }
        let resource = position
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| queue.objects.get(index))
            .and_then(|object| object.res.as_ref());
        if resource.is_none_or(|resource| !same_track(&resource.uri, &movement.uri)) {
            return false;
        }
    }
    // After a refused Play, partial top-up events can lag behind additions.
    // Accept those only when every item beyond the original end is our own.
    positions.contains(&end)
        && queue.objects.iter().enumerate().all(|(index, _)| {
            u32::try_from(index + 1)
                .is_ok_and(|position| position <= end || positions.contains(&position))
        })
}

fn same_track(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    left == right || crate::feed::recovery::same_track(left, right)
}

#[cfg(test)]
mod tests;
