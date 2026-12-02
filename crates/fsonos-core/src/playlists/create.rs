//! Create a native playlist from prepared tracks, without using the playing
//! queue as scratch space. Confirm the seeded item before ordered additions.

use super::additions::{appended_track, validate_tracks};
use super::{GroupProof, append_tracks, contents, invalid, list, validate_title};
use crate::favorites::Favorite;
use crate::{CoreError, HouseholdState, control};
use fsonos_proto::{ProtoError, Transport, queue};
use fsonos_types::PlayerId;

/// A newly created playlist whose complete requested order was confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedPlaylist {
    pub playlist: Favorite,
    pub revision: String,
    pub total: u32,
}

/// Create a new native saved playlist from 1–10 prepared track occurrences.
/// Repeated resources retain their exact order. Titles never select an
/// existing playlist for replacement, and the live queue is never changed.
///
/// The entire selection is validated before creating anything. The first
/// occurrence seeds CreateSavedQueue, then each remaining occurrence uses a
/// freshly confirmed saved-content revision. No creation or append is retried.
/// Any failure after creation reports the assigned id and confirmed progress;
/// callers must inspect that playlist rather than repeat the batch.
pub fn create_tracks<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    title: &str,
    tracks: &[Favorite],
) -> Result<CreatedPlaylist, CoreError> {
    let title = validate_title(title).map_err(invalid)?;
    let incoming = validate_tracks(tracks)?;
    let requested = u32::try_from(tracks.len()).expect("bounded native selection");
    let mut owners = households
        .iter()
        .filter(|house| house.player(coordinator).is_some());
    let house = owners
        .next()
        .ok_or_else(|| CoreError::UnknownPlayer(coordinator.0.clone()))?;
    if owners.next().is_some() {
        return Err(invalid(
            "the playlist target belongs to multiple households",
        ));
    }
    let mut groups = house
        .groups
        .iter()
        .filter(|group| group.coordinator == *coordinator);
    let group = groups
        .next()
        .ok_or_else(|| invalid("the playlist target no longer coordinates its group"))?;
    if groups.next().is_some() {
        return Err(invalid("the playlist target's group is ambiguous"));
    }
    let host = control::locate(households, coordinator)?.ip;
    let proof = GroupProof::read(transport, host, coordinator)?;
    let mut members = group.members.clone();
    members.sort_by(|left, right| left.0.cmp(&right.0));
    members.dedup();
    if members != proof.members {
        return Err(invalid("the playlist target's group membership changed"));
    }
    let before = list(transport, households, coordinator)?;
    proof.confirm(transport, host, coordinator)?;
    let first = &tracks[0];
    let reply = match queue::create_saved_queue(
        transport,
        host,
        title,
        first.uri.as_deref().expect("validated native resource"),
        &first.metadata,
    ) {
        Ok(reply) => reply,
        Err(error @ ProtoError::SoapFault { .. }) => return Err(error.into()),
        Err(error) => return Err(uncertain(None, 0, requested, error)),
    };
    let id = &reply.playlist_id;
    let failure = |confirmed, error: CoreError| uncertain(Some(id), confirmed, requested, error);
    if before.iter().any(|playlist| playlist.id == *id)
        || reply.added != 1
        || reply.total != 1
        || reply.update_id == 0
    {
        return Err(uncertain(
            Some(id),
            0,
            requested,
            "the acknowledgement did not identify a new single-track playlist",
        ));
    }
    proof
        .confirm(transport, host, coordinator)
        .map_err(|error| failure(0, error))?;
    let seeded = contents::complete(transport, households, coordinator, id, None)
        .map_err(|error| failure(0, error))?;
    if seeded.group != proof
        || seeded.playlist.title != title
        || seeded.total != 1
        || seeded.update_id != reply.update_id
        || seeded.items.len() != 1
        || !appended_track(&incoming[0], &seeded.items[0], id)
    {
        return Err(uncertain(
            Some(id),
            0,
            requested,
            "the new saved contents did not confirm the exact first occurrence",
        ));
    }
    let mut created = CreatedPlaylist {
        playlist: seeded.playlist,
        revision: seeded.revision,
        total: 1,
    };
    for track in &tracks[1..] {
        let appended = append_tracks(
            transport,
            households,
            coordinator,
            id,
            &created.revision,
            std::slice::from_ref(track),
        )
        .map_err(|error| failure(created.total, error))?;
        created = CreatedPlaylist {
            playlist: appended.playlist,
            revision: appended.revision,
            total: appended.total,
        };
    }
    Ok(created)
}

fn uncertain(
    id: Option<&str>,
    confirmed: u32,
    requested: u32,
    detail: impl std::fmt::Display,
) -> CoreError {
    let destination = id.map_or_else(
        || "an unconfirmed new playlist; inspect the original household's saved catalog".to_owned(),
        |id| format!("new playlist {id}; inspect its contents on the original household"),
    );
    CoreError::Uncertain(format!(
        "saved playlist creation stopped with {confirmed} of {requested} selected occurrences confirmed in {destination}: {detail}; \
         an unconfirmed write may also have applied; no creation or addition was replayed; do not repeat this batch"
    ))
}
