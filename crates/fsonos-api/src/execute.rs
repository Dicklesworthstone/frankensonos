//! Carrying out a planned [`Command`] on the speakers through the core's
//! control orchestration, and saying what happened.
//!
//! Planning (see [`crate::plan`]) already chose the player each command
//! addresses; this is the one place a surface turns a command into SOAP
//! actions, so the CLI, the HTTP API and the MCP tools report alike.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::grouping;
use fsonos_core::moving::{self, MoveMethod};
use fsonos_core::{CoreError, HouseholdState, control, resolve_room};
use fsonos_proto::Transport;
use fsonos_proto::didl::{SpotifyBare, SpotifyContainer};
use fsonos_types::PlayerId;
use serde::{Deserialize, Serialize};

use crate::failure::{ErrorCode, Failure, NoteCode};
use crate::guard::{Guard, Note};
use crate::plan::{Command, DjAction, TransportAction, VolumeScope};
use crate::request::VolumeChange;
use crate::source::validate_playable_source;

mod batch;
pub use batch::{ControlBatchDto, ControlErrorDto, ControlResultDto, ControlTargetDto};

/// The result of a command, for every surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutcomeDto {
    /// What was done, or why nothing needed doing, in a sentence.
    pub done: String,
    /// Whether anything was sent to a speaker.
    pub changed: bool,
    /// The resulting volume, for volume commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u8>,
    /// How the request was carried out, e.g. a volume clamped by the house
    /// policy (`VOLUME_CLAMPED`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    /// Per-target results when one request dispatches multiple commands.
    /// Single-target responses and older daemons omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<ControlBatchDto>,
}

impl OutcomeDto {
    fn sent(done: String) -> Self {
        Self {
            done,
            changed: true,
            volume: None,
            notes: Vec::new(),
            batch: None,
        }
    }
}

/// Native confirmation retained only inside one command. Public responses do
/// not expose renderer metadata; the surface uses this proof for durable undo.
pub(crate) struct Executed {
    pub outcome: OutcomeDto,
    pub replacement: Option<control::QueueReplacement>,
}

impl From<OutcomeDto> for Executed {
    fn from(outcome: OutcomeDto) -> Self {
        Self {
            outcome,
            replacement: None,
        }
    }
}

/// [`execute`] under the house policy: bound `command` by `guard` (a capped
/// caller's volume may be lowered), carry it out, and attach the notes. The
/// caller authorizes the tool with [`Guard::authorize`] before planning.
pub fn execute_guarded<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    guard: &Guard<'_>,
    command: Command,
) -> Result<OutcomeDto, Failure> {
    let (command, mut notes) = guard.bound(transport, households, command)?;
    let mut outcome = execute(transport, households, &command)?;
    // The guard's notes first, then the command's own (a party's skipped
    // rooms, say).
    notes.append(&mut outcome.notes);
    outcome.notes = notes;
    Ok(outcome)
}

/// Carry out `command` against `households` over `transport`.
///
/// `spotify:track:` URIs render with the household's learned Spotify
/// parameters ([`ErrorCode::RenderParamsMissing`] when its favorites and current
/// playback have no usable template); `spotify:album:` and `spotify:playlist:` URIs
/// replace the group's queue with the album or playlist and play it from the
/// top; `spotify:episode:` renders on the account id alone (only `?sid=` is
/// sent). Other renderer URIs play as given, without DIDL metadata. The DJ
/// answer and unresolved bare artist/show sources return
/// [`ErrorCode::NotImplemented`] (see [`crate::source`]). The surface resolves
/// artist requests to [`Command::PlayTracks`] before invoking this renderer.
pub fn execute<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    command: &Command,
) -> Result<OutcomeDto, Failure> {
    execute_command(transport, households, command, false).map(|executed| executed.outcome)
}

pub(crate) fn execute_with_receipt<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    command: &Command,
) -> Result<Executed, Failure> {
    execute_command(transport, households, command, true)
}

fn execute_command<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    command: &Command,
    receipt: bool,
) -> Result<Executed, Failure> {
    match command {
        Command::Play {
            coordinator,
            source_uri,
            title,
            ..
        } => {
            let replacement = play(
                transport,
                households,
                coordinator,
                source_uri,
                title.as_deref(),
                receipt,
            )?;
            let room = &control::locate(households, coordinator)?.room_name;
            Ok(Executed {
                outcome: OutcomeDto::sent(format!("playing {source_uri} in {room}'s group")),
                replacement,
            })
        }
        Command::PlayTracks {
            coordinator,
            source_uri,
            selection,
            destination,
            ..
        } => play_tracks(
            transport,
            households,
            coordinator,
            source_uri,
            selection,
            destination,
            receipt,
        ),
        Command::PlaySelection {
            coordinator,
            tracks,
            destination,
        } => {
            let replacement = replace_tracks(
                transport,
                households,
                coordinator,
                tracks,
                destination,
                receipt,
            )?;
            let room = &control::locate(households, coordinator)?.room_name;
            Ok(Executed {
                outcome: OutcomeDto::sent(format!(
                    "playing {} selected tracks in {room}'s group in the supplied order (replaced the queue)",
                    tracks.len()
                )),
                replacement,
            })
        }
        Command::PlayNativeSelection {
            coordinator,
            selection,
            destination,
        } => {
            // Snapshot and policy reads may outlast another controller's edit.
            // Recheck the native selection immediately before staged insertion.
            selection.confirm(transport, households, coordinator)?;
            let replacement = control::play_native_tracks_bound_with_receipt(
                transport,
                households,
                coordinator,
                selection.tracks(),
                destination,
            )?;
            let room = &control::locate(households, coordinator)?.room_name;
            Ok(Executed {
                outcome: OutcomeDto::sent(format!(
                    "playing {} selected native tracks in {room}'s group in the supplied order (replaced the queue)",
                    selection.tracks().len()
                )),
                replacement: receipt.then_some(replacement),
            })
        }
        Command::PlayFavorite {
            coordinator,
            favorite,
            ..
        } => play_favorite(transport, households, coordinator, favorite, receipt),
        _ => execute_other(transport, households, command).map(Executed::from),
    }
}

/// Commands that retain the queue need no replacement receipt.
fn execute_other<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    command: &Command,
) -> Result<OutcomeDto, Failure> {
    let room = |id: &PlayerId| {
        control::locate(households, id).map_or_else(|_| id.0.clone(), |p| p.room_name.clone())
    };
    Ok(match command {
        Command::TvInput {
            coordinator,
            prepared,
        } => {
            prepared.select(transport, households, coordinator)?;
            OutcomeDto::sent(format!("TV input selected in {}", room(coordinator)))
        }
        Command::PlayLineIn {
            coordinator,
            prepared,
        } => {
            fsonos_core::audio_inputs::play_prepared(transport, households, coordinator, prepared)?;
            OutcomeDto::sent(format!(
                "playing {}'s line-in in {}'s group",
                prepared.source.room,
                room(coordinator)
            ))
        }
        Command::Transport {
            coordinator,
            action,
            ..
        } => {
            let verb = run_transport(transport, households, coordinator, *action)
                .map_err(|f| refused(*action, f, &room(coordinator)))?;
            OutcomeDto::sent(format!("{verb} {}'s group", room(coordinator)))
        }
        Command::Volume {
            target,
            scope,
            change,
            ..
        } => {
            let level = run_volume(transport, households, target, *scope, *change)?;
            let whose = match scope {
                VolumeScope::Room => room(target),
                VolumeScope::Group => format!("{}'s group", room(target)),
            };
            OutcomeDto {
                volume: Some(level),
                ..OutcomeDto::sent(format!("{whose} volume is {level}"))
            }
        }
        Command::Mute { target, mute } => {
            control::set_mute(transport, households, target, *mute)?;
            let state = if *mute { "muted" } else { "unmuted" };
            OutcomeDto::sent(format!("{} is {state}", room(target)))
        }
        Command::Join {
            member,
            coordinator,
        } => {
            control::join(transport, households, member, coordinator)?;
            OutcomeDto::sent(format!(
                "{} joined {}'s group",
                room(member),
                room(coordinator)
            ))
        }
        Command::Leave { member } => {
            control::leave(transport, households, member)?;
            OutcomeDto::sent(format!("{} plays on its own", room(member)))
        }
        Command::Move { from, to, copy } => move_music(transport, households, from, to, *copy)?,
        Command::Party { member, lead } => party(transport, households, member, lead.as_ref())?,
        Command::Dj { .. } | Command::DjSteer { .. } => return Err(no_dj(command)),
        Command::Nothing { reason } => OutcomeDto {
            changed: false,
            ..OutcomeDto::sent(reason.clone())
        },
        Command::Play { .. }
        | Command::PlayTracks { .. }
        | Command::PlaySelection { .. }
        | Command::PlayNativeSelection { .. }
        | Command::PlayFavorite { .. } => {
            unreachable!("source commands retain their replacement receipt above")
        }
    })
}

fn play_tracks<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    source_uri: &str,
    selection: &crate::source::SourceSelection,
    destination: &control::TrackBatchDestination,
    receipt: bool,
) -> Result<Executed, Failure> {
    selection.validate_for_source(source_uri)?;
    let room = &control::locate(households, coordinator)?.room_name;
    let replacement = replace_tracks(
        transport,
        households,
        coordinator,
        &selection.tracks,
        destination,
        receipt,
    )?;
    Ok(Executed {
        outcome: OutcomeDto::sent(format!(
            "playing {} {} from {source_uri} in {room}'s group ({})",
            selection.tracks.len(),
            selection.kind.item_label(),
            selection.kind.description()
        )),
        replacement,
    })
}

/// Catalog expansions and explicit selections use the same bound replacement
/// engine and receipt; only their source validation and descriptions differ.
fn replace_tracks<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    selection: &[(String, String)],
    destination: &control::TrackBatchDestination,
    receipt: bool,
) -> Result<Option<control::QueueReplacement>, Failure> {
    let tracks: Vec<_> = selection
        .iter()
        .map(|(uri, title)| (uri.as_str(), title.as_str()))
        .collect();
    let replacement = if receipt {
        Some(
            control::play_spotify_tracks_bound_with_receipt(
                transport,
                households,
                coordinator,
                &tracks,
                destination,
            )
            .map_err(spotify_failure)?,
        )
    } else {
        control::play_spotify_tracks_bound(
            transport,
            households,
            coordinator,
            &tracks,
            destination,
        )
        .map_err(spotify_failure)?;
        None
    };
    Ok(replacement)
}

fn play_favorite<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    favorite: &fsonos_core::favorites::Favorite,
    receipt: bool,
) -> Result<Executed, Failure> {
    let room = &control::locate(households, coordinator)?.room_name;
    let replacement = if receipt {
        fsonos_core::favorites::play_with_receipt(transport, households, coordinator, favorite)?
    } else {
        fsonos_core::favorites::play(transport, households, coordinator, favorite)?;
        None
    };
    let kind = if favorite.id.starts_with("SQ:") {
        "Sonos playlist"
    } else {
        "favorite"
    };
    Ok(Executed {
        outcome: OutcomeDto::sent(format!(
            "playing the {kind} {:?} in {room}'s group",
            favorite.title
        )),
        replacement,
    })
}

/// A DJ command on a surface without a DJ engine (see
/// [`crate::Surface::with_dj`]).
fn no_dj(command: &Command) -> Failure {
    let verb = match command {
        Command::Dj { action, .. } => match action {
            DjAction::Start => "start",
            DjAction::Skip => "skip",
            DjAction::Stop => "stop",
        },
        _ => "steer",
    };
    Failure::new(
        ErrorCode::NotImplemented,
        format!("dj {verb}: the DJ is not wired to the speakers yet"),
    )
    .with_hint("Play a Sonos favorite or a radio/HTTP stream URI for now.")
}

/// Move (or with `copy`, replay) the music room `from` plays to room `to`.
fn move_music<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    from: &PlayerId,
    to: &PlayerId,
    copy: bool,
) -> Result<OutcomeDto, Failure> {
    let source = resolve_room(households, &from.0)?;
    let dest = resolve_room(households, &to.0)?;
    let moved = if copy {
        moving::copy_playback(transport, households, &source, &dest)
    } else {
        moving::move_playback(transport, households, &source, &dest)
    }
    .map_err(move_failure)?;
    let how = match moved.method {
        MoveMethod::Nothing => {
            return Ok(OutcomeDto {
                changed: false,
                ..OutcomeDto::sent(format!(
                    "nothing to move from {} to {}; playback is unchanged",
                    source.room.name, dest.room.name
                ))
            });
        }
        MoveMethod::Regrouped => "regrouped",
        MoveMethod::Delegated => "handed the group over",
        MoveMethod::Copied => "replayed there",
    };
    Ok(OutcomeDto::sent(format!(
        "moved the music from {} to {} ({how})",
        source.room.name, dest.room.name
    )))
}

/// Group every room of `member`'s household under `lead`'s group. A room
/// that could not join is noted (`SKIPPED`); the call fails, with the first
/// room's error, only when no room is in the party but the lead.
fn party<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    member: &PlayerId,
    lead: Option<&PlayerId>,
) -> Result<OutcomeDto, Failure> {
    let household = households
        .iter()
        .find(|h| h.player(member).is_some())
        .ok_or_else(|| CoreError::UnknownPlayer(member.0.clone()))?;
    let lead = lead.map(|l| resolve_room(households, &l.0)).transpose()?;
    let outcome = moving::party(transport, households, household, lead.as_ref())?;
    let joined = !outcome.moved.is_empty()
        || outcome
            .skipped
            .iter()
            .any(|(_, why)| *why == grouping::Skipped::AlreadyGrouped);
    let failed: Vec<(String, Failure)> = outcome
        .failed
        .into_iter()
        .map(|(room, why)| (room, Failure::from(why)))
        .collect();
    if !joined && let Some((room, first)) = failed.first() {
        return Err(Failure {
            detail: format!("no room joined the party: {room}: {}", first.detail),
            ..first.clone()
        });
    }
    let notes = failed
        .iter()
        .map(|(room, why)| Note {
            code: NoteCode::Skipped,
            detail: format!("{room} skipped: {}", why.detail),
        })
        .collect();
    Ok(OutcomeDto {
        changed: !outcome.moved.is_empty(),
        notes,
        ..OutcomeDto::sent(format!("{} joined the party", rooms_list(&outcome.moved)))
    })
}

/// A move that could not go ahead, coded.
fn move_failure(err: moving::MoveError) -> Failure {
    let detail = err.to_string();
    match err {
        moving::MoveError::CrossHousehold { .. } => {
            Failure::new(ErrorCode::CrossHouseholdGroup, detail)
                .with_hint("Copy the music there instead: copy true (fsonos move --copy).")
        }
        moving::MoveError::NoRenderParams(_) => {
            Failure::new(ErrorCode::RenderParamsMissing, detail)
        }
        moving::MoveError::JoinTimedOut { .. } => {
            Failure::new(ErrorCode::PlayerUnreachable, detail)
        }
        moving::MoveError::SourceChanged(_) => Failure::new(ErrorCode::NotReady, detail)
            .with_hint("Wait for the source room's playback to settle, then try the move again."),
        moving::MoveError::Unplayable(_) => Failure::new(ErrorCode::InvalidArgument, detail),
        moving::MoveError::Core(e) => Failure::from(e),
    }
}

/// "Kitchen, Office and Den" ("no room" when empty).
fn rooms_list(rooms: &[String]) -> String {
    match rooms {
        [] => "no room".to_string(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// Start `source_uri` on the group `coordinator` leads.
fn play<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    source_uri: &str,
    title: Option<&str>,
    receipt: bool,
) -> Result<Option<control::QueueReplacement>, Failure> {
    validate_playable_source(source_uri)?;
    let title = title.unwrap_or(source_uri);
    if source_uri.starts_with("spotify:track:") {
        return control::play_spotify_track(transport, households, coordinator, source_uri, title)
            .map(|()| None)
            .map_err(spotify_failure);
    }
    if SpotifyBare::of(source_uri).is_some() {
        return control::play_spotify_bare(transport, households, coordinator, source_uri, title)
            .map(|()| None)
            .map_err(spotify_failure);
    }
    if let Some(kind) = SpotifyContainer::of(source_uri) {
        if !receipt {
            return control::play_spotify_container(
                transport,
                households,
                coordinator,
                kind,
                source_uri,
                title,
            )
            .map(|()| None)
            .map_err(spotify_failure);
        }
        return control::play_spotify_container_with_receipt(
            transport,
            households,
            coordinator,
            kind,
            source_uri,
            title,
        )
        .map(Some)
        .map_err(spotify_failure);
    }
    control::play_uri(transport, households, coordinator, source_uri, "")?;
    Ok(None)
}

/// A Spotify render's failure, saying what to do about it.
pub(crate) fn spotify_failure(e: CoreError) -> Failure {
    match e {
        CoreError::NoSpotifyFavorite => Failure::new(
            ErrorCode::RenderParamsMissing,
            "this group has no usable Spotify track template in its favorites or current playback",
        ),
        CoreError::RenderParamsStale => Failure::new(
            ErrorCode::RenderParamsStale,
            "the speaker refused this Spotify render (UPnP 800) even after relearning the \
             group's observed Spotify settings once",
        ),
        e => e.into(),
    }
}

/// A transport verb the speaker refused, said plainly with what to do (the
/// code and `upnp_code` stay): a resume with nothing loaded, or a skip with
/// no queue to step through. Other failures pass through.
fn refused(action: TransportAction, failure: Failure, room: &str) -> Failure {
    let (plain, hint) = match (action, failure.upnp_code) {
        (TransportAction::Resume, Some(701)) => (
            format!("{room}'s group has nothing to resume"),
            "Play something first: play, play_favorite, or a library search (search_library).",
        ),
        (TransportAction::Seek(_), Some(701 | 711)) => (
            format!("{room}'s group can't move there in what it plays"),
            "Seek moves within a track (one from the queue, or a single track): a radio stream has no position, and a point past the end is not in the track.",
        ),
        (TransportAction::Next | TransportAction::Previous, Some(701 | 711)) => (
            format!(
                "{room}'s group has no {} track to go to",
                if action == TransportAction::Next {
                    "next"
                } else {
                    "previous"
                }
            ),
            "Next and previous step through the group's queue; a stream or a single track has none.",
        ),
        _ => return failure,
    };
    Failure {
        detail: format!("{plain} (the speaker answered {})", failure.detail),
        ..failure
    }
    .with_hint(hint)
}

/// Send a transport action; returns the verb for the summary.
fn run_transport<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    action: TransportAction,
) -> Result<String, Failure> {
    Ok(match action {
        TransportAction::Pause => {
            control::pause(transport, households, coordinator)?;
            "paused".into()
        }
        TransportAction::Resume => {
            control::resume(transport, households, coordinator)?;
            "resumed".into()
        }
        TransportAction::Next => {
            control::next(transport, households, coordinator)?;
            "skipped to the next track in".into()
        }
        TransportAction::Previous => {
            control::previous(transport, households, coordinator)?;
            "went back a track in".into()
        }
        TransportAction::Seek(to) => {
            let at = control::seek(transport, households, coordinator, to)?;
            format!("moved to {} in", track_time(at))
        }
    })
}

/// `secs` as a place in a track: `1:30`, `1:02:03`.
fn track_time(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Apply a volume change; returns the resulting level.
fn run_volume<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    target: &PlayerId,
    scope: VolumeScope,
    change: VolumeChange,
) -> Result<u8, Failure> {
    Ok(match (scope, change) {
        (VolumeScope::Room, VolumeChange::Set(v)) => {
            control::set_volume(transport, households, target, v)?
        }
        (VolumeScope::Room, VolumeChange::Adjust(d)) => {
            control::adjust_volume(transport, households, target, i32::from(d))?
        }
        (VolumeScope::Group, VolumeChange::Set(v)) => {
            control::set_group_volume(transport, households, target, v)?
        }
        (VolumeScope::Group, VolumeChange::Adjust(d)) => {
            control::adjust_group_volume(transport, households, target, i32::from(d))?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::testing::households;
    use crate::zones::fixtures::id;
    use fsonos_proto::ProtoError;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::net::IpAddr;

    /// A transport that records each SOAP action and answers success with
    /// `out_args`, like the proto crate's own canned transport.
    struct Canned {
        sent: RefCell<Vec<(IpAddr, String)>>,
        out_args: &'static str,
        /// The whole response to a ContentDirectory Browse.
        browse: &'static str,
        /// Responses to successive Browses of the queue (`Q:0`), in order;
        /// once they run out, the queue is browsed like anything else.
        queue: RefCell<VecDeque<String>>,
        /// Successive topology states; retain the final state for later reads.
        topologies: RefCell<VecDeque<String>>,
        /// Selected source fields, retained as escaped XML for each renderer.
        selected_media: RefCell<HashMap<IpAddr, String>>,
        fail: Option<fn() -> ProtoError>,
        /// Before selecting a source, answer media reads as idle: what a
        /// staged queue replacement checks its destination with.
        destination: bool,
    }

    /// A one-page Browse of the queue holding `uris`, at `update_id`.
    fn queue_page(uris: &[&str], update_id: u32) -> String {
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
        };
        let items: Vec<String> = uris
            .iter()
            .enumerate()
            .map(|(i, uri)| {
                format!(
                    "<item id=\"Q:0/{n}\" parentID=\"Q:0\" restricted=\"true\">\
                     <dc:title>Track {n}</dc:title>\
                     <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
                     <res protocolInfo=\"sonos.com-spotify:*:audio/x-spotify:*\">{}</res></item>",
                    escape(uri),
                    n = i + 1
                )
            })
            .collect();
        let items = items.concat();
        let didl = format!(
            "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
             xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
             xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\">{items}</DIDL-Lite>"
        );
        format!(
            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
             <u:BrowseResponse xmlns:u=\"urn:schemas-upnp-org:service:ContentDirectory:1\">\
             <Result>{}</Result><NumberReturned>{n}</NumberReturned>\
             <TotalMatches>{n}</TotalMatches><UpdateID>{update_id}</UpdateID>\
             </u:BrowseResponse></s:Body></s:Envelope>",
            escape(&didl),
            n = uris.len()
        )
    }

    const FAVORITES_S1: &str =
        include_str!("../../fsonos-proto/tests/fixtures/browse_favorites_s1.xml");
    const NO_FAVORITES: &str =
        include_str!("../../fsonos-proto/tests/fixtures/browse_queue_empty.xml");

    impl Canned {
        fn ok(out_args: &'static str) -> Self {
            Self {
                sent: RefCell::new(Vec::new()),
                out_args,
                browse: NO_FAVORITES,
                queue: RefCell::new(VecDeque::new()),
                topologies: RefCell::new(VecDeque::new()),
                selected_media: RefCell::new(HashMap::new()),
                fail: None,
                destination: false,
            }
        }

        fn actions(&self) -> Vec<String> {
            self.sent.borrow().iter().map(|(_, a)| a.clone()).collect()
        }
    }

    impl Transport for Canned {
        fn soap_post(
            &self,
            host: IpAddr,
            _control_path: &str,
            soap_action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            let action = soap_action
                .trim_matches('"')
                .rsplit('#')
                .next()
                .unwrap_or_default()
                .to_string();
            self.sent.borrow_mut().push((host, action.clone()));
            if let Some(fail) = self.fail {
                return Err(fail());
            }
            if action == "Browse" {
                if body.contains("<ObjectID>Q:0</ObjectID>")
                    && let Some(page) = self.queue.borrow_mut().pop_front()
                {
                    return Ok(page);
                }
                return Ok(self.browse.to_string());
            }
            if action == "SetAVTransportURI" {
                let selected = ["CurrentURI", "CurrentURIMetaData"]
                    .map(|name| {
                        let start = format!("<{name}>");
                        let end = format!("</{name}>");
                        let value = body
                            .split_once(start.as_str())
                            .and_then(|(_, rest)| rest.split_once(end.as_str()))
                            .map(|(value, _)| value)
                            .expect("source selection supplies URI and metadata");
                        format!("{start}{value}{end}")
                    })
                    .concat();
                self.selected_media.borrow_mut().insert(host, selected);
            }
            let out_args = match action.as_str() {
                "GetZoneGroupState" => {
                    let mut topologies = self.topologies.borrow_mut();
                    let current = if topologies.len() > 1 {
                        topologies.pop_front()
                    } else {
                        topologies.front().cloned()
                    };
                    current.unwrap_or_else(|| crate::surface::testing::topology(host))
                }
                "GetMediaInfo" => self
                    .selected_media
                    .borrow()
                    .get(&host)
                    .cloned()
                    .unwrap_or_else(|| {
                        if self.destination {
                            "<CurrentURI></CurrentURI><CurrentURIMetaData></CurrentURIMetaData>"
                                .into()
                        } else {
                            self.out_args.to_string()
                        }
                    }),
                _ => self.out_args.to_string(),
            };
            Ok(format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
                 <u:{action}Response xmlns:u=\"urn:x\">{out_args}</u:{action}Response></s:Body></s:Envelope>"
            ))
        }
    }

    #[test]
    fn transport_commands_send_their_action_to_the_coordinator() {
        let houses = households();
        for (action, soap, verb) in [
            (TransportAction::Pause, "Pause", "paused Den's group"),
            (TransportAction::Resume, "Play", "resumed Den's group"),
            (
                TransportAction::Next,
                "Next",
                "skipped to the next track in Den's group",
            ),
            (
                TransportAction::Previous,
                "Previous",
                "went back a track in Den's group",
            ),
        ] {
            let t = Canned::ok("");
            let cmd = Command::Transport {
                member: id("RINCON_DEN"),
                coordinator: id("RINCON_DEN"),
                action,
            };
            let out = execute(&t, &houses, &cmd).unwrap();
            let expected = match action {
                TransportAction::Next | TransportAction::Previous => {
                    vec!["GetPositionInfo", "GetZoneGroupState", soap]
                }
                _ => vec!["GetZoneGroupState", soap],
            };
            assert_eq!(t.actions(), expected);
            let coordinator = control::locate(&houses, &id("RINCON_DEN")).unwrap().ip;
            assert!(t.sent.borrow().iter().all(|(host, _)| *host == coordinator));
            assert_eq!(out, OutcomeDto::sent(verb.to_string()));
        }
    }

    #[test]
    fn a_seek_moves_within_the_track() {
        use fsonos_core::control::Seek;
        let houses = households();
        let seek = |to| Command::Transport {
            member: id("RINCON_DEN"),
            coordinator: id("RINCON_DEN"),
            action: TransportAction::Seek(to),
        };
        let t = Canned::ok("");
        let out = execute(&t, &houses, &seek(Seek::At(90))).unwrap();
        assert_eq!(
            t.actions(),
            ["GetPositionInfo", "GetZoneGroupState", "Seek"]
        );
        assert_eq!(out, OutcomeDto::sent("moved to 1:30 in Den's group".into()));
        // From where it is (1:00 of 3:00), and never past the last second.
        // A player on a track names it; a relative seek needs one.
        let at = "<CurrentURI>x-file-cifs://nas/den.mp3</CurrentURI>\
                  <TrackURI>x-file-cifs://nas/den.mp3</TrackURI>\
                  <RelTime>0:01:00</RelTime><TrackDuration>0:03:00</TrackDuration>";
        for (by, verb) in [
            (30, "moved to 1:30"),
            (-90, "moved to 0:00"),
            (500, "moved to 2:59"),
        ] {
            let t = Canned::ok(at);
            let out = execute(&t, &houses, &seek(Seek::By(by))).unwrap();
            assert_eq!(
                t.actions(),
                [
                    "GetPositionInfo",
                    "GetZoneGroupState",
                    "GetMediaInfo",
                    "GetZoneGroupState",
                    "GetPositionInfo",
                    "Seek",
                ]
            );
            assert_eq!(out, OutcomeDto::sent(format!("{verb} in Den's group")));
        }
        assert!(!seek(Seek::At(5)).repeat_safe());
        assert!(!seek(Seek::By(5)).repeat_safe());
    }

    #[test]
    fn volume_reports_the_new_level() {
        let houses = households();
        let t = Canned::ok("<NewVolume>27</NewVolume>");
        let cmd = Command::Volume {
            member: id("RINCON_KIT1"),
            target: id("RINCON_KIT1"),
            scope: VolumeScope::Room,
            change: VolumeChange::Adjust(-3),
        };
        let out = execute(&t, &houses, &cmd).unwrap();
        assert_eq!(t.actions(), ["GetZoneGroupState", "SetRelativeVolume"]);
        assert_eq!(
            (out.volume, out.done.as_str()),
            (Some(27), "Kitchen volume is 27")
        );

        let t = Canned::ok("");
        let cmd = Command::Volume {
            member: id("RINCON_DEN"),
            target: id("RINCON_DEN"),
            scope: VolumeScope::Group,
            change: VolumeChange::Set(40),
        };
        let out = execute(&t, &houses, &cmd).unwrap();
        assert_eq!(
            t.actions(),
            [
                "GetZoneGroupState",
                "SnapshotGroupVolume",
                "GetZoneGroupState",
                "SetGroupVolume",
            ]
        );
        assert_eq!(out.done, "Den's group volume is 40");
    }

    #[test]
    fn grouping_mute_and_play_reach_the_right_players() {
        let houses = households();
        let host = houses[0].players[0].ip;
        let before = crate::surface::testing::topology_from(host, &houses);
        let mut joined = houses.clone();
        let studio = joined[0].groups.remove(1);
        joined[0].groups[0].members.extend(studio.members);
        let joined_topology = crate::surface::testing::topology_from(host, &joined);
        let mut left = joined;
        left[0].groups[0]
            .members
            .retain(|member| *member != id("RINCON_KIT1"));
        left[0].groups.push(fsonos_types::ZoneGroup {
            coordinator: id("RINCON_KIT1"),
            members: vec![id("RINCON_KIT1")],
        });
        let t = Canned {
            topologies: RefCell::new(VecDeque::from([
                before.clone(),
                before,
                joined_topology.clone(),
                joined_topology,
                crate::surface::testing::topology_from(host, &left),
            ])),
            ..Canned::ok("")
        };
        let join = Command::Join {
            member: id("RINCON_STU_L"),
            coordinator: id("RINCON_DEN"),
        };
        assert_eq!(
            execute(&t, &houses, &join).unwrap().done,
            "Ada\u{2019}s Studio joined Den's group"
        );
        let leave = Command::Leave {
            member: id("RINCON_KIT1"),
        };
        execute(&t, &houses, &leave).unwrap();
        let mute = Command::Mute {
            target: id("RINCON_KIT1"),
            mute: true,
        };
        assert_eq!(
            execute(&t, &houses, &mute).unwrap().done,
            "Kitchen is muted"
        );
        let play = Command::Play {
            member: id("RINCON_DEN"),
            coordinator: id("RINCON_DEN"),
            source_uri: "x-rincon-mp3radio://stream.example.org/live.mp3".into(),
            title: None,
        };
        execute(&t, &houses, &play).unwrap();
        assert_eq!(
            t.actions(),
            [
                "GetZoneGroupState",
                "GetZoneGroupState",
                "SetAVTransportURI",
                "GetZoneGroupState",
                "GetZoneGroupState",
                "SetAVTransportURI",
                "GetZoneGroupState",
                "GetZoneGroupState",
                "SetMute",
                "GetZoneGroupState",
                "SetAVTransportURI",
                "GetMediaInfo",
                "GetZoneGroupState",
                "GetMediaInfo",
                "Play"
            ]
        );
    }

    #[test]
    fn guarded_volume_is_clamped_for_agents_and_says_so() {
        use fsonos_core::clock::SystemClock;
        use fsonos_core::policy::{Client, Policy};

        let policy = Policy::default();
        let guard = Guard {
            policy: std::sync::Arc::new(policy),
            client: &Client::McpStdio,
            clock: &SystemClock,
        };
        let t = Canned::ok("<CurrentVolume>60</CurrentVolume>");
        let loud = Command::Volume {
            member: id("RINCON_KIT1"),
            target: id("RINCON_KIT1"),
            scope: VolumeScope::Room,
            change: VolumeChange::Set(95),
        };
        let out = execute_guarded(&t, &households(), &guard, loud).unwrap();
        assert_eq!(
            t.actions(),
            [
                "GetZoneGroupState",
                "GetVolume",
                "GetZoneGroupState",
                "SetVolume"
            ]
        );
        assert_eq!(out.volume, Some(70));
        assert_eq!(out.notes.len(), 1);
        assert_eq!(out.notes[0].code, NoteCode::VolumeClamped);
        let wire = serde_json::to_value(&out).unwrap();
        assert_eq!(wire["notes"][0]["code"], "VOLUME_CLAMPED");
    }

    #[test]
    fn nothing_sends_nothing() {
        let t = Canned::ok("");
        let cmd = Command::Nothing {
            reason: "Patio already plays on its own".into(),
        };
        let out = execute(&t, &households(), &cmd).unwrap();
        assert!(!out.changed && t.actions().is_empty());
        assert_eq!(out.done, "Patio already plays on its own");
    }

    fn play_spotify(uri: &str) -> Command {
        Command::Play {
            member: id("RINCON_DEN"),
            coordinator: id("RINCON_DEN"),
            source_uri: uri.into(),
            title: Some("Partita".into()),
        }
    }

    #[test]
    fn spotify_tracks_render_with_the_households_learned_params() {
        let t = Canned {
            browse: FAVORITES_S1,
            ..Canned::ok("")
        };
        let out = execute(
            &t,
            &households(),
            &play_spotify("spotify:track:0123456789ABCDEFabcdef"),
        )
        .unwrap();
        assert!(out.changed);
        assert_eq!(
            t.actions(),
            [
                "Browse",
                "GetZoneGroupState",
                "SetAVTransportURI",
                "GetMediaInfo",
                "GetZoneGroupState",
                "GetMediaInfo",
                "Play",
            ]
        );
    }

    #[test]
    fn spotify_without_a_favorite_to_learn_from_says_what_to_do() {
        let t = Canned {
            destination: true,
            ..Canned::ok("")
        };
        let err = execute(
            &t,
            &households(),
            &play_spotify("spotify:track:0123456789ABCDEFabcdef"),
        )
        .unwrap_err();
        assert_eq!(
            (err.code, err.status()),
            (ErrorCode::RenderParamsMissing, 409)
        );
        assert!(err.hint.contains("My Sonos"), "{}", err.hint);
        let actions = t.actions();
        assert_eq!(actions.first().map(String::as_str), Some("Browse"));
        assert!(
            actions
                .iter()
                .all(|action| action == "Browse" || action.starts_with("Get")),
            "missing Spotify evidence must not change a speaker: {actions:?}"
        );
    }

    #[test]
    fn spotify_albums_and_playlists_replace_the_queue_and_play() {
        for uri in [
            "spotify:album:0123456789ABCDEFabcdef",
            "spotify:playlist:0123456789ABCDEFabcdef",
        ] {
            // The queue as the replacement reads it back: the old track; the
            // two added after it; the old track taken off the front.
            let (old, new) = (
                "x-file-cifs://nas/old.mp3",
                ["x-sonos-spotify:new1", "x-sonos-spotify:new2"],
            );
            let t = Canned {
                browse: FAVORITES_S1,
                queue: RefCell::new(VecDeque::from([
                    queue_page(&[old], 1),
                    queue_page(&[old, new[0], new[1]], 2),
                    queue_page(&new, 3),
                ])),
                destination: true,
                ..Canned::ok(
                    "<FirstTrackNumberEnqueued>2</FirstTrackNumberEnqueued>\
                     <NumTracksAdded>2</NumTracksAdded><NewQueueLength>3</NewQueueLength>\
                     <NewUpdateID>3</NewUpdateID>",
                )
            };
            let out = execute(&t, &households(), &play_spotify(uri)).unwrap();
            assert!(out.changed && out.done.contains(uri), "{}", out.done);
            // Owner/recovery evidence can add reads without adding writes.
            // Keep the exact mutation sequence and require the queue, group
            // and source proof before each irreversible replacement stage.
            let actions = t.actions();
            assert_eq!(
                actions
                    .iter()
                    .map(String::as_str)
                    .filter(|action| !action.starts_with("Get") && *action != "Browse")
                    .collect::<Vec<_>>(),
                [
                    "AddURIToQueue",
                    "RemoveTrackRangeFromQueue",
                    "SetAVTransportURI",
                    "Seek",
                    "Play"
                ]
            );
            let stages = [
                "AddURIToQueue",
                "RemoveTrackRangeFromQueue",
                "SetAVTransportURI",
            ]
            .map(|stage| actions.iter().position(|action| action == stage).unwrap());
            for (start, end) in [
                (0, stages[0]),
                (stages[0] + 1, stages[1]),
                (stages[1] + 1, stages[2]),
            ] {
                for required in ["Browse", "GetZoneGroupState", "GetMediaInfo"] {
                    assert!(
                        actions[start..end].iter().any(|action| action == required),
                        "{required} must precede {}: {actions:?}",
                        actions[end]
                    );
                }
            }
        }
        // No favorite or current Spotify source: the queue remains untouched.
        let t = Canned {
            destination: true,
            ..Canned::ok("")
        };
        let err = execute(
            &t,
            &households(),
            &play_spotify("spotify:album:0123456789ABCDEFabcdef"),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::RenderParamsMissing);
        let actions = t.actions();
        assert_eq!(actions.first().map(String::as_str), Some("Browse"));
        assert!(
            actions
                .iter()
                .all(|action| action == "Browse" || action.starts_with("Get")),
            "missing Spotify evidence must not change a speaker: {actions:?}"
        );
    }

    #[test]
    fn unwired_paths_say_so_without_touching_speakers() {
        let t = Canned::ok("");
        let genre = play_spotify("spotify:genre:0123456789ABCDEFabcdef");
        let err = execute(&t, &households(), &genre).unwrap_err();
        assert_eq!((err.code, err.status()), (ErrorCode::NotImplemented, 501));
        let dj = Command::Dj {
            coordinator: id("RINCON_DEN"),
            action: DjAction::Start,
        };
        assert_eq!(
            execute(&t, &households(), &dj).unwrap_err().code,
            ErrorCode::NotImplemented
        );
        assert_eq!(t.actions(), Vec::<String>::new());
    }

    #[test]
    fn episodes_need_the_household_account() {
        // An episode needs an observed account from a favorite or current
        // Spotify playback; without either it performs only reads.
        let t = Canned {
            destination: true,
            ..Canned::ok("")
        };
        let err = execute(
            &t,
            &households(),
            &play_spotify("spotify:episode:0123456789ABCDEFabcdef"),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::RenderParamsMissing);
        let actions = t.actions();
        assert_eq!(actions.first().map(String::as_str), Some("Browse"));
        assert!(
            actions
                .iter()
                .all(|action| action == "Browse" || action.starts_with("Get")),
            "missing Spotify evidence must not change a speaker: {actions:?}"
        );
    }

    #[test]
    fn an_artist_or_show_is_refused_before_any_speaker_change() {
        // Both are accepted by Set/Add, but do not start: an artist needs
        // Sonos' SMAPI shortcut id, a show returns to STOPPED. Refused here,
        // with nothing sent.
        for (uri, says) in [
            (
                "spotify:artist:0123456789ABCDEFabcdef",
                "SMAPI shortcut item id",
            ),
            ("spotify:show:0123456789ABCDEFabcdef", "container id"),
        ] {
            let t = Canned::ok("");
            let err = execute(&t, &households(), &play_spotify(uri)).unwrap_err();
            assert_eq!(
                (err.code, err.status()),
                (ErrorCode::NotImplemented, 501),
                "{uri}"
            );
            assert!(err.detail.contains(says), "{}", err.detail);
            assert!(!err.hint.is_empty(), "{uri}");
            assert_eq!(t.actions(), Vec::<String>::new(), "{uri}");
        }
    }

    #[test]
    fn a_refused_resume_or_skip_says_why_and_what_to_do() {
        let refusing = |fail: fn() -> ProtoError, action| {
            let t = Canned {
                fail: Some(fail),
                ..Canned::ok("")
            };
            let cmd = Command::Transport {
                member: id("RINCON_DEN"),
                coordinator: id("RINCON_DEN"),
                action,
            };
            execute(&t, &households(), &cmd).unwrap_err()
        };
        let nothing = || ProtoError::SoapFault {
            code: 701,
            reason: "Transition not available".into(),
        };
        let no_queue = || ProtoError::SoapFault {
            code: 711,
            reason: "Illegal seek target".into(),
        };
        let err = refusing(nothing, TransportAction::Resume);
        assert_eq!((err.code, err.upnp_code), (ErrorCode::UpnpFault, Some(701)));
        assert!(
            err.detail.starts_with("Den's group has nothing to resume"),
            "{err}"
        );
        assert!(err.hint.contains("Play something first"), "{err}");
        let err = refusing(no_queue, TransportAction::Next);
        assert_eq!(err.upnp_code, Some(711));
        assert!(
            err.detail.starts_with("Den's group has no next track"),
            "{err}"
        );
        assert!(err.hint.contains("queue"), "{err}");
        // A seek a stream can't take, or one past the end.
        let seek = TransportAction::Seek(fsonos_core::control::Seek::At(30));
        let err = refusing(nothing, seek);
        assert!(
            err.detail.starts_with("Den's group can't move there"),
            "{err}"
        );
        assert!(err.hint.contains("radio stream"), "{err}");
        // Anything else keeps the speaker's own words.
        let err = refusing(no_queue, TransportAction::Resume);
        assert!(err.detail.starts_with("soap fault 711"), "{err}");
    }

    #[test]
    fn speaker_failures_become_coded_failures() {
        let t = Canned {
            fail: Some(|| ProtoError::Network {
                target: "192.0.2.10:1400".into(),
                detail: "connection refused".into(),
            }),
            ..Canned::ok("")
        };
        let cmd = Command::Transport {
            member: id("RINCON_DEN"),
            coordinator: id("RINCON_DEN"),
            action: TransportAction::Pause,
        };
        let err = execute(&t, &households(), &cmd).unwrap_err();
        assert_eq!(err.code, ErrorCode::PlayerUnreachable);
        assert!(err.retryable());

        let gone = Command::Leave {
            member: id("RINCON_NOWHERE"),
        };
        let err = execute(&Canned::ok(""), &households(), &gone).unwrap_err();
        assert_eq!(err.code, ErrorCode::PlayerUnreachable);
    }
}
