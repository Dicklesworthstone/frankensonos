//! Control actions on a player's AVTransport, RenderingControl, and
//! GroupRenderingControl services: transport, the renderer URI and queue,
//! grouping, volume and mute, and the reads that report playback state.
//!
//! Each function builds the action's arguments, sends it through
//! [`Transport`], and decodes the out-arguments. Group-wide actions
//! (transport, the URI and queue, group volume) must go to the group's
//! coordinator; room volume and mute go to the room's own player. Choosing
//! the right player is fsonos-core's job.

use crate::didl::{DidlObject, parse_didl};
use crate::soap::{
    self, AV_TRANSPORT, GROUP_RENDERING_CONTROL, RENDERING_CONTROL, Service, SoapResponse,
};
use crate::{ProtoError, Transport, xml};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;

fn call<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    service: &Service,
    action: &str,
    args: &[(&str, &str)],
) -> Result<SoapResponse, ProtoError> {
    soap::call(t, host, service, action, &soap::args_xml(args))
}

const INSTANCE: (&str, &str) = ("InstanceID", "0");
const MASTER: (&str, &str) = ("Channel", "Master");

// ---------------------------------------------------------------- transport

/// Start (or resume) playback of the current URI or queue.
pub fn play<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(t, host, &AV_TRANSPORT, "Play", &[INSTANCE, ("Speed", "1")]).map(drop)
}

pub fn pause<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(t, host, &AV_TRANSPORT, "Pause", &[INSTANCE]).map(drop)
}

pub fn stop<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(t, host, &AV_TRANSPORT, "Stop", &[INSTANCE]).map(drop)
}

pub fn next<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(t, host, &AV_TRANSPORT, "Next", &[INSTANCE]).map(drop)
}

pub fn previous<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(t, host, &AV_TRANSPORT, "Previous", &[INSTANCE]).map(drop)
}

/// Jump to queue position `track` (1-based).
pub fn seek_track<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    track: u32,
) -> Result<(), ProtoError> {
    let target = track.to_string();
    call(
        t,
        host,
        &AV_TRANSPORT,
        "Seek",
        &[INSTANCE, ("Unit", "TRACK_NR"), ("Target", &target)],
    )
    .map(drop)
}

/// Seek within the current track to `secs` from its start.
pub fn seek_position<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    secs: u32,
) -> Result<(), ProtoError> {
    let target = hms(secs);
    call(
        t,
        host,
        &AV_TRANSPORT,
        "Seek",
        &[INSTANCE, ("Unit", "REL_TIME"), ("Target", &target)],
    )
    .map(drop)
}

/// Point the renderer at `uri` with its DIDL-Lite `metadata` (may be empty).
pub fn set_av_transport_uri<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    uri: &str,
    metadata: &str,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "SetAVTransportURI",
        &[
            INSTANCE,
            ("CurrentURI", uri),
            ("CurrentURIMetaData", metadata),
        ],
    )
    .map(drop)
}

/// Force deterministic queue order. The DJ relies on the queue advancing in
/// insertion order; an owner may have left shuffle or repeat enabled.
pub fn set_normal_play_mode<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "SetPlayMode",
        &[INSTANCE, ("NewPlayMode", "NORMAL")],
    )
    .map(drop)
}

/// The coordinator's crossfade setting. A missing or malformed response is
/// unknown, never an implicit off. Members can report their own stale setting.
/// See the [device-derived AVTransport schema](https://sonos.svrooij.io/services/av-transport.html#getcrossfademode).
pub fn get_crossfade_mode<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<bool, ProtoError> {
    let response = call(t, host, &AV_TRANSPORT, "GetCrossfadeMode", &[INSTANCE])?;
    boolean_arg(&response, "CrossfadeMode")
}

/// Set crossfade without selecting a source, changing queue order or starting
/// playback. The caller resolves the coordinator and confirms the result.
pub fn set_crossfade_mode<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    enabled: bool,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "SetCrossfadeMode",
        &[INSTANCE, ("CrossfadeMode", if enabled { "1" } else { "0" })],
    )
    .map(drop)
}

/// Make the player render the queue of the group `coordinator` leads.
pub fn play_from_queue<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    coordinator: &PlayerId,
) -> Result<(), ProtoError> {
    set_av_transport_uri(t, host, &format!("x-rincon-queue:{}#0", coordinator.0), "")
}

/// Append `uri` (with its DIDL metadata) to the queue of the coordinator at
/// `host`, or insert it after the current track when `as_next`. Returns the
/// queue position of the first track added.
pub fn add_uri_to_queue<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    uri: &str,
    metadata: &str,
    as_next: bool,
) -> Result<u32, ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "AddURIToQueue",
        &[
            INSTANCE,
            ("EnqueuedURI", uri),
            ("EnqueuedURIMetaData", metadata),
            ("DesiredFirstTrackNumberEnqueued", "0"),
            ("EnqueueAsNext", if as_next { "1" } else { "0" }),
        ],
    )?
    .require_u32("FirstTrackNumberEnqueued")
}

pub fn remove_all_tracks_from_queue<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "RemoveAllTracksFromQueue",
        &[INSTANCE],
    )
    .map(drop)
}

/// Save the coordinator's current queue as a new native Sonos playlist.
/// `ObjectID` is deliberately empty: this operation never requests an
/// overwrite. The returned `AssignedObjectID` identifies the new `SQ:` entry.
/// A missing reply must not cause the caller to send this write again.
/// See the [device-derived AVTransport schema](https://github.com/svrooij/sonos-api-docs/blob/main/docs/services/av-transport.md#savequeue).
pub fn save_queue<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    title: &str,
) -> Result<String, ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "SaveQueue",
        &[INSTANCE, ("Title", title), ("ObjectID", "")],
    )?
    .require("AssignedObjectID")
    .map(str::to_string)
}

/// What an enqueue added: the queue position of its first track, and how
/// many tracks (an album or playlist adds its tracks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enqueued {
    pub first: u32,
    pub count: u32,
}

/// Add `uri` (with its DIDL metadata) to the queue of the coordinator at
/// `host` at position `at` (1-based; 0 appends). `as_next` marks it to play
/// next, which players honour only while shuffling: `at` is what places it.
pub fn enqueue_uri<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    uri: &str,
    metadata: &str,
    at: u32,
    as_next: bool,
) -> Result<Enqueued, ProtoError> {
    let at = at.to_string();
    let r = call(
        t,
        host,
        &AV_TRANSPORT,
        "AddURIToQueue",
        &[
            INSTANCE,
            ("EnqueuedURI", uri),
            ("EnqueuedURIMetaData", metadata),
            ("DesiredFirstTrackNumberEnqueued", &at),
            ("EnqueueAsNext", if as_next { "1" } else { "0" }),
        ],
    )?;
    Ok(Enqueued {
        first: r.require_u32("FirstTrackNumberEnqueued")?,
        count: r.require_u32("NumTracksAdded")?,
    })
}

/// Remove `count` tracks from position `first` (1-based) of the queue of
/// the coordinator at `host`. `update_id` is the queue's as last read (a
/// browse of `Q:0`), so a player whose queue changed since refuses.
pub fn remove_track_range_from_queue<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    update_id: u32,
    first: u32,
    count: u32,
) -> Result<(), ProtoError> {
    let (update_id, first, count) = (update_id.to_string(), first.to_string(), count.to_string());
    call(
        t,
        host,
        &AV_TRANSPORT,
        "RemoveTrackRangeFromQueue",
        &[
            INSTANCE,
            ("UpdateID", &update_id),
            ("StartingIndex", &first),
            ("NumberOfTracks", &count),
        ],
    )
    .map(drop)
}

// ---------------------------------------------------------------- grouping

/// Join the player at `host` to the group `coordinator` leads.
pub fn join_group<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    coordinator: &PlayerId,
) -> Result<(), ProtoError> {
    set_av_transport_uri(t, host, &format!("x-rincon:{}", coordinator.0), "")
}

/// How a player answered [`leave_group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// It said it left.
    Done,
    /// It answered UPnP 402, as real players do while leaving anyway:
    /// confirm against the topology.
    Unconfirmed,
}

/// Take the player at `host`, whose id is `own`, out of its group into a
/// group of its own: it joins itself (`x-rincon:<own>`). A group *member*
/// answers that with UPnP 402 and leaves anyway (docs/PROTOCOL.md §6,
/// verified on S1 and S2): [`Leaving::Unconfirmed`]. A *coordinator* that
/// leads other rooms answers 402 and stays grouped (verified on S1 and S2,
/// 2026-10-14): it leaves with [`delegate_group`] instead.
/// `BecomeCoordinatorOfStandaloneGroup` is refused (1023) on current
/// firmware.
pub fn leave_group<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    own: &PlayerId,
) -> Result<Leaving, ProtoError> {
    match set_av_transport_uri(t, host, &format!("x-rincon:{}", own.0), "") {
        Ok(()) => Ok(Leaving::Done),
        Err(ProtoError::SoapFault { code: 402, .. }) => Ok(Leaving::Unconfirmed),
        Err(e) => Err(e),
    }
}

/// Hand the group the coordinator at `host` leads to its member `heir`,
/// the coordinator then in a group of its own (`RejoinGroup` 0): how a
/// coordinator that leads other rooms leaves its group, the music playing on
/// with `heir` (docs/PROTOCOL.md §6, verified on S1 and S2). A grouping
/// verb can answer success and do nothing: confirm on the topology.
pub fn delegate_group<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    heir: &PlayerId,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "DelegateGroupCoordinationTo",
        &[INSTANCE, ("NewCoordinator", &heir.0), ("RejoinGroup", "0")],
    )
    .map(drop)
}

/// Transfer a group's live transport and queue to its member `heir` while
/// retaining the former coordinator in that group (`RejoinGroup` 1).
/// Callers must verify the resulting membership and playback; an ambiguous
/// reply does not authorize repeating the handoff. This variant is covered
/// by the simulator, separately from the hardware-verified leave above.
pub fn delegate_group_and_rejoin<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    heir: &PlayerId,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &AV_TRANSPORT,
        "DelegateGroupCoordinationTo",
        &[INSTANCE, ("NewCoordinator", &heir.0), ("RejoinGroup", "1")],
    )
    .map(drop)
}

// ---------------------------------------------------------------- volume

pub fn get_volume<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<u8, ProtoError> {
    let r = call(
        t,
        host,
        &RENDERING_CONTROL,
        "GetVolume",
        &[INSTANCE, MASTER],
    )?;
    volume_arg(&r, "CurrentVolume")
}

pub fn set_volume<T: Transport + ?Sized>(t: &T, host: IpAddr, level: u8) -> Result<(), ProtoError> {
    let level = level.min(100).to_string();
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetVolume",
        &[INSTANCE, MASTER, ("DesiredVolume", &level)],
    )
    .map(drop)
}

/// Change the room volume by `delta`; returns the new volume (the player
/// clamps it to 0–100).
pub fn set_relative_volume<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    delta: i32,
) -> Result<u8, ProtoError> {
    let adjustment = delta.to_string();
    let r = call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetRelativeVolume",
        &[INSTANCE, MASTER, ("Adjustment", &adjustment)],
    )?;
    volume_arg(&r, "NewVolume")
}

pub fn get_mute<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<bool, ProtoError> {
    let r = call(t, host, &RENDERING_CONTROL, "GetMute", &[INSTANCE, MASTER])?;
    boolean_arg(&r, "CurrentMute")
}

pub fn set_mute<T: Transport + ?Sized>(t: &T, host: IpAddr, mute: bool) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetMute",
        &[
            INSTANCE,
            MASTER,
            ("DesiredMute", if mute { "1" } else { "0" }),
        ],
    )
    .map(drop)
}

// ---------------------------------------------------------------- tone

/// Bass and treble run from -10 to 10 (0 is flat).
pub const TONE_RANGE: std::ops::RangeInclusive<i8> = -10..=10;

/// The bass of the player at `host`.
pub fn get_bass<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<i8, ProtoError> {
    let r = call(t, host, &RENDERING_CONTROL, "GetBass", &[INSTANCE])?;
    tone_arg(&r, "CurrentBass")
}

/// Set the bass of the player at `host` (clamped to [`TONE_RANGE`]).
pub fn set_bass<T: Transport + ?Sized>(t: &T, host: IpAddr, level: i8) -> Result<(), ProtoError> {
    let level = level.clamp(-10, 10).to_string();
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetBass",
        &[INSTANCE, ("DesiredBass", &level)],
    )
    .map(drop)
}

/// The treble of the player at `host`.
pub fn get_treble<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<i8, ProtoError> {
    let r = call(t, host, &RENDERING_CONTROL, "GetTreble", &[INSTANCE])?;
    tone_arg(&r, "CurrentTreble")
}

/// Set the treble of the player at `host` (clamped to [`TONE_RANGE`]).
pub fn set_treble<T: Transport + ?Sized>(t: &T, host: IpAddr, level: i8) -> Result<(), ProtoError> {
    let level = level.clamp(-10, 10).to_string();
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetTreble",
        &[INSTANCE, ("DesiredTreble", &level)],
    )
    .map(drop)
}

/// Whether loudness compensation is on at `host`.
pub fn get_loudness<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<bool, ProtoError> {
    let r = call(
        t,
        host,
        &RENDERING_CONTROL,
        "GetLoudness",
        &[INSTANCE, MASTER],
    )?;
    boolean_arg(&r, "CurrentLoudness")
}

/// Turn loudness compensation on or off at `host`.
pub fn set_loudness<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    on: bool,
) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "SetLoudness",
        &[
            INSTANCE,
            MASTER,
            ("DesiredLoudness", if on { "1" } else { "0" }),
        ],
    )
    .map(drop)
}

fn tone_arg(r: &SoapResponse, name: &str) -> Result<i8, ProtoError> {
    let raw = r.require(name)?.trim();
    raw.parse::<i8>()
        .ok()
        .filter(|v| TONE_RANGE.contains(v))
        .ok_or_else(|| ProtoError::Malformed(format!("{name} out of range: {raw}")))
}

fn boolean_arg(r: &SoapResponse, name: &str) -> Result<bool, ProtoError> {
    let value = r.require(name)?.trim();
    xml::boolean(value)
        .ok_or_else(|| ProtoError::Malformed(format!("{name} is not a boolean: {value:?}")))
}

/// The group volume, as the coordinator at `host` reports it.
pub fn get_group_volume<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<u8, ProtoError> {
    let r = call(
        t,
        host,
        &GROUP_RENDERING_CONTROL,
        "GetGroupVolume",
        &[INSTANCE],
    )?;
    volume_arg(&r, "CurrentVolume")
}

/// Whether the group is muted, as the coordinator at `host` reports it.
/// A missing or malformed reply remains unknown instead of becoming false.
pub fn get_group_mute<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<bool, ProtoError> {
    let r = call(
        t,
        host,
        &GROUP_RENDERING_CONTROL,
        "GetGroupMute",
        &[INSTANCE],
    )?;
    boolean_arg(&r, "CurrentMute")
}

/// Set the group volume on the coordinator at `host`. Members keep their
/// relative balance: the player snapshots their ratios first.
pub fn set_group_volume<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    level: u8,
) -> Result<(), ProtoError> {
    snapshot_group_volume(t, host)?;
    set_group_volume_from_snapshot(t, host, level)
}

/// Record the members' relative levels before a group volume change.
/// This does not change their audible volume.
pub fn snapshot_group_volume<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<(), ProtoError> {
    call(
        t,
        host,
        &GROUP_RENDERING_CONTROL,
        "SnapshotGroupVolume",
        &[INSTANCE],
    )
    .map(drop)
}

/// Apply an absolute group level after [`snapshot_group_volume`]. Keeping
/// these steps separate lets callers recheck the coordinator before the write.
pub fn set_group_volume_from_snapshot<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    level: u8,
) -> Result<(), ProtoError> {
    let level = level.min(100).to_string();
    call(
        t,
        host,
        &GROUP_RENDERING_CONTROL,
        "SetGroupVolume",
        &[INSTANCE, ("DesiredVolume", &level)],
    )
    .map(drop)
}

/// Change the group volume by `delta`; returns the new group volume.
pub fn set_relative_group_volume<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    delta: i32,
) -> Result<u8, ProtoError> {
    snapshot_group_volume(t, host)?;
    set_relative_group_volume_from_snapshot(t, host, delta)
}

/// Apply a relative group change after [`snapshot_group_volume`], without
/// repeating the snapshot or the volume mutation.
pub fn set_relative_group_volume_from_snapshot<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    delta: i32,
) -> Result<u8, ProtoError> {
    let adjustment = delta.to_string();
    let r = call(
        t,
        host,
        &GROUP_RENDERING_CONTROL,
        "SetRelativeGroupVolume",
        &[INSTANCE, ("Adjustment", &adjustment)],
    )?;
    volume_arg(&r, "NewVolume")
}

fn volume_arg(r: &SoapResponse, name: &str) -> Result<u8, ProtoError> {
    let v = r.require_u32(name)?;
    u8::try_from(v.min(100)).map_err(|_| ProtoError::Malformed(format!("{name} out of range: {v}")))
}

/// How a [`ramp_to_volume`] gets to its target. The player picks the speed;
/// RampToVolume takes no duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RampType {
    /// Linear from the current volume (the sleep-timer fade).
    SleepTimer,
    /// Drops to 0, pauses, then ramps up (the alarm fade-in).
    Alarm,
    /// Drops to 0, then ramps up quickly.
    Autoplay,
}

impl RampType {
    fn as_str(self) -> &'static str {
        match self {
            Self::SleepTimer => "SLEEP_TIMER_RAMP_TYPE",
            Self::Alarm => "ALARM_RAMP_TYPE",
            Self::Autoplay => "AUTOPLAY_RAMP_TYPE",
        }
    }
}

/// Let the player fade itself to `level`; returns the ramp time in seconds
/// it reports. Cancel a ramp by sending [`set_volume`].
pub fn ramp_to_volume<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    ramp: RampType,
    level: u8,
) -> Result<u32, ProtoError> {
    let level = level.min(100).to_string();
    call(
        t,
        host,
        &RENDERING_CONTROL,
        "RampToVolume",
        &[
            INSTANCE,
            MASTER,
            ("RampType", ramp.as_str()),
            ("DesiredVolume", &level),
            ("ResetVolumeAfter", "0"),
            ("ProgramURI", ""),
        ],
    )?
    .require_u32("RampTime")
}

// ---------------------------------------------------------------- reads

/// `GetTransportInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportInfo {
    pub state: TransportState,
    /// Trimmed `CurrentTransportStatus` (`OK`, `ERROR_OCCURRED`, or an unknown
    /// wire value). Empty when the renderer omits or clears its status.
    pub status: String,
}

pub fn get_transport_info<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<TransportInfo, ProtoError> {
    let r = call(t, host, &AV_TRANSPORT, "GetTransportInfo", &[INSTANCE])?;
    Ok(TransportInfo {
        state: transport_state(r.require("CurrentTransportState")?),
        status: r
            .get("CurrentTransportStatus")
            .unwrap_or("")
            .trim()
            .to_string(),
    })
}

/// Map a UPnP `TransportState` value.
#[must_use]
pub fn transport_state(value: &str) -> TransportState {
    match value.trim() {
        "PLAYING" => TransportState::Playing,
        "PAUSED_PLAYBACK" => TransportState::Paused,
        "STOPPED" => TransportState::Stopped,
        "TRANSITIONING" => TransportState::Transitioning,
        _ => TransportState::Unknown,
    }
}

/// `GetPositionInfo`: what the renderer is on and how far in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionInfo {
    /// Queue position (1-based); 0 when not playing from the queue.
    pub track: u32,
    pub duration_secs: Option<u32>,
    pub position_secs: Option<u32>,
    pub uri: String,
    /// The current track's DIDL-Lite metadata, when the player reports any.
    pub metadata: Option<DidlObject>,
}

pub fn get_position_info<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<PositionInfo, ProtoError> {
    get_position_info_with_metadata(t, host).map(|(position, _)| position)
}

/// Read the position and its original native TrackMetaData in one response.
/// Catalog authoring must retain service extensions outside the parsed model;
/// ordinary playback observers can keep using [`get_position_info`]. Empty or
/// unsupported metadata is returned as an empty string. TrackURI must be
/// present, even when explicitly empty; an incomplete reply is not an observed
/// absence of music. Missing legacy counters remain zero, but malformed supplied
/// counters cannot authorize a queue or playback decision.
pub fn get_position_info_with_metadata<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<(PositionInfo, String), ProtoError> {
    let r = call(t, host, &AV_TRANSPORT, "GetPositionInfo", &[INSTANCE])?;
    let raw_metadata = r
        .get("TrackMetaData")
        .map(str::trim)
        .filter(|value| !matches!(*value, "" | "NOT_IMPLEMENTED"))
        .unwrap_or("");
    let metadata = if raw_metadata.is_empty() {
        None
    } else {
        parse_didl(raw_metadata)?.into_iter().next()
    };
    Ok((
        PositionInfo {
            track: r.get("Track").map_or(Ok(0), |_| r.require_u32("Track"))?,
            duration_secs: r.get("TrackDuration").and_then(parse_hms),
            position_secs: r.get("RelTime").and_then(parse_hms),
            uri: r.require("TrackURI")?.to_string(),
            metadata,
        },
        raw_metadata.to_owned(),
    ))
}

/// `GetMediaInfo`: the source the renderer is set to (a queue, a stream, a
/// group join).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    pub tracks: u32,
    pub uri: String,
    pub uri_metadata: String,
}

/// Read the selected source without treating an omitted CurrentURI as an empty
/// source. Older replies may omit NrTracks; a supplied count must be valid.
pub fn get_media_info<T: Transport + ?Sized>(t: &T, host: IpAddr) -> Result<MediaInfo, ProtoError> {
    let r = call(t, host, &AV_TRANSPORT, "GetMediaInfo", &[INSTANCE])?;
    Ok(MediaInfo {
        tracks: r
            .get("NrTracks")
            .map_or(Ok(0), |_| r.require_u32("NrTracks"))?,
        uri: r.require("CurrentURI")?.to_string(),
        uri_metadata: r.get("CurrentURIMetaData").unwrap_or("").to_string(),
    })
}

/// `ConfigureSleepTimer`: the group pauses once `after` seconds have
/// passed (at most a day); `None` cancels the timer. The player keeps it
/// on its own, whatever happens to us.
pub fn configure_sleep_timer<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
    after: Option<u32>,
) -> Result<(), ProtoError> {
    let duration = after.map_or_else(String::new, |secs| {
        let secs = secs.min(86_399);
        format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    });
    call(
        t,
        host,
        &AV_TRANSPORT,
        "ConfigureSleepTimer",
        &[INSTANCE, ("NewSleepTimerDuration", &duration)],
    )
    .map(drop)
}

/// A native sleep timer observation. The generation, when supplied, changes
/// when the player replaces, clears or expires its timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepTimerInfo {
    pub remaining_secs: Option<u32>,
    pub generation: Option<u32>,
}

/// Read the timer and its optional generation together. Only an explicitly
/// empty duration means no timer; missing or malformed evidence is an error.
pub fn get_sleep_timer_info<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<SleepTimerInfo, ProtoError> {
    let r = call(
        t,
        host,
        &AV_TRANSPORT,
        "GetRemainingSleepTimerDuration",
        &[INSTANCE],
    )?;
    let duration = r.require("RemainingSleepTimerDuration")?.trim();
    let remaining_secs = if duration.is_empty() {
        None
    } else {
        Some(parse_hms(duration).ok_or_else(|| {
            ProtoError::Malformed(
                "the remaining sleep timer duration is unavailable or invalid".into(),
            )
        })?)
    };
    let generation = r
        .get("CurrentSleepTimerGeneration")
        .filter(|value| !value.trim().is_empty() && value.trim() != "NOT_IMPLEMENTED")
        .map(|_| r.require_u32("CurrentSleepTimerGeneration"))
        .transpose()?;
    Ok(SleepTimerInfo {
        remaining_secs,
        generation,
    })
}

/// `GetRemainingSleepTimerDuration`: seconds left, `None` for an explicitly
/// empty timer. Unavailable or malformed duration evidence remains an error.
pub fn get_remaining_sleep_timer<T: Transport + ?Sized>(
    t: &T,
    host: IpAddr,
) -> Result<Option<u32>, ProtoError> {
    Ok(get_sleep_timer_info(t, host)?.remaining_secs)
}

/// Parse an `H:MM:SS` (or `HH:MM:SS`, optionally with a fraction) duration.
/// `NOT_IMPLEMENTED` and empty values are `None`.
#[must_use]
pub fn parse_hms(value: &str) -> Option<u32> {
    let mut parts = value.trim().split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let s = match s.split_once('.') {
        Some((seconds, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            seconds
        }
        Some(_) => return None,
        None => s,
    };
    let (h, m, s): (u32, u32, u32) = (h.parse().ok()?, m.parse().ok()?, s.parse().ok()?);
    if m >= 60 || s >= 60 {
        return None;
    }
    h.checked_mul(3600)?.checked_add(m * 60)?.checked_add(s)
}

fn hms(secs: u32) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Records each request and answers with a canned `<Action>Response`.
    struct Canned {
        sent: RefCell<Vec<(String, String, String)>>,
        out_args: String,
    }

    impl Canned {
        fn new(out_args: &str) -> Self {
            Self {
                sent: RefCell::new(Vec::new()),
                out_args: out_args.to_string(),
            }
        }

        fn last(&self) -> (String, String, String) {
            self.sent.borrow().last().cloned().expect("a request")
        }
    }

    impl Transport for Canned {
        fn soap_post(
            &self,
            _host: IpAddr,
            control_path: &str,
            soap_action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            self.sent
                .borrow_mut()
                .push((control_path.into(), soap_action.into(), body.into()));
            let action = soap_action
                .trim_matches('"')
                .rsplit('#')
                .next()
                .unwrap_or_default()
                .to_string();
            Ok(format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
                 <u:{action}Response xmlns:u=\"urn:x\">{}</u:{action}Response></s:Body></s:Envelope>",
                self.out_args
            ))
        }
    }

    fn host() -> IpAddr {
        "192.0.2.10".parse().unwrap()
    }

    #[test]
    fn normal_play_mode_uses_avtransport_instance_zero() {
        let t = Canned::new("");
        set_normal_play_mode(&t, host()).unwrap();
        let (path, action, body) = t.last();
        assert_eq!(path, "/MediaRenderer/AVTransport/Control");
        assert!(action.ends_with("#SetPlayMode\""), "{action}");
        assert!(body.contains("<InstanceID>0</InstanceID>"), "{body}");
        assert!(body.contains("<NewPlayMode>NORMAL</NewPlayMode>"), "{body}");
    }

    #[test]
    fn crossfade_reads_require_a_known_boolean_and_use_avtransport() {
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("yes", true),
            ("0", false),
            ("false", false),
            ("no", false),
        ] {
            let t = Canned::new(&format!("<CrossfadeMode> {value} </CrossfadeMode>"));
            assert_eq!(get_crossfade_mode(&t, host()).unwrap(), expected);
            let (path, action, body) = t.last();
            assert_eq!(path, AV_TRANSPORT.control_path);
            assert!(action.ends_with("#GetCrossfadeMode\""));
            assert!(body.contains("<InstanceID>0</InstanceID>"));
            assert!(!body.contains("<Channel>"));
            assert_eq!(t.sent.borrow().len(), 1);
        }
        for body in [
            "",
            "<CrossfadeMode/>",
            "<CrossfadeMode>2</CrossfadeMode>",
            "<CrossfadeMode>NOT_IMPLEMENTED</CrossfadeMode>",
        ] {
            assert!(matches!(
                get_crossfade_mode(&Canned::new(body), host()),
                Err(ProtoError::Malformed(_))
            ));
        }
    }

    #[test]
    fn crossfade_writes_are_one_setting_without_queue_or_playback_commands() {
        for enabled in [false, true] {
            let t = Canned::new("");
            set_crossfade_mode(&t, host(), enabled).unwrap();
            let (path, action, body) = t.last();
            assert_eq!(path, AV_TRANSPORT.control_path);
            assert!(action.ends_with("#SetCrossfadeMode\""));
            assert!(body.contains("<InstanceID>0</InstanceID>"));
            assert!(body.contains(&format!(
                "<CrossfadeMode>{}</CrossfadeMode>",
                u8::from(enabled)
            )));
            assert!(!body.contains("<Channel>"));
            assert_eq!(t.sent.borrow().len(), 1);
        }
    }

    #[test]
    fn saving_a_queue_creates_a_playlist_and_requires_its_assigned_identity() {
        let t = Canned::new("<AssignedObjectID>SQ:8</AssignedObjectID>");
        assert_eq!(save_queue(&t, host(), "Evening & Friends").unwrap(), "SQ:8");
        let (path, action, body) = t.last();
        assert_eq!(path, "/MediaRenderer/AVTransport/Control");
        assert!(action.ends_with("#SaveQueue\""), "{action}");
        assert!(body.contains("<InstanceID>0</InstanceID>"), "{body}");
        assert!(
            body.contains("<Title>Evening &amp; Friends</Title>"),
            "{body}"
        );
        assert!(body.contains("<ObjectID></ObjectID>"), "{body}");
        assert_eq!(t.sent.borrow().len(), 1);
        assert!(matches!(
            save_queue(&Canned::new(""), host(), "Evening"),
            Err(ProtoError::Malformed(_))
        ));
    }

    #[test]
    fn tone_levels_are_read_in_range_and_set_clamped() {
        assert_eq!(
            get_bass(&Canned::new("<CurrentBass>-3</CurrentBass>"), host()).unwrap(),
            -3
        );
        let wild = get_treble(&Canned::new("<CurrentTreble>42</CurrentTreble>"), host());
        assert!(matches!(wild, Err(ProtoError::Malformed(_))), "{wild:?}");
        let off = Canned::new("<CurrentLoudness>0</CurrentLoudness>");
        assert!(!get_loudness(&off, host()).unwrap());
        assert!(
            off.last().2.contains("<Channel>Master</Channel>"),
            "{:?}",
            off.last()
        );

        let t = Canned::new("");
        set_bass(&t, host(), 99).unwrap();
        let (path, action, body) = t.last();
        assert_eq!(path, "/MediaRenderer/RenderingControl/Control");
        assert!(action.ends_with("#SetBass\""), "{action}");
        assert!(body.contains("<DesiredBass>10</DesiredBass>"), "{body}");
        set_loudness(&t, host(), true).unwrap();
        assert!(
            t.last().2.contains("<DesiredLoudness>1</DesiredLoudness>"),
            "{:?}",
            t.last()
        );
    }

    #[test]
    fn a_loudness_read_requires_a_known_boolean() {
        for (body, expected) in [
            ("<CurrentLoudness>1</CurrentLoudness>", true),
            ("<CurrentLoudness>true</CurrentLoudness>", true),
            ("<CurrentLoudness>yes</CurrentLoudness>", true),
            ("<CurrentLoudness>0</CurrentLoudness>", false),
            ("<CurrentLoudness>false</CurrentLoudness>", false),
            ("<CurrentLoudness>no</CurrentLoudness>", false),
        ] {
            assert_eq!(get_loudness(&Canned::new(body), host()).unwrap(), expected);
        }
        for body in [
            "<CurrentLoudness></CurrentLoudness>",
            "<CurrentLoudness>2</CurrentLoudness>",
            "<CurrentLoudness>unknown</CurrentLoudness>",
        ] {
            assert!(matches!(
                get_loudness(&Canned::new(body), host()),
                Err(ProtoError::Malformed(_))
            ));
        }
    }

    #[test]
    fn an_enqueue_says_where_and_how_many_and_a_range_comes_off() {
        let t = Canned::new(
            "<FirstTrackNumberEnqueued>4</FirstTrackNumberEnqueued><NumTracksAdded>12</NumTracksAdded>\
             <NewQueueLength>15</NewQueueLength>",
        );
        let added = enqueue_uri(&t, host(), "x-rincon-cpcontainer:abc", "", 4, true).unwrap();
        assert_eq!(
            added,
            Enqueued {
                first: 4,
                count: 12
            }
        );
        let body = t.last().2;
        assert!(
            body.contains(
                "<DesiredFirstTrackNumberEnqueued>4</DesiredFirstTrackNumberEnqueued>\
                 <EnqueueAsNext>1</EnqueueAsNext>"
            ),
            "{body}"
        );
        let t = Canned::new("<NewUpdateID>9</NewUpdateID>");
        remove_track_range_from_queue(&t, host(), 8, 4, 12).unwrap();
        let (_, action, body) = t.last();
        assert!(action.ends_with("#RemoveTrackRangeFromQueue\""), "{action}");
        assert!(
            body.contains(
                "<UpdateID>8</UpdateID><StartingIndex>4</StartingIndex>\
                 <NumberOfTracks>12</NumberOfTracks>"
            ),
            "{body}"
        );
    }

    #[test]
    fn a_shared_transport_forwards_every_call() {
        struct Volume17;
        impl Transport for Volume17 {
            fn soap_post(
                &self,
                _host: IpAddr,
                control_path: &str,
                _soap_action: &str,
                _body: &str,
            ) -> Result<String, ProtoError> {
                assert_eq!(control_path, "/MediaRenderer/RenderingControl/Control");
                Ok(
                    "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
                    <u:GetVolumeResponse xmlns:u=\"urn:x\"><CurrentVolume>17</CurrentVolume>\
                    </u:GetVolumeResponse></s:Body></s:Envelope>"
                        .into(),
                )
            }
        }
        let t = std::sync::Arc::new(Volume17);
        assert_eq!(get_volume(&t, host()).unwrap(), 17);
        assert!(matches!(
            Transport::http_get(&t, "http://192.0.2.10:1400/x"),
            Err(ProtoError::NotWired("http_get"))
        ));
    }

    #[test]
    fn transport_actions_target_av_transport() {
        let t = Canned::new("");
        play(&t, host()).unwrap();
        let (path, action, body) = t.last();
        assert_eq!(path, "/MediaRenderer/AVTransport/Control");
        assert_eq!(
            action,
            "\"urn:schemas-upnp-org:service:AVTransport:1#Play\""
        );
        assert!(body.contains("<InstanceID>0</InstanceID><Speed>1</Speed>"));
        for (f, name) in [
            (pause::<Canned> as fn(&Canned, IpAddr) -> _, "Pause"),
            (stop::<Canned>, "Stop"),
            (next::<Canned>, "Next"),
            (previous::<Canned>, "Previous"),
        ] {
            f(&t, host()).unwrap();
            assert!(t.last().1.ends_with(&format!("#{name}\"")), "{name}");
        }
    }

    #[test]
    fn sleep_timer_set_cancel_and_read() {
        let t = Canned::new("");
        configure_sleep_timer(&t, host(), Some(45 * 60 + 5)).unwrap();
        let (_, action, body) = t.last();
        assert!(action.ends_with("#ConfigureSleepTimer\""), "{action}");
        assert!(
            body.contains("<NewSleepTimerDuration>00:45:05</NewSleepTimerDuration>"),
            "{body}"
        );
        configure_sleep_timer(&t, host(), Some(3 * 86_400)).unwrap();
        assert!(t.last().2.contains(">23:59:59<"), "capped at a day");
        configure_sleep_timer(&t, host(), None).unwrap();
        assert!(
            t.last()
                .2
                .contains("<NewSleepTimerDuration></NewSleepTimerDuration>")
        );

        let t = Canned::new(
            "<RemainingSleepTimerDuration>0:14:58</RemainingSleepTimerDuration>\
             <CurrentSleepTimerGeneration>3</CurrentSleepTimerGeneration>",
        );
        assert_eq!(get_remaining_sleep_timer(&t, host()).unwrap(), Some(898));
        assert_eq!(
            get_sleep_timer_info(&t, host()).unwrap(),
            SleepTimerInfo {
                remaining_secs: Some(898),
                generation: Some(3),
            }
        );
        let t = Canned::new(
            "<RemainingSleepTimerDuration></RemainingSleepTimerDuration>\
             <CurrentSleepTimerGeneration>4</CurrentSleepTimerGeneration>",
        );
        assert_eq!(get_remaining_sleep_timer(&t, host()).unwrap(), None);
    }

    #[test]
    fn unreadable_sleep_timer_evidence_is_not_a_cancelled_timer() {
        for args in [
            "",
            "<RemainingSleepTimerDuration>NOT_IMPLEMENTED</RemainingSleepTimerDuration>",
            "<RemainingSleepTimerDuration>invalid</RemainingSleepTimerDuration>",
            "<RemainingSleepTimerDuration>4294967295:00:00</RemainingSleepTimerDuration>",
            "<RemainingSleepTimerDuration>00:00:00.invalid</RemainingSleepTimerDuration>",
            "<RemainingSleepTimerDuration></RemainingSleepTimerDuration>\
             <CurrentSleepTimerGeneration>invalid</CurrentSleepTimerGeneration>",
        ] {
            assert!(
                matches!(
                    get_sleep_timer_info(&Canned::new(args), host()),
                    Err(ProtoError::Malformed(_))
                ),
                "{args}"
            );
        }
        let zero =
            Canned::new("<RemainingSleepTimerDuration>00:00:00.000</RemainingSleepTimerDuration>");
        assert_eq!(
            get_sleep_timer_info(&zero, host()).unwrap(),
            SleepTimerInfo {
                remaining_secs: Some(0),
                generation: None,
            }
        );
    }

    #[test]
    fn grouping_uses_rincon_uris() {
        let t = Canned::new("");
        let coord = PlayerId("RINCON_000E58A0000001400".into());
        join_group(&t, host(), &coord).unwrap();
        assert!(
            t.last()
                .2
                .contains("<CurrentURI>x-rincon:RINCON_000E58A0000001400</CurrentURI>")
        );
        play_from_queue(&t, host(), &coord).unwrap();
        assert!(
            t.last()
                .2
                .contains("x-rincon-queue:RINCON_000E58A0000001400#0")
        );
        // Leaving is joining itself.
        let own = PlayerId("RINCON_000E58A0000002400".into());
        assert_eq!(leave_group(&t, host(), &own).unwrap(), Leaving::Done);
        let (_, action, body) = t.last();
        assert!(action.ends_with("#SetAVTransportURI\""), "{action}");
        assert!(body.contains("<CurrentURI>x-rincon:RINCON_000E58A0000002400</CurrentURI>"));
    }

    /// Answers every call with one UPnP fault.
    struct Refuses(u16);

    impl Transport for Refuses {
        fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
            Err(ProtoError::SoapFault {
                code: self.0,
                reason: "refused".into(),
            })
        }
    }

    #[test]
    fn leaving_takes_the_players_402_as_unconfirmed() {
        let own = PlayerId("RINCON_000E58A0000002400".into());
        assert_eq!(
            leave_group(&Refuses(402), host(), &own).unwrap(),
            Leaving::Unconfirmed
        );
        let other = leave_group(&Refuses(800), host(), &own).unwrap_err();
        assert!(
            matches!(other, ProtoError::SoapFault { code: 800, .. }),
            "{other}"
        );
    }

    #[test]
    fn uri_metadata_is_escaped() {
        let t = Canned::new("");
        set_av_transport_uri(&t, host(), "x-sonos-spotify:a?b=1&c=2", "<DIDL-Lite/>").unwrap();
        let body = t.last().2;
        assert!(body.contains("x-sonos-spotify:a?b=1&amp;c=2"));
        assert!(body.contains("<CurrentURIMetaData>&lt;DIDL-Lite/&gt;</CurrentURIMetaData>"));
    }

    #[test]
    fn queue_add_reports_first_track() {
        let t = Canned::new(
            "<FirstTrackNumberEnqueued>7</FirstTrackNumberEnqueued><NumTracksAdded>1</NumTracksAdded>",
        );
        assert_eq!(
            add_uri_to_queue(&t, host(), "x-file:a", "", true).unwrap(),
            7
        );
        assert!(t.last().2.contains("<EnqueueAsNext>1</EnqueueAsNext>"));
    }

    #[test]
    fn volume_reads_and_writes() {
        let t = Canned::new("<CurrentVolume>23</CurrentVolume>");
        assert_eq!(get_volume(&t, host()).unwrap(), 23);
        let (path, _, body) = t.last();
        assert_eq!(path, "/MediaRenderer/RenderingControl/Control");
        assert!(body.contains("<Channel>Master</Channel>"));
        set_volume(&t, host(), 140).unwrap();
        assert!(
            t.last().2.contains("<DesiredVolume>100</DesiredVolume>"),
            "clamped"
        );

        let t = Canned::new("<NewVolume>18</NewVolume>");
        assert_eq!(set_relative_volume(&t, host(), -5).unwrap(), 18);
        assert!(t.last().2.contains("<Adjustment>-5</Adjustment>"));
    }

    #[test]
    fn group_volume_snapshots_first() {
        let t = Canned::new("<NewVolume>30</NewVolume>");
        assert_eq!(set_relative_group_volume(&t, host(), 4).unwrap(), 30);
        let sent = t.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].1.ends_with("#SnapshotGroupVolume\""));
        assert_eq!(sent[1].0, "/MediaRenderer/GroupRenderingControl/Control");
        assert!(sent[1].1.ends_with("#SetRelativeGroupVolume\""));
        drop(sent);

        let t = Canned::new("");
        set_group_volume(&t, host(), 130).unwrap();
        let sent = t.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].1.ends_with("#SnapshotGroupVolume\""));
        assert!(sent[1].1.ends_with("#SetGroupVolume\""));
        assert!(sent[1].2.contains("<DesiredVolume>100</DesiredVolume>"));
    }

    #[test]
    fn ramp_to_volume_names_the_ramp_type() {
        let t = Canned::new("<RampTime>12</RampTime>");
        assert_eq!(
            ramp_to_volume(&t, host(), RampType::SleepTimer, 20).unwrap(),
            12
        );
        let body = t.last().2;
        assert!(body.contains(
            "<RampType>SLEEP_TIMER_RAMP_TYPE</RampType><DesiredVolume>20</DesiredVolume>"
        ));
        assert!(body.contains("<ResetVolumeAfter>0</ResetVolumeAfter><ProgramURI></ProgramURI>"));
    }

    #[test]
    fn mute_round_trip() {
        let t = Canned::new("<CurrentMute>1</CurrentMute>");
        assert!(get_mute(&t, host()).unwrap());
        set_mute(&t, host(), false).unwrap();
        assert!(t.last().2.contains("<DesiredMute>0</DesiredMute>"));
    }

    #[test]
    fn mute_readback_preserves_boolean_forms_when_restored() {
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("yes", true),
            ("0", false),
            ("false", false),
            ("no", false),
        ] {
            let t = Canned::new(&format!("<CurrentMute> \n{value}\t </CurrentMute>"));
            let observed = get_mute(&t, host()).unwrap();
            assert_eq!(observed, expected, "{value}");
            set_mute(&t, host(), observed).unwrap();
            let desired = if expected { "1" } else { "0" };
            let requests = t.sent.borrow();
            assert_eq!(requests.len(), 2);
            assert!(requests[0].1.ends_with("#GetMute\""));
            assert!(requests[1].1.ends_with("#SetMute\""));
            assert!(
                requests[1]
                    .2
                    .contains(&format!("<DesiredMute>{desired}</DesiredMute>"))
            );
            assert!(requests.iter().all(|request| {
                request
                    .2
                    .contains("<InstanceID>0</InstanceID><Channel>Master</Channel>")
            }));
        }
    }

    #[test]
    fn malformed_mute_readback_is_never_reported_as_unmuted() {
        for value in ["", " ", "2", "-1", "unknown", "NOT_IMPLEMENTED"] {
            let t = Canned::new(&format!("<CurrentMute>{value}</CurrentMute>"));
            assert!(matches!(
                get_mute(&t, host()),
                Err(ProtoError::Malformed(detail)) if detail.contains("CurrentMute")
            ));
            assert_eq!(t.sent.borrow().len(), 1);
        }
        assert!(matches!(
            get_mute(&Canned::new(""), host()),
            Err(ProtoError::Malformed(detail)) if detail.contains("CurrentMute")
        ));
    }

    #[test]
    fn group_mute_readback_uses_the_group_service_and_boolean_forms() {
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("yes", true),
            ("0", false),
            ("false", false),
            ("no", false),
        ] {
            let t = Canned::new(&format!("<CurrentMute> \n{value}\t </CurrentMute>"));
            assert_eq!(get_group_mute(&t, host()).unwrap(), expected, "{value}");
            let (path, action, body) = t.last();
            assert_eq!(path, "/MediaRenderer/GroupRenderingControl/Control");
            assert_eq!(
                action,
                "\"urn:schemas-upnp-org:service:GroupRenderingControl:1#GetGroupMute\""
            );
            assert!(body.contains("<InstanceID>0</InstanceID>"));
            assert!(!body.contains("<Channel>"));
            assert_eq!(t.sent.borrow().len(), 1);
        }
    }

    #[test]
    fn unreadable_group_mute_never_becomes_unmuted() {
        for value in ["", " ", "2", "-1", "unknown", "NOT_IMPLEMENTED"] {
            let t = Canned::new(&format!("<CurrentMute>{value}</CurrentMute>"));
            assert!(matches!(
                get_group_mute(&t, host()),
                Err(ProtoError::Malformed(detail)) if detail.contains("CurrentMute")
            ));
        }
        assert!(matches!(
            get_group_mute(&Canned::new(""), host()),
            Err(ProtoError::Malformed(detail)) if detail.contains("CurrentMute")
        ));
        assert!(matches!(
            get_group_mute(&Refuses(701), host()),
            Err(ProtoError::SoapFault { code: 701, .. })
        ));
    }

    #[test]
    fn transport_info_maps_states() {
        let t = Canned::new(
            "<CurrentTransportState>PAUSED_PLAYBACK</CurrentTransportState>\
             <CurrentTransportStatus>OK</CurrentTransportStatus><CurrentSpeed>1</CurrentSpeed>",
        );
        let info = get_transport_info(&t, host()).unwrap();
        assert_eq!(info.state, TransportState::Paused);
        assert_eq!(info.status, "OK");
        assert_eq!(transport_state("PLAYING"), TransportState::Playing);
        assert_eq!(transport_state("WHAT"), TransportState::Unknown);
    }

    #[test]
    fn transport_info_preserves_reported_status_without_inventing_success() {
        for (body, expected) in [
            ("<CurrentTransportState>STOPPED</CurrentTransportState>", ""),
            (
                concat!(
                    "<CurrentTransportState>STOPPED</CurrentTransportState>",
                    "<CurrentTransportStatus></CurrentTransportStatus>"
                ),
                "",
            ),
            (
                concat!(
                    "<CurrentTransportState>STOPPED</CurrentTransportState>",
                    "<CurrentTransportStatus> \n\t </CurrentTransportStatus>"
                ),
                "",
            ),
            (
                concat!(
                    "<CurrentTransportState>STOPPED</CurrentTransportState>",
                    "<CurrentTransportStatus> ERROR_OCCURRED \n</CurrentTransportStatus>"
                ),
                "ERROR_OCCURRED",
            ),
            (
                concat!(
                    "<CurrentTransportState>STOPPED</CurrentTransportState>",
                    "<CurrentTransportStatus> vendor-specific: waiting </CurrentTransportStatus>"
                ),
                "vendor-specific: waiting",
            ),
            (
                concat!(
                    "<CurrentTransportState>STOPPED</CurrentTransportState>",
                    "<CurrentTransportStatus> error_occurred </CurrentTransportStatus>"
                ),
                "error_occurred",
            ),
        ] {
            let t = Canned::new(body);
            let info = get_transport_info(&t, host()).unwrap();
            assert_eq!(info.state, TransportState::Stopped);
            assert_eq!(info.status, expected);
        }
    }

    #[test]
    fn position_info_parses_times_and_metadata() {
        let t = Canned::new(
            "<Track>3</Track><TrackDuration>0:04:05</TrackDuration>\
             <TrackMetaData>&lt;DIDL-Lite xmlns:dc=&quot;http://purl.org/dc/elements/1.1/&quot; \
             xmlns:upnp=&quot;urn:schemas-upnp-org:metadata-1-0/upnp/&quot; \
             xmlns=&quot;urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/&quot;&gt;&lt;item id=&quot;-1&quot; \
             parentID=&quot;-1&quot; restricted=&quot;true&quot;&gt;&lt;dc:title&gt;Aria&lt;/dc:title&gt;\
             &lt;dc:creator&gt;J. S. Bach&lt;/dc:creator&gt;&lt;upnp:class&gt;object.item.audioItem.musicTrack\
             &lt;/upnp:class&gt;&lt;/item&gt;&lt;/DIDL-Lite&gt;</TrackMetaData>\
             <TrackURI>x-sonos-spotify:spotify%3atrack%3aabc</TrackURI><RelTime>0:01:02</RelTime>",
        );
        let p = get_position_info(&t, host()).unwrap();
        assert_eq!(p.track, 3);
        assert_eq!(p.duration_secs, Some(245));
        assert_eq!(p.position_secs, Some(62));
        let m = p.metadata.expect("metadata");
        assert_eq!(m.title, "Aria");
        assert_eq!(m.creator.as_deref(), Some("J. S. Bach"));

        let t = Canned::new(
            "<Track>0</Track><TrackDuration>NOT_IMPLEMENTED</TrackDuration>\
             <TrackMetaData>NOT_IMPLEMENTED</TrackMetaData><TrackURI></TrackURI><RelTime>NOT_IMPLEMENTED</RelTime>",
        );
        let p = get_position_info(&t, host()).unwrap();
        assert_eq!(
            (p.duration_secs, p.position_secs, p.metadata),
            (None, None, None)
        );
    }

    #[test]
    fn missing_playback_uri_arguments_are_not_empty_sources() {
        for args in ["", "<NrTracks>0</NrTracks><CurrentURIMetaData/>"] {
            assert!(matches!(
                get_media_info(&Canned::new(args), host()),
                Err(ProtoError::Malformed(reason)) if reason.contains("CurrentURI")
            ));
        }
        for args in ["", "<Track>0</Track><TrackMetaData/>"] {
            assert!(matches!(
                get_position_info(&Canned::new(args), host()),
                Err(ProtoError::Malformed(reason)) if reason.contains("TrackURI")
            ));
            assert!(matches!(
                get_position_info_with_metadata(&Canned::new(args), host()),
                Err(ProtoError::Malformed(reason)) if reason.contains("TrackURI")
            ));
        }
    }

    #[test]
    fn malformed_supplied_playback_counters_are_not_zero() {
        for value in ["", " ", "-1", "4294967296", "NOT_IMPLEMENTED", "invalid"] {
            let media = Canned::new(&format!(
                "<NrTracks>{value}</NrTracks><CurrentURI>synthetic:station</CurrentURI>"
            ));
            assert!(matches!(
                get_media_info(&media, host()),
                Err(ProtoError::Malformed(reason)) if reason.contains("NrTracks")
            ));
            let position = Canned::new(&format!(
                "<Track>{value}</Track><TrackURI>synthetic:track</TrackURI>"
            ));
            assert!(matches!(
                get_position_info(&position, host()),
                Err(ProtoError::Malformed(reason)) if reason.contains("Track")
            ));
        }
    }

    #[test]
    fn explicit_empty_sources_and_optional_legacy_fields_remain_readable() {
        for args in [
            "<CurrentURI/>",
            "<NrTracks>0</NrTracks><CurrentURI></CurrentURI><CurrentURIMetaData/>",
        ] {
            let media = get_media_info(&Canned::new(args), host()).unwrap();
            assert_eq!(media.tracks, 0);
            assert!(media.uri.is_empty());
            assert!(media.uri_metadata.is_empty());
        }
        for args in [
            "<TrackURI/>",
            "<Track>0</Track><TrackURI></TrackURI><TrackMetaData/>",
            "<Track>0</Track><TrackURI/><TrackDuration>NOT_IMPLEMENTED</TrackDuration>\
             <RelTime>NOT_IMPLEMENTED</RelTime><TrackMetaData>NOT_IMPLEMENTED</TrackMetaData>",
        ] {
            let (position, metadata) =
                get_position_info_with_metadata(&Canned::new(args), host()).unwrap();
            assert_eq!(position.track, 0);
            assert!(position.uri.is_empty());
            assert_eq!(
                (position.duration_secs, position.position_secs),
                (None, None)
            );
            assert!(position.metadata.is_none());
            assert!(metadata.is_empty());
        }
        let media = get_media_info(
            &Canned::new("<CurrentURI>synthetic:station</CurrentURI>"),
            host(),
        )
        .unwrap();
        assert_eq!((media.tracks, media.uri.as_str()), (0, "synthetic:station"));
        let position = get_position_info(
            &Canned::new("<TrackURI>synthetic:track</TrackURI><RelTime>0:00:07</RelTime>"),
            host(),
        )
        .unwrap();
        assert_eq!(position.track, 0);
        assert_eq!(position.uri, "synthetic:track");
        assert_eq!(position.position_secs, Some(7));
    }

    #[test]
    fn hms_round_trip() {
        assert_eq!(parse_hms("1:02:03"), Some(3723));
        assert_eq!(parse_hms("00:00:07.250"), Some(7));
        assert_eq!(parse_hms("0:61:00"), None);
        assert_eq!(parse_hms("NOT_IMPLEMENTED"), None);
        assert_eq!(parse_hms("1193046:28:15"), Some(u32::MAX));
        assert_eq!(parse_hms("1193046:28:16"), None);
        assert_eq!(parse_hms("4294967295:00:00"), None);
        assert_eq!(parse_hms("00:00:07."), None);
        assert_eq!(parse_hms("00:00:07.250.1"), None);
        assert_eq!(hms(3723), "1:02:03");
        let t = Canned::new("");
        seek_position(&t, host(), 75).unwrap();
        assert!(
            t.last()
                .2
                .contains("<Unit>REL_TIME</Unit><Target>0:01:15</Target>")
        );
        seek_track(&t, host(), 4).unwrap();
        assert!(
            t.last()
                .2
                .contains("<Unit>TRACK_NR</Unit><Target>4</Target>")
        );
    }
}
