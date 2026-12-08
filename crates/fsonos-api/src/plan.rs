//! Planning: from a validated request to the [`Command`] the daemon carries
//! out, addressed to concrete players.
//!
//! This is where coordinator addressing happens for the surfaces. Transport,
//! playback and the DJ go to the coordinator of the room's group; room volume
//! goes to the room's own primary player, group volume to the coordinator;
//! joining targets the coordinator of the destination group. A request that is
//! already satisfied plans to [`Command::Nothing`] so retries are harmless.

use fsonos_core::control::Seek;
use fsonos_core::favorites::{self, Favorite};
use fsonos_core::rooms::{Aliases, ResolveContext, resolve_one, resolve_targets};
use fsonos_core::{ControlTarget, HouseholdState, Room};
use fsonos_types::PlayerId;

use crate::dj::DjSteer;
use crate::failure::{ErrorCode, Failure};
use crate::request::zone_name;
use crate::request::{
    DjStartRequest, DjSteerRequest, GroupRequest, MoveRequest, MuteRequest, PartyRequest,
    PlayFavoriteRequest, PlayRequest, VolumeChange, VolumeRequest, ZoneRequest,
};
use crate::source::{ArtistSelection, validate_play_request_source};

/// Pause, resume, skip or seek on a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportAction {
    Pause,
    Resume,
    Next,
    Previous,
    /// Move within the current track.
    Seek(Seek),
}

/// DJ controls for a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DjAction {
    Start,
    Skip,
    Stop,
}

/// Whose volume a [`Command::Volume`] changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeScope {
    /// One room (RenderingControl on the room's primary player).
    Room,
    /// The whole group (GroupRenderingControl on the coordinator).
    Group,
}

/// Native playlist occurrences resolved together under one observed revision.
/// The speaker supplies their resource and DIDL; clients only name positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePlaylistSelection {
    /// The original coordinator whose native catalog revision authorized these
    /// occurrences. A playback destination cannot stand in for that reader.
    pub source_coordinator: PlayerId,
    pub playlist: String,
    pub positions: Vec<u32>,
    pub expected_revision: String,
    pub tracks: Vec<Favorite>,
}

impl NativePlaylistSelection {
    pub(crate) fn source_for(
        rooms: &Rooms<'_>,
        zone: &str,
        destinations: &[PlayerId],
    ) -> Result<PlayerId, Failure> {
        let source = resolve(rooms, zone)?;
        if destinations
            .iter()
            .any(|destination| source.household.player(destination).is_none())
        {
            return Err(Failure::new(
                ErrorCode::CrossHouseholdGroup,
                "native occurrences can only be sent to groups in their original Sonos household",
            )
            .with_hint(
                "Choose rooms or a saved alias within the source household, or all@S1 / all@S2 for that household.",
            ));
        }
        Ok(source.coordinator.id.clone())
    }

    pub(crate) fn confirm<T: fsonos_proto::Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), Failure> {
        let source_house = households
            .iter()
            .find(|house| house.player(&self.source_coordinator).is_some())
            .ok_or_else(|| {
                Failure::new(ErrorCode::NotReady, "the saved playlist source disappeared")
            })?;
        if source_house.player(coordinator).is_none() {
            return Err(Failure::new(
                ErrorCode::CrossHouseholdGroup,
                "native playlist metadata cannot be used outside its original household",
            ));
        }
        let current = fsonos_core::playlists::select_tracks(
            transport,
            households,
            &self.source_coordinator,
            &self.playlist,
            &self.positions,
            &self.expected_revision,
        )?;
        if current != self.tracks {
            return Err(Failure::new(
                ErrorCode::QueueChanged,
                "the selected saved playlist occurrences changed during preparation",
            )
            .with_hint("Read the saved playlist again and review its current occurrences."));
        }
        Ok(())
    }
}

/// Native source authority shared by saved-playlist and live-queue selections.
/// Both use the same staged replacement and exact-range insertion executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTrackSelection {
    Playlist(NativePlaylistSelection),
    Queue(Box<fsonos_core::playlists::PreparedQueueSelection>),
}

impl From<NativePlaylistSelection> for NativeTrackSelection {
    fn from(selection: NativePlaylistSelection) -> Self {
        Self::Playlist(selection)
    }
}

impl NativeTrackSelection {
    pub(crate) fn tracks(&self) -> &[Favorite] {
        match self {
            Self::Playlist(selection) => &selection.tracks,
            Self::Queue(selection) => selection.tracks(),
        }
    }

    pub(crate) fn source_label(&self) -> String {
        match self {
            Self::Playlist(selection) => format!("saved playlist {}", selection.playlist),
            Self::Queue(selection) => format!("queue on {}", selection.coordinator().0),
        }
    }

    pub(crate) fn positions(&self) -> &[u32] {
        match self {
            Self::Playlist(selection) => &selection.positions,
            Self::Queue(selection) => selection.positions(),
        }
    }

    /// The queue whose mutation must wait until every other destination has
    /// used its original source proof. Saved playlists are unaffected by play.
    pub(crate) fn queue_source(&self) -> Option<&PlayerId> {
        match self {
            Self::Queue(selection) => Some(selection.coordinator()),
            Self::Playlist(_) => None,
        }
    }

    pub(crate) fn confirm<T: fsonos_proto::Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), Failure> {
        match self {
            Self::Playlist(selection) => selection.confirm(transport, households, coordinator),
            Self::Queue(selection) => {
                if !households.iter().any(|house| {
                    house.player(selection.coordinator()).is_some()
                        && house.player(coordinator).is_some()
                }) {
                    return Err(Failure::new(
                        ErrorCode::CrossHouseholdGroup,
                        "native queue metadata cannot be used outside its original household",
                    ));
                }
                selection
                    .confirm(transport, households)
                    .map_err(Failure::from)
            }
        }
    }
}

/// What a request asks the daemon to do, addressed to concrete players.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Render `source_uri` on the group `coordinator` leads.
    Play {
        /// The requested room's primary, retained if its coordinator moves.
        member: PlayerId,
        coordinator: PlayerId,
        source_uri: String,
        title: Option<String>,
    },
    /// A catalog source resolved to exact tracks before any speaker changes.
    /// Its original group, source and queue must still match when it executes.
    PlayTracks {
        coordinator: PlayerId,
        source_uri: String,
        title: Option<String>,
        selection: ArtistSelection,
        destination: fsonos_core::control::TrackBatchDestination,
    },
    /// An explicit ordered selection of tracks or episodes. Unlike a catalog
    /// expansion, repeated URIs and mixed kinds are intentional occurrences.
    PlaySelection {
        coordinator: PlayerId,
        tracks: Vec<(String, String)>,
        destination: fsonos_core::control::TrackBatchDestination,
    },
    /// Replace with selected native occurrences, retaining their own metadata.
    /// This revision-bound command cannot follow a coordinator change or replay.
    PlayNativeSelection {
        coordinator: PlayerId,
        selection: NativeTrackSelection,
        destination: fsonos_core::control::TrackBatchDestination,
    },
    /// Select the physically addressed home-theater coordinator's own TV input.
    TvInput {
        coordinator: PlayerId,
        prepared: fsonos_core::tv_input::PreparedTvInput,
    },
    /// A native input bound to its physical player and an observed destination.
    /// Never redirected or automatically replayed onto another coordinator.
    PlayLineIn {
        coordinator: PlayerId,
        prepared: fsonos_core::audio_inputs::PreparedLineIn,
    },
    /// Play a Sonos favorite (a track, a station, or a container that
    /// replaces the queue) in the group `coordinator` leads.
    PlayFavorite {
        member: PlayerId,
        coordinator: PlayerId,
        favorite: Favorite,
    },
    Transport {
        member: PlayerId,
        coordinator: PlayerId,
        action: TransportAction,
    },
    Volume {
        /// The requested room, also when `target` is its group coordinator.
        member: PlayerId,
        target: PlayerId,
        scope: VolumeScope,
        change: VolumeChange,
    },
    /// Mute or unmute one room (RenderingControl on its primary player).
    Mute { target: PlayerId, mute: bool },
    /// Move `member` into the group `coordinator` leads.
    Join {
        member: PlayerId,
        coordinator: PlayerId,
    },
    /// Take `member` out of its group into a group of its own.
    Leave { member: PlayerId },
    /// Move the music room `from` plays to room `to` (both primaries),
    /// handing the group over, regrouping, or with `copy` replaying it there.
    Move {
        from: PlayerId,
        to: PlayerId,
        copy: bool,
    },
    /// Group every room of the household `member` belongs to, under `lead`'s
    /// group (`None`: the group playing now, else the first room).
    Party {
        member: PlayerId,
        lead: Option<PlayerId>,
    },
    Dj {
        coordinator: PlayerId,
        action: DjAction,
    },
    /// Replace or clear the DJ steering of the group `coordinator` leads,
    /// then, with `start`, start the DJ there.
    DjSteer {
        coordinator: PlayerId,
        steer: Box<DjSteer>,
        start: bool,
    },
    /// Already in the requested state; nothing to send.
    Nothing { reason: String },
}

impl Command {
    /// Whether sending this again is harmless even if the first request ran
    /// and only its reply was lost: it sets a state (play this, pause, this
    /// volume, mute, join, leave) rather than stepping (next, previous, a
    /// relative volume) or adding. After a possible write, only these may be
    /// retried at a player's new address. Read-only preflight failures can
    /// recover before any command is dispatched (`crate::heal`).
    #[must_use]
    pub fn repeat_safe(&self) -> bool {
        match self {
            Self::Play { .. }
            | Self::PlayFavorite { .. }
            | Self::Mute { .. }
            | Self::Join { .. }
            | Self::Leave { .. }
            | Self::Party { .. } => true,
            // Even an absolute time is relative to the selected occurrence.
            // Readdressing after a lost reply could seek a different track.
            Self::Transport { action, .. } => {
                matches!(action, TransportAction::Pause | TransportAction::Resume)
            }
            Self::Volume { change, .. } => matches!(change, VolumeChange::Set(_)),
            // Steering sets the stored session; starting queues more works.
            Self::DjSteer { start, .. } => !start,
            // A move that ran once has nothing left to move.
            Self::PlayTracks { .. }
            | Self::PlaySelection { .. }
            | Self::PlayNativeSelection { .. }
            | Self::TvInput { .. }
            | Self::PlayLineIn { .. }
            | Self::Move { .. }
            | Self::Dj { .. }
            | Self::Nothing { .. } => false,
        }
    }

    /// The player the command's request is sent to.
    #[must_use]
    pub fn addressed(&self) -> Option<&PlayerId> {
        match self {
            Self::Play { coordinator, .. }
            | Self::PlayTracks { coordinator, .. }
            | Self::PlaySelection { coordinator, .. }
            | Self::PlayNativeSelection { coordinator, .. }
            | Self::TvInput { coordinator, .. }
            | Self::PlayLineIn { coordinator, .. }
            | Self::PlayFavorite { coordinator, .. }
            | Self::Transport { coordinator, .. }
            | Self::Dj { coordinator, .. }
            | Self::DjSteer { coordinator, .. } => Some(coordinator),
            Self::Volume { target, .. } | Self::Mute { target, .. } => Some(target),
            Self::Join { member, .. } | Self::Leave { member } => Some(member),
            Self::Move { from, .. } => Some(from),
            Self::Party { .. } | Self::Nothing { .. } => None,
        }
    }

    /// The coordinator a group command is addressed to (`None` for room
    /// commands and grouping).
    #[must_use]
    pub fn group_coordinator(&self) -> Option<&PlayerId> {
        match self {
            Self::Play { coordinator, .. }
            | Self::PlayFavorite { coordinator, .. }
            | Self::Transport { coordinator, .. }
            | Self::Dj { coordinator, .. }
            | Self::DjSteer { coordinator, .. } => Some(coordinator),
            Self::Volume {
                target,
                scope: VolumeScope::Group,
                ..
            } => Some(target),
            _ => None,
        }
    }

    /// The room whose group the caller requested. Coordinator recovery must
    /// follow this UUID, never the old leader into an unrelated group. The DJ
    /// has its own session-addressed path and retains its coordinator anchor.
    #[must_use]
    pub fn group_member(&self) -> Option<&PlayerId> {
        match self {
            Self::Play { member, .. }
            | Self::PlayFavorite { member, .. }
            | Self::Transport { member, .. }
            | Self::Volume {
                member,
                scope: VolumeScope::Group,
                ..
            } => Some(member),
            Self::Dj { coordinator, .. } | Self::DjSteer { coordinator, .. } => Some(coordinator),
            _ => None,
        }
    }

    /// The same group command, sent to `to` (the group's new coordinator).
    #[must_use]
    pub fn on_coordinator(mut self, to: &PlayerId) -> Self {
        match &mut self {
            Self::Play { coordinator, .. }
            | Self::PlayFavorite { coordinator, .. }
            | Self::Transport { coordinator, .. }
            | Self::Dj { coordinator, .. }
            | Self::DjSteer { coordinator, .. } => coordinator.clone_from(to),
            Self::Volume {
                target,
                scope: VolumeScope::Group,
                ..
            } => target.clone_from(to),
            _ => {}
        }
        self
    }
}

/// The households a request's rooms resolve in, with the owner's aliases
/// (`aliases.toml`) and the caller, whose default room `here` names. Plain
/// households (`&[HouseholdState]`, `&Vec<_>`) are rooms without aliases.
#[derive(Debug, Clone, Copy)]
pub struct Rooms<'a> {
    pub households: &'a [HouseholdState],
    pub aliases: Option<&'a Aliases>,
    /// The caller's policy key (`cli`, a tailnet login, ...), for `here`.
    pub client: Option<&'a str>,
}

impl<'a> From<&'a [HouseholdState]> for Rooms<'a> {
    fn from(households: &'a [HouseholdState]) -> Self {
        Self {
            households,
            aliases: None,
            client: None,
        }
    }
}

impl<'a> From<&'a Vec<HouseholdState>> for Rooms<'a> {
    fn from(households: &'a Vec<HouseholdState>) -> Self {
        Self::from(households.as_slice())
    }
}

impl<'a, const N: usize> From<&'a [HouseholdState; N]> for Rooms<'a> {
    fn from(households: &'a [HouseholdState; N]) -> Self {
        Self::from(households.as_slice())
    }
}

impl<'a> From<&Rooms<'a>> for Rooms<'a> {
    fn from(rooms: &Rooms<'a>) -> Self {
        *rooms
    }
}

/// Resolve a room the way every surface does: `503` while nothing has been
/// discovered (retrying helps), else the core's resolution (names,
/// `Name@Label`, ids, the owner's aliases, `here`, unique prefixes) with
/// its retry-able `404`/`409` details. A request names one room; an alias
/// for several is ambiguous here.
pub fn resolve<'a>(rooms: impl Into<Rooms<'a>>, room: &str) -> Result<ControlTarget<'a>, Failure> {
    let rooms = rooms.into();
    if rooms.households.iter().all(|h| h.rooms.is_empty()) {
        return Err(Failure::new(
            ErrorCode::NotReady,
            "no rooms discovered yet; discovery may still be running, retry in a few seconds",
        ));
    }
    let ctx = ResolveContext {
        aliases: rooms.aliases,
        client: rooms.client,
    };
    resolve_one(rooms.households, room, ctx).map_err(Failure::from)
}

/// `POST /play` / the `play` tool.
pub fn plan_play<'a>(rooms: impl Into<Rooms<'a>>, req: &PlayRequest) -> Result<Command, Failure> {
    let req = req.normalized()?;
    let target = resolve(rooms, &req.zone)?;
    validate_play_request_source(&req.source_uri)?;
    Ok(Command::Play {
        member: target.player.id.clone(),
        coordinator: target.coordinator.id.clone(),
        source_uri: req.source_uri,
        title: req.title,
    })
}

/// Play one source in every distinct group selected by a room, alias or
/// `all`/`everywhere`. Groups stay independent; this does not regroup rooms.
pub fn plan_play_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &PlayRequest,
) -> Result<Vec<Command>, Failure> {
    let req = req.normalized()?;
    validate_play_request_source(&req.source_uri)?;
    let rooms = rooms.into();
    let mut commands = Vec::new();
    for target in resolve_set(&rooms, &req.zone)? {
        if commands
            .iter()
            .any(|command: &Command| command.group_coordinator() == Some(&target.coordinator.id))
        {
            continue;
        }
        commands.push(Command::Play {
            member: target.player.id.clone(),
            coordinator: target.coordinator.id.clone(),
            source_uri: req.source_uri.clone(),
            title: req.title.clone(),
        });
    }
    Ok(commands)
}

/// `POST /play/favorite` / the `play_favorite` tool, given the favorites of
/// the zone's household (`fsonos_core::favorites::list`).
pub fn plan_play_favorite<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &PlayFavoriteRequest,
    household_favorites: &[Favorite],
) -> Result<Command, Failure> {
    let query = req.favorite()?;
    let target = resolve(rooms, req.zone()?)?;
    // An `FV:2/<n>` id (what list_favorites and search_library hand out)
    // names its favorite exactly; anything else is a position or a title.
    let favorite = match household_favorites.iter().find(|f| f.id == query) {
        Some(f) => f,
        None => favorites::find(household_favorites, query)?,
    };
    Ok(Command::PlayFavorite {
        member: target.player.id.clone(),
        coordinator: target.coordinator.id.clone(),
        favorite: favorite.clone(),
    })
}

/// `POST /pause|resume|next|previous` / the matching tools.
pub fn plan_transport<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
    action: TransportAction,
) -> Result<Command, Failure> {
    let target = resolve(rooms, req.zone()?)?;
    Ok(Command::Transport {
        member: target.player.id.clone(),
        coordinator: target.coordinator.id.clone(),
        action,
    })
}

/// `POST /seek` / the `seek` tool: within the track the group `req.zone`
/// plays in is on.
pub fn plan_seek<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &crate::request::SeekRequest,
) -> Result<Command, Failure> {
    let to = req.to()?;
    let target = resolve(rooms, req.zone()?)?;
    Ok(Command::Transport {
        member: target.player.id.clone(),
        coordinator: target.coordinator.id.clone(),
        action: TransportAction::Seek(to),
    })
}

/// One zone's volume: the single-zone form of [`plan_volume_set`], which
/// `POST /volume` and the `set_volume` tool use.
pub fn plan_volume<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &VolumeRequest,
) -> Result<Command, Failure> {
    let change = req.change()?;
    let target = resolve(rooms, req.zone()?)?;
    let member = target.player.id.clone();
    let (target, scope) = if req.group {
        (target.coordinator, VolumeScope::Group)
    } else {
        (target.player, VolumeScope::Room)
    };
    Ok(Command::Volume {
        member,
        target: target.id.clone(),
        scope,
        change,
    })
}

/// One zone's mute: the single-zone form of [`plan_mute_set`], which
/// `POST /mute` and the `mute` tool use.
pub fn plan_mute<'a>(rooms: impl Into<Rooms<'a>>, req: &MuteRequest) -> Result<Command, Failure> {
    let target = resolve(rooms, req.zone()?)?;
    Ok(Command::Mute {
        target: target.player.id.clone(),
        mute: req.mute,
    })
}

/// Resolve a room argument that may name a *set* — `all`/`everywhere` or a
/// multi-room alias — to one or more control targets, deduped by room (the
/// same fan-out `announce` uses). A single room yields one target; the
/// empty-house `503` and the core's retry-able `404`/`409` details pass
/// through, as [`resolve`] does for a single room.
pub fn resolve_set<'a>(rooms: &Rooms<'a>, room: &str) -> Result<Vec<ControlTarget<'a>>, Failure> {
    if rooms.households.iter().all(|h| h.rooms.is_empty()) {
        return Err(Failure::new(
            ErrorCode::NotReady,
            "no rooms discovered yet; discovery may still be running, retry in a few seconds",
        ));
    }
    let ctx = ResolveContext {
        aliases: rooms.aliases,
        client: rooms.client,
    };
    let mut out: Vec<ControlTarget<'a>> = Vec::new();
    for target in resolve_targets(rooms.households, room, ctx)
        .map_err(Failure::from)?
        .targets
    {
        if !out.iter().any(|t| t.room.primary == target.room.primary) {
            out.push(target);
        }
    }
    Ok(out)
}

/// Set-aware [`plan_transport`]: pause/resume/skip every group the room
/// argument names (`all`/`everywhere`, a multi-room alias, or one room).
/// Rooms sharing a coordinator collapse to a single command, so `pause
/// everywhere` pauses each group once.
pub fn plan_transport_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
    action: TransportAction,
) -> Result<Vec<Command>, Failure> {
    let rooms = rooms.into();
    let mut commands = Vec::new();
    for target in resolve_set(&rooms, req.zone()?)? {
        let command = Command::Transport {
            member: target.player.id.clone(),
            coordinator: target.coordinator.id.clone(),
            action,
        };
        if !commands
            .iter()
            .any(|existing: &Command| existing.group_coordinator() == command.group_coordinator())
        {
            commands.push(command);
        }
    }
    Ok(commands)
}

/// Set-aware [`plan_volume`]: set or adjust volume on every room (room scope)
/// or group (group scope) the argument names, deduped.
pub fn plan_volume_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &VolumeRequest,
) -> Result<Vec<Command>, Failure> {
    let change = req.change()?;
    let rooms = rooms.into();
    let mut commands = Vec::new();
    for target in resolve_set(&rooms, req.zone()?)? {
        let member = target.player.id.clone();
        let (target, scope) = if req.group {
            (target.coordinator, VolumeScope::Group)
        } else {
            (target.player, VolumeScope::Room)
        };
        let command = Command::Volume {
            member,
            target: target.id.clone(),
            scope,
            change,
        };
        if !commands
            .iter()
            .any(|existing: &Command| existing.addressed() == command.addressed())
        {
            commands.push(command);
        }
    }
    Ok(commands)
}

/// Set-aware [`plan_mute`]: mute or unmute every room the argument names.
pub fn plan_mute_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &MuteRequest,
) -> Result<Vec<Command>, Failure> {
    let rooms = rooms.into();
    let mut commands = Vec::new();
    for target in resolve_set(&rooms, req.zone()?)? {
        let command = Command::Mute {
            target: target.player.id.clone(),
            mute: req.mute,
        };
        if !commands.contains(&command) {
            commands.push(command);
        }
    }
    Ok(commands)
}

/// `POST /group` / the `group` tool: move `zone` into `to`'s group.
pub fn plan_group<'a>(rooms: impl Into<Rooms<'a>>, req: &GroupRequest) -> Result<Command, Failure> {
    let (zone, to) = req.zones()?;
    let rooms = rooms.into();
    let mover = resolve(rooms, zone)?;
    let dest = resolve(rooms, to)?;
    if !std::ptr::eq(mover.household, dest.household) {
        return Err(Failure::new(
            ErrorCode::CrossHouseholdGroup,
            format!(
                "{} and {} are in different households; only rooms in the same household can be grouped",
                mover.room.name, dest.room.name
            ),
        ));
    }
    if mover.room.coordinator == dest.room.coordinator {
        return Ok(Command::Nothing {
            reason: format!(
                "{} already plays in {}'s group",
                mover.room.name, dest.room.name
            ),
        });
    }
    Ok(Command::Join {
        member: mover.player.id.clone(),
        coordinator: dest.coordinator.id.clone(),
    })
}

/// One room leaving its group: the single-room form of
/// [`plan_ungroup_set`], which `POST /ungroup` and the `ungroup` tool use.
pub fn plan_ungroup<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
) -> Result<Command, Failure> {
    let target = resolve(rooms, req.zone()?)?;
    let shares_group = target
        .household
        .rooms
        .iter()
        .any(|r| r.coordinator == target.room.coordinator && !std::ptr::eq(r, target.room));
    if !shares_group {
        return Ok(Command::Nothing {
            reason: format!("{} already plays on its own", target.room.name),
        });
    }
    Ok(Command::Leave {
        member: target.player.id.clone(),
    })
}

/// Set-aware [`plan_ungroup`]: every room the argument names leaves its
/// group. Members leave first; a room that leads its group leaves only when
/// the group keeps a room outside the set (otherwise it is alone once they
/// have left), so `ungroup everywhere` breaks every group up and each
/// leading room plays on.
pub fn plan_ungroup_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
) -> Result<Vec<Command>, Failure> {
    let rooms = rooms.into();
    let targets = resolve_set(&rooms, req.zone()?)?;
    Ok(plan_ungroup_targets(&targets))
}

/// Keep the rooms resolved at admission when fresh topology introduces a new
/// room or changes a name. Only their current grouping changes the leave order.
pub(crate) fn plan_ungroup_targets(targets: &[ControlTarget<'_>]) -> Vec<Command> {
    let named = |room: &Room| targets.iter().any(|t| t.room.primary == room.primary);
    let (mut members, mut leads) = (Vec::new(), Vec::new());
    for target in targets {
        let room = target.room;
        let mut others = target
            .household
            .rooms
            .iter()
            .filter(|r| r.coordinator == room.coordinator && r.primary != room.primary)
            .peekable();
        if others.peek().is_none() {
            continue;
        }
        let leave = Command::Leave {
            member: target.player.id.clone(),
        };
        if !room.is_group_coordinator() {
            members.push(leave);
        } else if !others.all(named) {
            leads.push(leave);
        }
    }
    members.append(&mut leads);
    if members.is_empty() {
        let reason = match targets {
            [one] => format!("{} already plays on its own", one.room.name),
            _ => "each of those rooms already plays on its own".to_string(),
        };
        return vec![Command::Nothing { reason }];
    }
    members
}

/// `POST /move` / the `move_playback` tool. Rooms in different households
/// can never group, so a move between them must be a copy.
pub fn plan_move<'a>(rooms: impl Into<Rooms<'a>>, req: &MoveRequest) -> Result<Command, Failure> {
    let rooms = rooms.into();
    let (zone, to) = req.zones()?;
    let from = resolve(rooms, zone)?;
    let dest = resolve(rooms, to)?;
    if from.room.primary == dest.room.primary {
        return Ok(Command::Nothing {
            reason: format!("the music is already in {}", from.room.name),
        });
    }
    if !req.copy && !std::ptr::eq(from.household, dest.household) {
        return Err(Failure::new(
            ErrorCode::CrossHouseholdGroup,
            format!(
                "{} and {} are in different households, which can never be grouped",
                from.room.name, dest.room.name
            ),
        )
        .with_hint("Copy the music there instead: copy true (fsonos move --copy)."));
    }
    Ok(Command::Move {
        from: from.room.primary.clone(),
        to: dest.room.primary.clone(),
        copy: req.copy,
    })
}

/// `POST /party` / the `group_all` tool.
pub fn plan_party<'a>(rooms: impl Into<Rooms<'a>>, req: &PartyRequest) -> Result<Command, Failure> {
    let rooms = rooms.into();
    if let Some(zone) = req.zone.as_deref() {
        if req.household.is_some() {
            return Err(Failure::invalid(
                "give either `zone` (the room that leads) or `household`, not both",
            ));
        }
        let lead = resolve(rooms, zone_name("zone", zone)?)?;
        return Ok(Command::Party {
            member: lead.room.primary.clone(),
            lead: Some(lead.room.primary.clone()),
        });
    }
    let households = rooms.households;
    let labels = fsonos_core::rooms::household_labels(households);
    let index = match req.household.as_deref().map(str::trim) {
        Some(wanted) => labels
            .iter()
            .position(|l| l.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::UnknownHousehold,
                    format!("no household {wanted:?}"),
                )
                .with_suggestions(labels.clone())
            })?,
        None if households.len() == 1 => 0,
        None => {
            return Err(Failure::invalid(
                "name the room that leads, or the household (S1, S2), for the party",
            )
            .with_suggestions(labels));
        }
    };
    let member = households[index]
        .rooms
        .first()
        .map(|r| r.primary.clone())
        .ok_or_else(|| {
            Failure::new(
                ErrorCode::NotReady,
                "that household has no rooms discovered yet",
            )
        })?;
    Ok(Command::Party { member, lead: None })
}

/// `POST /dj/{start|skip|stop}` / the `dj_*` tools.
pub fn plan_dj<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
    action: DjAction,
) -> Result<Command, Failure> {
    let target = resolve(rooms, req.zone()?)?;
    Ok(Command::Dj {
        coordinator: target.coordinator.id.clone(),
        action,
    })
}

/// `POST /dj/start` / the `dj_start` tool: with a mood or constraints, steer
/// the group before selecting new music and start the DJ in one go.
pub fn plan_dj_start<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &DjStartRequest,
) -> Result<Command, Failure> {
    let (zone, steer) = (req.zone()?, req.steer()?);
    let coordinator = resolve(rooms, zone)?.coordinator.id.clone();
    Ok(match steer {
        Some(steer) => Command::DjSteer {
            coordinator,
            steer: Box::new(steer),
            start: true,
        },
        None => Command::Dj {
            coordinator,
            action: DjAction::Start,
        },
    })
}

/// `POST /dj/steer` / the `dj_steer` tool. Steering is the group's: it is
/// stored under the group's coordinator.
pub fn plan_dj_steer<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &DjSteerRequest,
) -> Result<Command, Failure> {
    let (zone, steer) = (req.zone()?, req.steer()?);
    Ok(Command::DjSteer {
        coordinator: resolve(rooms, zone)?.coordinator.id.clone(),
        steer: Box::new(steer),
        start: false,
    })
}

/// DJ controls over the independent groups named by a room, alias or
/// `all`/`everywhere`. A group selected through several members acts once.
pub fn plan_dj_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &ZoneRequest,
    action: DjAction,
) -> Result<Vec<Command>, Failure> {
    dj_set(rooms.into(), req.zone()?, |coordinator| Command::Dj {
        coordinator,
        action,
    })
}

/// Apply the same explicit direction to each selected group before starting
/// its own feed. With no direction, each group retains its existing steering.
pub fn plan_dj_start_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &DjStartRequest,
) -> Result<Vec<Command>, Failure> {
    let (zone, steer) = (req.zone()?, req.steer()?);
    dj_set(rooms.into(), zone, |coordinator| match &steer {
        Some(steer) => Command::DjSteer {
            coordinator,
            steer: Box::new(steer.clone()),
            start: true,
        },
        None => Command::Dj {
            coordinator,
            action: DjAction::Start,
        },
    })
}

/// Replace or clear steering in every selected group without regrouping or
/// changing its already queued music.
pub fn plan_dj_steer_set<'a>(
    rooms: impl Into<Rooms<'a>>,
    req: &DjSteerRequest,
) -> Result<Vec<Command>, Failure> {
    let (zone, steer) = (req.zone()?, req.steer()?);
    dj_set(rooms.into(), zone, |coordinator| Command::DjSteer {
        coordinator,
        steer: Box::new(steer.clone()),
        start: false,
    })
}

fn dj_set(
    rooms: Rooms<'_>,
    zone: &str,
    command: impl Fn(PlayerId) -> Command,
) -> Result<Vec<Command>, Failure> {
    let mut coordinators = Vec::new();
    for target in resolve_set(&rooms, zone)? {
        if !coordinators.contains(&target.coordinator.id) {
            coordinators.push(target.coordinator.id.clone());
        }
    }
    Ok(coordinators.into_iter().map(command).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zones::fixtures::{households, id};

    fn zone(name: &str) -> ZoneRequest {
        ZoneRequest { zone: name.into() }
    }

    #[test]
    fn a_favorite_is_found_by_id_position_or_title() {
        let houses = households();
        let fav = |id: &str, title: &str| Favorite {
            id: id.into(),
            title: title.into(),
            kind: fsonos_core::favorites::FavoriteKind::Stream,
            uri: Some(format!("x-rincon-mp3radio://{id}")),
            metadata: String::new(),
            description: None,
            art_uri: None,
        };
        let list = [fav("FV:2/4", "Sim Radio"), fav("FV:2/1", "Symphonies")];
        let pick = |query: &str| {
            let req = PlayFavoriteRequest {
                zone: "Den".into(),
                favorite: query.into(),
            };
            match plan_play_favorite(&houses, &req, &list).unwrap() {
                Command::PlayFavorite { favorite, .. } => favorite.id,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(pick("FV:2/1"), "FV:2/1");
        assert_eq!(pick("FV:2/4"), "FV:2/4");
        assert_eq!(pick("2"), "FV:2/1");
        assert_eq!(pick("sim radio"), "FV:2/4");
    }

    #[test]
    fn moves_need_two_rooms_and_a_copy_across_households() {
        let houses = households();
        let mv = |zone: &str, to: &str, copy: bool| {
            plan_move(
                &houses,
                &MoveRequest {
                    zone: zone.into(),
                    to: to.into(),
                    copy,
                },
            )
        };
        assert_eq!(
            mv("Den", "Kitchen@S1", false).unwrap(),
            Command::Move {
                from: id("RINCON_DEN"),
                to: id("RINCON_KIT1"),
                copy: false
            }
        );
        assert!(matches!(
            mv("Den", "den", false).unwrap(),
            Command::Nothing { .. }
        ));
        let across = mv("Den", "Patio", false).unwrap_err();
        assert_eq!(across.code, ErrorCode::CrossHouseholdGroup);
        assert!(across.hint.contains("copy"));
        assert!(matches!(
            mv("Den", "Patio", true).unwrap(),
            Command::Move { copy: true, .. }
        ));
    }

    #[test]
    fn a_party_is_led_by_a_room_or_names_its_household() {
        let houses = households();
        let party = |zone: Option<&str>, household: Option<&str>| {
            plan_party(
                &houses,
                &PartyRequest {
                    zone: zone.map(str::to_string),
                    household: household.map(str::to_string),
                },
            )
        };
        assert_eq!(
            party(Some("Patio"), None).unwrap(),
            Command::Party {
                member: id("RINCON_PATIO"),
                lead: Some(id("RINCON_PATIO"))
            }
        );
        assert!(matches!(
            party(None, Some("s1")).unwrap(),
            Command::Party { lead: None, .. }
        ));
        let which = party(None, None).unwrap_err();
        assert_eq!(which.code, ErrorCode::InvalidArgument);
        assert_eq!(which.suggestions, ["S1", "S2"]);
        assert_eq!(
            party(None, Some("S9")).unwrap_err().code,
            ErrorCode::UnknownHousehold
        );
    }

    #[test]
    fn only_state_setting_commands_are_repeat_safe() {
        let c = || id("RINCON_DEN");
        let transport = |action| Command::Transport {
            member: c(),
            coordinator: c(),
            action,
        };
        let volume = |change| Command::Volume {
            member: c(),
            target: c(),
            scope: VolumeScope::Group,
            change,
        };
        assert!(transport(TransportAction::Pause).repeat_safe());
        assert!(transport(TransportAction::Resume).repeat_safe());
        assert!(!transport(TransportAction::Next).repeat_safe());
        assert!(!transport(TransportAction::Previous).repeat_safe());
        assert!(volume(VolumeChange::Set(20)).repeat_safe());
        assert!(!volume(VolumeChange::Adjust(5)).repeat_safe());
        assert!(Command::Leave { member: c() }.repeat_safe());
        assert!(
            !Command::Dj {
                coordinator: c(),
                action: DjAction::Skip
            }
            .repeat_safe()
        );
        let steer = |start| Command::DjSteer {
            coordinator: c(),
            steer: Box::new(DjSteer::Clear),
            start,
        };
        assert!(steer(false).repeat_safe());
        assert!(!steer(true).repeat_safe());
        assert_eq!(
            steer(false).on_coordinator(&id("RINCON_KIT1")).addressed(),
            Some(&id("RINCON_KIT1"))
        );
        // A group command can be moved to the new coordinator; a room
        // command cannot.
        let moved = volume(VolumeChange::Set(20)).on_coordinator(&id("RINCON_KIT1"));
        assert_eq!(moved.group_coordinator(), Some(&id("RINCON_KIT1")));
        let room = Command::Mute {
            target: c(),
            mute: true,
        };
        assert_eq!(room.group_coordinator(), None);
        assert_eq!(room.addressed(), Some(&c()));
    }

    #[test]
    fn dj_steering_is_the_groups() {
        let houses = households();
        // Kitchen@S1 plays in Den's group: its steering is stored under Den.
        let req = DjSteerRequest {
            zone: "kitchen@s1".into(),
            mood: Some("Focus".into()),
            ..DjSteerRequest::default()
        };
        assert_eq!(
            plan_dj_steer(&houses, &req).unwrap(),
            Command::DjSteer {
                coordinator: id("RINCON_DEN"),
                steer: Box::new(DjSteer::Set {
                    mood: Some("focus".into()),
                    constraints: crate::dj::SteerConstraints::default(),
                    for_secs: None,
                }),
                start: false,
            }
        );
        // The request is checked before the room is looked for.
        let bad = DjSteerRequest {
            zone: "Nowhere".into(),
            ..DjSteerRequest::default()
        };
        assert_eq!(
            plan_dj_steer(&houses, &bad).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let start = |mood: Option<&str>| DjStartRequest {
            zone: "Den".into(),
            mood: mood.map(str::to_owned),
            for_secs: None,
            ..DjStartRequest::default()
        };
        assert_eq!(
            plan_dj_start(&houses, &start(None)).unwrap(),
            Command::Dj {
                coordinator: id("RINCON_DEN"),
                action: DjAction::Start
            }
        );
        assert!(matches!(
            plan_dj_start(&houses, &start(Some("calm"))).unwrap(),
            Command::DjSteer { start: true, .. }
        ));
        let mut constrained = start(None);
        constrained.zone = "kitchen@S1".into();
        constrained.constraints.include_genres = vec!["jazz".into()];
        constrained.constraints.decades = vec![1960];
        constrained.for_secs = Some(7200);
        assert_eq!(
            plan_dj_start(&houses, &constrained).unwrap(),
            Command::DjSteer {
                coordinator: id("RINCON_DEN"),
                steer: Box::new(DjSteer::Set {
                    mood: None,
                    constraints: constrained.constraints.clone(),
                    for_secs: Some(7200),
                }),
                start: true,
            }
        );
        constrained.zone = "Nowhere".into();
        constrained.constraints.decades = vec![1965];
        assert_eq!(
            plan_dj_start(&houses, &constrained).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn group_commands_address_the_coordinator() {
        let houses = households();
        // Kitchen@S1 is a member of Den's group.
        assert_eq!(
            plan_transport(&houses, &zone("kitchen@S1"), TransportAction::Pause).unwrap(),
            Command::Transport {
                member: id("RINCON_KIT1"),
                coordinator: id("RINCON_DEN"),
                action: TransportAction::Pause
            }
        );
        assert_eq!(
            plan_dj(&houses, &zone("Kitchen@S1"), DjAction::Start).unwrap(),
            Command::Dj {
                coordinator: id("RINCON_DEN"),
                action: DjAction::Start
            }
        );
        let play = PlayRequest {
            zone: "kitchen@s1".into(),
            source_uri: "https://open.spotify.com/album/0123456789ABCDEFabcdef?si=q".into(),
            title: Some(" Partita No. 2 ".into()),
        };
        assert_eq!(
            plan_play(&houses, &play).unwrap(),
            Command::Play {
                member: id("RINCON_KIT1"),
                coordinator: id("RINCON_DEN"),
                source_uri: "spotify:album:0123456789ABCDEFabcdef".into(),
                title: Some("Partita No. 2".into()),
            }
        );
    }

    #[test]
    fn room_volume_addresses_the_room_group_volume_the_coordinator() {
        let houses = households();
        let mut req = VolumeRequest {
            zone: "Kitchen@S1".into(),
            volume: Some(25),
            delta: None,
            group: false,
        };
        assert_eq!(
            plan_volume(&houses, &req).unwrap(),
            Command::Volume {
                member: id("RINCON_KIT1"),
                target: id("RINCON_KIT1"),
                scope: VolumeScope::Room,
                change: VolumeChange::Set(25)
            }
        );
        req.group = true;
        req.volume = None;
        req.delta = Some(-10);
        assert_eq!(
            plan_volume(&houses, &req).unwrap(),
            Command::Volume {
                member: id("RINCON_KIT1"),
                target: id("RINCON_DEN"),
                scope: VolumeScope::Group,
                change: VolumeChange::Adjust(-10)
            }
        );
    }

    #[test]
    fn mute_addresses_the_room() {
        let req = MuteRequest {
            zone: "kitchen@s1".into(),
            mute: false,
        };
        assert_eq!(
            plan_mute(&households(), &req).unwrap(),
            Command::Mute {
                target: id("RINCON_KIT1"),
                mute: false
            }
        );
    }

    #[test]
    fn validation_runs_before_resolution() {
        // A bad volume is reported even though the room is also unknown.
        let req = VolumeRequest {
            zone: "Garage".into(),
            volume: Some(400),
            delta: None,
            group: false,
        };
        assert!(
            plan_volume(&households(), &req)
                .unwrap_err()
                .detail
                .contains("0 to 100")
        );
    }

    #[test]
    fn grouping_joins_the_destination_coordinator() {
        let houses = households();
        let req = GroupRequest {
            zone: "Ada's Studio".into(),
            to: "kitchen@s1".into(),
        };
        assert_eq!(
            plan_group(&houses, &req).unwrap(),
            Command::Join {
                member: id("RINCON_STU_L"),
                coordinator: id("RINCON_DEN")
            }
        );
    }

    #[test]
    fn grouping_is_idempotent_and_household_bound() {
        let houses = households();
        let already = GroupRequest {
            zone: "Kitchen@S1".into(),
            to: "Den".into(),
        };
        assert!(matches!(
            plan_group(&houses, &already).unwrap(),
            Command::Nothing { reason } if reason.contains("already plays in Den's group")
        ));
        let across = GroupRequest {
            zone: "Patio".into(),
            to: "Den".into(),
        };
        let err = plan_group(&houses, &across).unwrap_err();
        assert_eq!(
            (err.code, err.status()),
            (ErrorCode::CrossHouseholdGroup, 422)
        );
        assert!(err.detail.contains("different households"), "{err}");
    }

    #[test]
    fn ungroup_leaves_only_when_grouped() {
        let houses = households();
        assert_eq!(
            plan_ungroup(&houses, &zone("Kitchen@S1")).unwrap(),
            Command::Leave {
                member: id("RINCON_KIT1")
            }
        );
        assert!(matches!(
            plan_ungroup(&houses, &zone("Patio")).unwrap(),
            Command::Nothing { reason } if reason.contains("on its own")
        ));
    }

    #[test]
    fn a_set_ungroups_members_first_and_keeps_each_leader_playing() {
        let houses = households();
        let ungroup = |arg: &str| plan_ungroup_set(&houses, &zone(arg)).unwrap();
        let leave = |pid: &str| Command::Leave { member: id(pid) };
        // Everywhere: Kitchen@S1 leaves Den's group; Den plays on, alone.
        assert_eq!(ungroup("everywhere"), [leave("RINCON_KIT1")]);
        // Den alone leaves, so Kitchen@S1 keeps the group (and the music).
        assert_eq!(ungroup("Den"), [leave("RINCON_DEN")]);
        assert_eq!(ungroup("Kitchen@S1"), [leave("RINCON_KIT1")]);
        for (arg, reason) in [
            ("Patio", "Patio already plays on its own"),
            ("all@S2", "each of those rooms already plays on its own"),
        ] {
            assert!(
                matches!(&ungroup(arg)[..], [Command::Nothing { reason: r }] if r == reason),
                "{arg}"
            );
        }
    }

    #[test]
    fn nothing_discovered_is_a_retryable_503() {
        let err = plan_transport(&[], &zone("Den"), TransportAction::Resume).unwrap_err();
        assert_eq!((err.code, err.status()), (ErrorCode::NotReady, 503));
        assert!(err.retryable());
        let err = resolve(&[HouseholdState::default()], "Den").unwrap_err();
        assert!(err.detail.contains("retry"), "{err}");
    }

    #[test]
    fn resolution_failures_keep_core_details() {
        let houses = households();
        let err = plan_dj(&houses, &zone("Kitchen"), DjAction::Skip).unwrap_err();
        assert_eq!((err.code, err.status()), (ErrorCode::AmbiguousRoom, 409));
        assert_eq!(err.suggestions, ["Kitchen@S1", "Kitchen@S2"]);
        let err = plan_dj(&houses, &zone("  "), DjAction::Skip).unwrap_err();
        assert_eq!(err.status(), 422);
    }

    #[test]
    fn a_set_of_rooms_plans_one_command_per_group_or_room() {
        let houses = households();
        let pause = |arg: &str| plan_transport_set(&houses, &zone(arg), TransportAction::Pause);
        let coordinators = |commands: Vec<Command>| -> Vec<String> {
            let mut ids: Vec<String> = commands
                .into_iter()
                .map(|c| match c {
                    Command::Transport {
                        coordinator,
                        action: TransportAction::Pause,
                        ..
                    } => coordinator.0,
                    other => panic!("{other:?}"),
                })
                .collect();
            ids.sort();
            ids
        };
        // Every group of both households, once each: Den's group holds
        // Kitchen@S1, so pausing everywhere pauses it a single time.
        assert_eq!(
            coordinators(pause("everywhere").unwrap()),
            ["RINCON_DEN", "RINCON_KIT2", "RINCON_PATIO", "RINCON_STU_L"]
        );
        // A household qualifier narrows the set; one room is one command.
        assert_eq!(
            coordinators(pause("all@S1").unwrap()),
            ["RINCON_DEN", "RINCON_STU_L"]
        );
        assert_eq!(coordinators(pause("Den").unwrap()), ["RINCON_DEN"]);
        // Mute and room volume reach every room; group volume every group.
        let muted = plan_mute_set(
            &houses,
            &MuteRequest {
                zone: "all".into(),
                mute: true,
            },
        )
        .unwrap();
        assert_eq!(muted.len(), 5, "{muted:?}");
        let louder = |group: bool| {
            plan_volume_set(
                &houses,
                &VolumeRequest {
                    zone: "everywhere".into(),
                    volume: None,
                    delta: Some(5),
                    group,
                },
            )
            .unwrap()
        };
        assert_eq!(louder(false).len(), 5);
        assert_eq!(louder(true).len(), 4);
        // Unknown rooms and an undiscovered house fail as one room would.
        assert_eq!(pause("Attic").unwrap_err().code, ErrorCode::UnknownRoom);
        assert_eq!(
            plan_transport_set(&[], &zone("all"), TransportAction::Pause)
                .unwrap_err()
                .code,
            ErrorCode::NotReady
        );
    }
}
