//! Scenes: named house states to save and come back to.
//!
//! A [`Scene`] records, by room name, how the rooms group, each room's
//! volume and mute, and what each group plays and whether it is playing.
//! [`capture`] saves the house as it is, through the snapshot model.
//! Applying one takes three steps, so a surface can log and undo it like any
//! other action:
//!
//! 1. [`zones`] names the zones the scene touches, for the caller to
//!    snapshot (the action log's before-state);
//! 2. [`plan_apply`] diffs those snapshots against the scene and returns the
//!    fewest ordered ops that get there (none when the house already
//!    matches): regroup, then volumes and mutes, then sources, then play or
//!    pause. It is pure;
//! 3. [`apply`] confirms grouping before playback and isolates failed
//!    dependencies while continuing independent groups. Asked to
//!    fade, it leaves the volumes for last and fades them together, and a
//!    room whose sound starts with the scene fades in from silence.
//!
//! Rooms are named, so a scene survives regrouping and new addresses; a room
//! that is gone (or renamed) is skipped with a note. Household-qualified
//! names and player ids disambiguate duplicate names; ambiguity is an error,
//! never a first-match choice. Captures retain every duplicate room. Rooms
//! in different households can never share a group (S1 and S2 are always separate), so
//! [`check`] rejects such a scene. A captured queue source retains a guarded
//! bookmark into the original queue: its occurrence, position and known play
//! mode. Recall refuses an edited queue or a different coordinator; it never
//! clears or rebuilds queue contents. Opt-in [`capture_with_queue_backups`]
//! saves bounded, replayable queue contents for staged reconstruction after
//! edits or a reboot. The DJ is started through [`SceneHooks`].

use crate::dj_direction::DjDirection;
use crate::fade::Fader;
use crate::favorites::{self, Favorite};
use crate::rooms::{named_room, normalize_room};
use crate::snapshot::{self, SnapshotSource, ZoneSnapshot};
use crate::store::{Store, StoreError, StoredScene};
use crate::{CoreError, HouseholdState, Room, control};
use fsonos_proto::Transport;
use fsonos_types::{PlayerId, TransportState};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

mod execution;
mod layout;
mod line_in;
mod native_tracks;
pub(crate) mod queue;
pub(crate) mod queue_backup;
mod sonos_playlist;
mod sources;
mod targets;
mod tracks;
mod tv;

pub use line_in::LineInReference;
pub use native_tracks::{NativeTrackSelection, SceneNativeTrack};
pub use queue::QueueReference;
pub use queue_backup::{
    MAX_QUEUE_BACKUP_BYTES, MAX_QUEUE_BACKUP_ENTRIES, QueueBackup, QueueBackupEntry,
    QueueRestoration,
};
pub use sonos_playlist::{SonosPlaylistReference, check_playlist_sources};
pub use sources::check_sources;
pub use targets::canonical_room_name;
pub use tracks::{MAX_SCENE_TRACKS, SceneTrack, validate_track_selection};
pub use tv::TvInputReference;

/// The longest scene name.
pub const MAX_NAME: usize = 64;

/// A named house state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    pub groups: Vec<SceneGroup>,
    /// Room name → volume.
    #[serde(default)]
    pub volumes: BTreeMap<String, u8>,
    /// Room name → mute.
    #[serde(default)]
    pub mutes: BTreeMap<String, bool>,
    /// Who saved it, by policy key (`cli`, a tailnet login, ...): applying
    /// it never sets a volume higher than that client may. `None` in a
    /// scene saved before writers were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
}

/// One group of a scene (a room on its own is a group without members).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneGroup {
    /// The room that leads the group.
    pub coordinator: String,
    /// Exactly the other rooms in it. Unlisted rooms currently in this
    /// group are detached; an empty list makes the coordinator's room solo.
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub source: SceneSource,
    /// Playing, or else paused (or stopped); `None` leaves the group's
    /// playback as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playing: Option<bool>,
}

/// What a scene group plays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // one declarative source per saved room group
pub enum SceneSource {
    /// Whatever the group has (its queue, say).
    #[default]
    Keep,
    /// A Sonos favorite, by title. `uri`, when known, tells whether it is
    /// already on.
    Favorite {
        name: String,
        #[serde(default)]
        uri: Option<String>,
    },
    /// A native saved playlist pinned to its original household and title.
    SonosPlaylist { playlist: SonosPlaylistReference },
    /// Exact native occurrences captured from one household's saved playlist.
    SonosPlaylistTracks { selection: NativeTrackSelection },
    /// An exact physical input pinned to its original household and player.
    LineIn { input: LineInReference },
    /// Local TV audio on the retained home-theater room.
    TvInput { input: TvInputReference },
    /// A URI with its DIDL-Lite metadata, or a Spotify track, album or
    /// playlist (`spotify:<kind>:<id>`), played through the household's own
    /// Spotify account.
    Uri {
        uri: String,
        #[serde(default)]
        metadata: String,
    },
    /// A reusable ordered selection, rendered through each target household's
    /// own account. Repeated identities remain separate queue occurrences.
    Tracks { tracks: Vec<SceneTrack> },
    /// A captured occurrence in an unchanged queue on its original player.
    Queue { queue: QueueReference },
    /// A complete, bounded queue copy, reconstructed on its original player.
    QueueBackup { backup: QueueBackup },
    /// The DJ, in `mood`, with an optional reusable steering request.
    Dj {
        #[serde(default)]
        mood: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<DjDirection>,
    },
}

/// Why a scene cannot be saved, found, or applied.
#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    #[error("a scene needs a name of 1 to {MAX_NAME} characters")]
    BadName,
    #[error("{} are in different households, which can never be grouped (S1 and S2 are always separate)", .rooms.join(" and "))]
    CrossHousehold { rooms: Vec<String> },
    #[error("room {0:?} is in more than one group of the scene")]
    RoomTwice(String),
    #[error(
        "more than one saved scene is called {name:?} ignoring case; use distinct names before changing it"
    )]
    AmbiguousName { name: String },
    #[error("no scene named {name:?}; scenes: {}", names(.known))]
    Unknown { name: String, known: Vec<String> },
    #[error("scene {name:?} is unreadable: {why}")]
    Corrupt { name: String, why: String },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Favorite(#[from] favorites::FavoriteError),
}

fn names(known: &[String]) -> String {
    if known.is_empty() {
        "none yet".into()
    } else {
        known.join(", ")
    }
}

/// One step of applying a scene.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // bounded scene plan, preserving the typed direction
pub enum SceneOp {
    /// The room leaves its group for one of its own.
    Leave {
        room: String,
        player: PlayerId,
    },
    /// The room joins the group `coordinator` leads.
    Join {
        room: String,
        player: PlayerId,
        coordinator: PlayerId,
    },
    Volume {
        room: String,
        player: PlayerId,
        level: u8,
    },
    Mute {
        room: String,
        player: PlayerId,
        mute: bool,
    },
    /// Play the favorite titled `name` (this starts playback), or with
    /// `start` false load it paused, ready to resume, without a sound.
    Favorite {
        coordinator: PlayerId,
        name: String,
        start: bool,
    },
    /// Replace the queue with this household-bound native playlist. A false
    /// `start` stages and selects it silently, even when music was playing.
    SonosPlaylist {
        coordinator: PlayerId,
        playlist: SonosPlaylistReference,
        start: bool,
    },
    /// Replace the queue with a saved exact selection of native occurrences.
    SonosPlaylistTracks {
        coordinator: PlayerId,
        selection: NativeTrackSelection,
        start: bool,
    },
    /// Select the saved physical input, without changing either queue. A
    /// false `start` pauses the old source before selecting the input silently.
    LineIn {
        coordinator: PlayerId,
        input: LineInReference,
        start: bool,
    },
    TvInput {
        coordinator: PlayerId,
        input: TvInputReference,
    },
    /// Play `uri` (this starts playback), or with `start` false load it
    /// paused, ready to resume, without a sound.
    Uri {
        coordinator: PlayerId,
        uri: String,
        metadata: String,
        start: bool,
    },
    /// Replace the queue with an exact ordered selection; false `start`
    /// loads the first occurrence silently, ready to resume.
    Tracks {
        coordinator: PlayerId,
        tracks: Vec<SceneTrack>,
        start: bool,
    },
    /// Recall a guarded queue bookmark. `start` is the final playback
    /// intent: false loads it silently, ready to resume.
    Queue {
        coordinator: PlayerId,
        queue: QueueReference,
        start: bool,
    },
    /// Rebuild a saved queue safely, then select its occurrence and time.
    QueueBackup {
        coordinator: PlayerId,
        backup: QueueBackup,
        start: bool,
    },
    /// Start (or steer) the DJ, or prepare it silently when `start` is false.
    Dj {
        coordinator: PlayerId,
        mood: Option<String>,
        direction: Option<DjDirection>,
        start: bool,
    },
    Play {
        coordinator: PlayerId,
    },
    Pause {
        coordinator: PlayerId,
    },
}

impl SceneOp {
    /// Whether this step starts the group's sound: a Play, an audible DJ
    /// start, or a source played rather than loaded.
    #[must_use]
    pub fn starts(&self) -> bool {
        match self {
            Self::Favorite { start, .. }
            | Self::SonosPlaylist { start, .. }
            | Self::SonosPlaylistTracks { start, .. }
            | Self::LineIn { start, .. }
            | Self::Uri { start, .. }
            | Self::Tracks { start, .. }
            | Self::Queue { start, .. }
            | Self::QueueBackup { start, .. }
            | Self::Dj { start, .. } => *start,
            Self::Play { .. } | Self::TvInput { .. } => true,
            Self::Leave { .. }
            | Self::Join { .. }
            | Self::Volume { .. }
            | Self::Mute { .. }
            | Self::Pause { .. } => false,
        }
    }
}

/// The ops that apply a scene, and what was left out, with why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScenePlan {
    pub ops: Vec<SceneOp>,
    pub notes: Vec<String>,
}

/// What applying a scene did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneReport {
    pub done: Vec<SceneOp>,
    pub failed: Vec<(SceneOp, String)>,
    pub notes: Vec<String>,
    /// How many rooms a fade carried to their level.
    pub faded: usize,
}

impl SceneReport {
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty()
    }
}

/// What a scene needs from outside the core.
pub trait SceneHooks {
    /// Record an actual queue-replacing source attempt. Return true to retain
    /// its native completion receipt. A false return still records the attempt
    /// for a surface's whole-action undo barrier, without extra proof reads.
    fn queue_replacement_started(&self, _coordinator: &PlayerId) -> bool {
        false
    }

    /// A successfully completed container or catalog replacement. Failed or
    /// uncertain operations never supply this receipt.
    fn queue_replacement_finished(
        &self,
        _coordinator: &PlayerId,
        _receipt: control::QueueReplacement,
    ) {
    }

    /// A successfully completed durable queue recall. Failed or partial
    /// reconstructions never supply this receipt. A content-identical recall
    /// still reports completion, but cannot publish queue-content undo.
    fn queue_backup_finished(&self, _coordinator: &PlayerId, _receipt: QueueRestoration) {}

    /// Load a previously resolved Spotify artist or show selection through
    /// the final group's own account. Catalog reads belong in the surface's
    /// read-only readiness phase, before any scene write. `households` is the
    /// confirmed layout after this scene's grouping operations, and `start`
    /// is false for an explicitly paused scene.
    fn load_catalog_source(
        &self,
        _households: &[HouseholdState],
        _coordinator: &PlayerId,
        _uri: &str,
        _start: bool,
    ) -> Result<(), String> {
        Err("this scene has no prepared Spotify catalog selection".into())
    }

    /// A surface can retain the selection's original destination across its
    /// readiness phase and intentional regrouping. `Some` is authoritative:
    /// even a refusal never falls back to an unprepared load. With `None`,
    /// the core binds the current confirmed group before loading directly.
    fn load_track_selection(
        &self,
        _households: &[HouseholdState],
        _coordinator: &PlayerId,
        _tracks: &[SceneTrack],
        _start: bool,
    ) -> Option<Result<(), String>> {
        None
    }

    /// Prepare a DJ source using the confirmed layout after scene regrouping.
    /// Group and queue ownership checks must use this snapshot, which may
    /// differ from the inventory that was used to plan the scene. The default
    /// preserves hooks that implement the audible and silent entry points.
    fn prepare_dj(
        &self,
        _households: &[HouseholdState],
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
        start: bool,
    ) -> Result<(), String> {
        if start {
            self.start_dj_with_direction(coordinator, mood, direction)
        } else {
            self.load_dj_with_direction(coordinator, mood, direction)
        }
    }

    /// Start the DJ in the group `coordinator` leads, in `mood`, or steer
    /// the one already playing there.
    fn start_dj(&self, coordinator: &PlayerId, mood: Option<&str>) -> Result<(), String>;

    /// Restore an explicit direction before starting the DJ. Older hooks
    /// continue to support legacy sources, but cannot silently discard a
    /// saved direction (including an explicit return to automatic mode).
    fn start_dj_with_direction(
        &self,
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
    ) -> Result<(), String> {
        if direction.is_some() {
            return Err("this DJ hook cannot restore a saved direction".into());
        }
        self.start_dj(coordinator, mood)
    }

    /// Prepare a resumable DJ queue and direction without starting playback.
    /// A hook that only supports audible starts must explicitly refuse rather
    /// than start music and attempt to pause it afterward.
    fn load_dj_with_direction(
        &self,
        _coordinator: &PlayerId,
        _mood: Option<&str>,
        _direction: Option<&DjDirection>,
    ) -> Result<(), String> {
        Err("this DJ hook cannot prepare a paused session".into())
    }
}

/// For callers without a DJ: a DJ source fails, with why.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;

impl SceneHooks for NoHooks {
    fn start_dj(&self, _: &PlayerId, _: Option<&str>) -> Result<(), String> {
        Err("the DJ is not available here".into())
    }
}

/// How [`apply`] runs.
#[derive(Clone, Copy)]
pub struct ApplyOptions<'a> {
    /// Fade volumes over this long with this fader (else set them at once).
    pub fade: Option<(&'a Fader, Duration)>,
    pub hooks: &'a dyn SceneHooks,
}

impl Default for ApplyOptions<'_> {
    fn default() -> Self {
        Self {
            fade: None,
            hooks: &NoHooks,
        }
    }
}

/// A uniquely named room and its household. Planning first runs `check`,
/// which propagates ambiguity; read-only zone enumeration never guesses.
fn find_room<'a>(
    households: &'a [HouseholdState],
    name: &str,
) -> Option<(usize, &'a HouseholdState, &'a Room)> {
    named_room(households, name)
        .ok()
        .flatten()
        .map(|(i, room)| (i, &households[i], room))
}

/// Whether `room` leads the group it plays in.
fn leads(room: &Room) -> bool {
    room.players.contains(&room.coordinator)
}

/// Keep the actual owner of an already-leading bonded room. A room that
/// must leave another group becomes a coordinator through its primary.
fn planned_coordinator(room: &Room) -> &PlayerId {
    if leads(room) {
        &room.coordinator
    } else {
        &room.primary
    }
}

fn check_name(name: &str) -> Result<(), SceneError> {
    let n = name.trim().chars().count();
    if n == 0 || n > MAX_NAME {
        return Err(SceneError::BadName);
    }
    Ok(())
}

/// Check `scene` against the house as it is: its name, that no room is in
/// two groups, and that each group's rooms share a household. Returns notes
/// for rooms that are gone.
pub fn check(scene: &Scene, households: &[HouseholdState]) -> Result<Vec<String>, SceneError> {
    check_name(&scene.name)?;
    let mut notes = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut players: Vec<(usize, PlayerId)> = Vec::new();
    for g in &scene.groups {
        if let SceneSource::TvInput { input } = &g.source {
            if g.playing == Some(false) {
                return Err(SceneError::Corrupt {
                    name: scene.name.clone(),
                    why: "TV input follows its signal and cannot be loaded paused".into(),
                });
            }
            if let Some((_, lead)) = named_room(households, &g.coordinator)? {
                input.check(households, &lead.primary)?;
                input.check(households, planned_coordinator(lead))?;
            }
        }
        if tv::legacy_uri(&g.source).is_some() {
            return Err(CoreError::TvInputUnavailable(
                "select the room's tv_input scene source".into(),
            )
            .into());
        }
        let source_valid = match &g.source {
            SceneSource::SonosPlaylist { playlist } => playlist.validate(),
            SceneSource::SonosPlaylistTracks { selection } => selection.validate(),
            SceneSource::LineIn { input } => input.validate(),
            SceneSource::Tracks { tracks } => validate_track_selection(tracks),
            SceneSource::Queue { queue } => queue.validate(),
            SceneSource::QueueBackup { backup } => backup.validate(),
            _ => Ok(()),
        };
        source_valid.map_err(|why| SceneError::Corrupt {
            name: scene.name.clone(),
            why,
        })?;
        if let SceneSource::SonosPlaylist { playlist } = &g.source
            && let Some((_, lead)) = named_room(households, &g.coordinator)?
        {
            playlist.check_household(households, &lead.primary)?;
        }
        if let SceneSource::SonosPlaylistTracks { selection } = &g.source
            && let Some((_, lead)) = named_room(households, &g.coordinator)?
        {
            selection.check_household(households, &lead.primary)?;
        }
        if let SceneSource::LineIn { input } = &g.source
            && let Some((_, lead)) = named_room(households, &g.coordinator)?
        {
            input.check_household(households, &lead.primary)?;
        }
        let mut house = None;
        let mut rooms = Vec::new();
        for name in std::iter::once(&g.coordinator).chain(&g.members) {
            let key = normalize_room(name);
            if seen.contains(&key) {
                return Err(SceneError::RoomTwice(name.clone()));
            }
            seen.push(key);
            match named_room(households, name)? {
                None => notes.push(format!("{name} is not in the house now; skipped")),
                Some((i, r)) => {
                    let identity = (i, r.primary.clone());
                    if players.contains(&identity) {
                        return Err(SceneError::RoomTwice(name.clone()));
                    }
                    players.push(identity);
                    rooms.push(r.name.clone());
                    if *house.get_or_insert(i) != i {
                        return Err(SceneError::CrossHousehold { rooms });
                    }
                }
            }
        }
    }
    for name in scene.volumes.keys().chain(scene.mutes.keys()) {
        let note = format!("{name} is not in the house now; skipped");
        if named_room(households, name)?.is_none() && !notes.contains(&note) {
            notes.push(note);
        }
    }
    Ok(notes)
}

/// The zones (coordinators) applying `scene` may change: snapshot these
/// first.
#[must_use]
pub fn zones(scene: &Scene, households: &[HouseholdState]) -> Vec<PlayerId> {
    let mut zones: Vec<PlayerId> = Vec::new();
    let named = scene
        .groups
        .iter()
        .flat_map(|g| std::iter::once(&g.coordinator).chain(&g.members))
        .chain(scene.volumes.keys())
        .chain(scene.mutes.keys());
    for name in named {
        if let Some((_, _, r)) = find_room(households, name)
            && !zones.contains(&r.coordinator)
        {
            zones.push(r.coordinator.clone());
        }
    }
    zones
}

/// The fewest ordered ops that take the house from `snaps` (snapshots of
/// [`zones`]) to `scene`.
pub fn plan_apply(
    scene: &Scene,
    households: &[HouseholdState],
    snaps: &[ZoneSnapshot],
) -> Result<ScenePlan, SceneError> {
    let mut plan = ScenePlan {
        ops: Vec::new(),
        notes: check(scene, households)?,
    };
    plan_groups(scene, households, &mut plan);
    plan_levels(scene, households, snaps, &mut plan);
    plan_sources(scene, households, snaps, &mut plan);
    Ok(plan)
}

/// Establish each declared group's exact membership before changing sound.
fn plan_groups(scene: &Scene, households: &[HouseholdState], plan: &mut ScenePlan) {
    layout::plan(scene, households, plan);
}

/// Volumes and mutes that differ from the snapshots (or are unknown).
fn plan_levels(
    scene: &Scene,
    households: &[HouseholdState],
    snaps: &[ZoneSnapshot],
    plan: &mut ScenePlan,
) {
    let level = |p: &PlayerId| {
        snaps
            .iter()
            .flat_map(|s| &s.levels)
            .find(|l| l.player == *p)
    };
    for (name, &want) in &scene.volumes {
        if let Some((_, _, r)) = find_room(households, name)
            && level(&r.primary).is_none_or(|l| l.volume != want)
        {
            plan.ops.push(SceneOp::Volume {
                room: r.name.clone(),
                player: r.primary.clone(),
                level: want,
            });
        }
    }
    for (name, &want) in &scene.mutes {
        if let Some((_, _, r)) = find_room(households, name)
            && level(&r.primary).is_none_or(|l| l.mute != want)
        {
            plan.ops.push(SceneOp::Mute {
                room: r.name.clone(),
                player: r.primary.clone(),
                mute: want,
            });
        }
    }
}

/// Each group's source, unless it is already on, then play or pause.
fn plan_sources(
    scene: &Scene,
    households: &[HouseholdState],
    snaps: &[ZoneSnapshot],
    plan: &mut ScenePlan,
) {
    for g in &scene.groups {
        let Some((_, _, lead)) = find_room(households, &g.coordinator) else {
            continue;
        };
        // What the lead's group plays now; unknown if it does not lead yet.
        let now = snaps
            .iter()
            .find(|s| leads(lead) && lead.players.contains(&s.coordinator));
        let on_now = now.and_then(|s| match &s.source {
            SnapshotSource::Uri { uri, .. } => Some(uri.as_str()),
            _ => None,
        });
        let coordinator = planned_coordinator(lead).clone();
        let playing_now = now.is_some_and(|s| s.transport_state == TransportState::Playing);
        if let SceneSource::TvInput { input } = &g.source {
            plan.ops.push(SceneOp::TvInput {
                coordinator,
                input: input.clone(),
            });
            continue;
        }
        if let SceneSource::Tracks { tracks } = &g.source {
            plan.ops.push(SceneOp::Tracks {
                coordinator,
                tracks: tracks.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        if let SceneSource::SonosPlaylistTracks { selection } = &g.source {
            plan.ops.push(SceneOp::SonosPlaylistTracks {
                coordinator,
                selection: selection.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        if let SceneSource::SonosPlaylist { playlist } = &g.source {
            plan.ops.push(SceneOp::SonosPlaylist {
                coordinator,
                playlist: playlist.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        if let SceneSource::LineIn { input } = &g.source {
            // Even an already-selected input must still prove its household,
            // capability and audience before caps or other scene writes.
            plan.ops.push(SceneOp::LineIn {
                coordinator,
                input: input.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        if let SceneSource::Queue { queue } = &g.source {
            // Even an apparently unchanged bookmark needs a live reboot and
            // revision check. Execution reports a verified no-op separately.
            plan.ops.push(SceneOp::Queue {
                coordinator,
                queue: queue.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        if let SceneSource::QueueBackup { backup } = &g.source {
            plan.ops.push(SceneOp::QueueBackup {
                coordinator,
                backup: backup.clone(),
                start: g.playing.unwrap_or(playing_now),
            });
            continue;
        }
        // An explicit paused source must never start new music, even if
        // the old source is playing or its state could not be captured.
        // Loading confirms silence before selecting or replacing its source.
        let start = g.playing != Some(false);
        let source = match &g.source {
            SceneSource::Keep
            | SceneSource::Tracks { .. }
            | SceneSource::SonosPlaylist { .. }
            | SceneSource::SonosPlaylistTracks { .. }
            | SceneSource::TvInput { .. }
            | SceneSource::LineIn { .. }
            | SceneSource::Queue { .. }
            | SceneSource::QueueBackup { .. } => None,
            SceneSource::Favorite { name, uri } => (uri.is_none() || on_now != uri.as_deref())
                .then(|| SceneOp::Favorite {
                    coordinator: coordinator.clone(),
                    name: name.clone(),
                    start,
                }),
            SceneSource::Uri { uri, metadata } => {
                // A Spotify track renders as x-sonos-spotify: the same track.
                let same = on_now == Some(uri.as_str())
                    || on_now
                        .and_then(fsonos_proto::didl::spotify_uri_from_renderer_uri)
                        .as_deref()
                        == Some(uri.as_str());
                // Artist and show links are selection requests, not a native
                // renderer source. Resolve them on every recall, including
                // legacy snapshots that retained a bare renderer URI.
                let catalog = matches!(
                    fsonos_proto::didl::SpotifyBare::of(uri),
                    Some(
                        fsonos_proto::didl::SpotifyBare::Artist
                            | fsonos_proto::didl::SpotifyBare::Show
                    )
                );
                (!same || catalog).then(|| SceneOp::Uri {
                    coordinator: coordinator.clone(),
                    uri: uri.clone(),
                    metadata: metadata.clone(),
                    start,
                })
            }
            SceneSource::Dj { mood, direction } => Some(SceneOp::Dj {
                coordinator: coordinator.clone(),
                mood: mood.clone(),
                direction: direction.clone(),
                start,
            }),
        };
        let starts = source.as_ref().is_some_and(SceneOp::starts);
        let playing = source.is_none() && playing_now;
        // A retained source is silent only when its snapshot says so.
        // Buffering, an unknown state or a failed capture must still satisfy
        // an explicit pause. New silent loaders establish inactivity themselves.
        let inactive = if let Some(op) = &source {
            !op.starts()
        } else {
            now.is_some_and(|s| {
                matches!(
                    s.transport_state,
                    TransportState::Paused | TransportState::Stopped
                )
            })
        };
        plan.ops.extend(source);
        match g.playing {
            Some(true) if !starts && !playing => plan.ops.push(SceneOp::Play { coordinator }),
            Some(false) if !inactive => plan.ops.push(SceneOp::Pause { coordinator }),
            // As asked already, or (`None`) left as it is.
            _ => {}
        }
    }
}

/// Run `plan`, confirming group transitions before dependent sound changes.
/// Surfaces call [`check_sources`] before changing caps or invoking this
/// executor, so known missing music cannot partially apply a house scene.
/// Failed dependencies are skipped; independent groups continue. With a fade, volumes
/// go last and together, each room to its own level over the one fade, and a
/// room whose sound starts with the scene fades in from silence.
pub fn apply<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    plan: &ScenePlan,
    options: &ApplyOptions<'_>,
) -> SceneReport {
    execution::apply(t, households, plan, options)
}

/// Known rooms whose volumes an opted-in scene fade may change. Resolve the
/// intended membership before any grouping I/O, so the same rooms can retain
/// their intents throughout slow group confirmation and source preparation.
/// Execution still filters these candidates against the confirmed ready plan.
#[must_use]
pub fn fade_players(households: &[HouseholdState], plan: &ScenePlan) -> Vec<PlayerId> {
    let starts: Vec<_> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            SceneOp::Favorite {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::SonosPlaylist {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::SonosPlaylistTracks {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::TvInput { coordinator, .. }
            | SceneOp::LineIn {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Uri {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Tracks {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Queue {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::QueueBackup {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Dj {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Play { coordinator } => Some(room_primary(households, coordinator)),
            _ => None,
        })
        .collect();
    let mut players = Vec::new();
    for room in households.iter().flat_map(|h| &h.rooms) {
        let explicit = plan.ops.iter().any(|op| {
            matches!(
                op,
                SceneOp::Volume { player, .. }
                    | SceneOp::Mute { player, mute: false, .. }
                    if *player == room.primary
            )
        });
        let leader = leader_after(room, households, plan);
        if (explicit || starts.contains(&leader)) && !players.contains(&room.primary) {
            players.push(room.primary.clone());
        }
    }
    players
}

/// The room that leads this room once the plan has regrouped.
fn leader_after(room: &Room, households: &[HouseholdState], plan: &ScenePlan) -> PlayerId {
    let moved = plan.ops.iter().rev().find_map(|op| match op {
        SceneOp::Join {
            player,
            coordinator,
            ..
        } if *player == room.primary => Some(coordinator.clone()),
        SceneOp::Leave { player, .. } if *player == room.primary => Some(player.clone()),
        _ => None,
    });
    let lead = moved.unwrap_or_else(|| room.coordinator.clone());
    room_primary(households, &lead)
}

fn room_primary(households: &[HouseholdState], player: &PlayerId) -> PlayerId {
    households
        .iter()
        .flat_map(|h| &h.rooms)
        .find(|r| r.players.contains(player))
        .map_or_else(|| player.clone(), |r| r.primary.clone())
}

/// Before a faded scene's sources start: silence the rooms whose sound
/// starts with it, so they fade in rather than start at their full level.
/// Those are the rooms of a group the plan starts (a Play, or a source for a
/// group that isn't playing; one that plays keeps sounding while its source
/// or the DJ's steering changes) and the rooms it unmutes. Each is returned
/// with the level to fade in to: the plan's, or the one it had.
fn silence_starting<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    plan: &ScenePlan,
    fader: &Fader,
    claimed: &[(PlayerId, u64)],
) -> Vec<(PlayerId, u8)> {
    let rooms = || households.iter().flat_map(|h| &h.rooms);
    let mut starts: Vec<PlayerId> = Vec::new();
    for op in &plan.ops {
        match op {
            SceneOp::Play { coordinator } => starts.push(room_primary(households, coordinator)),
            SceneOp::Favorite {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::SonosPlaylist {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::SonosPlaylistTracks {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::TvInput { coordinator, .. }
            | SceneOp::LineIn {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Uri {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Tracks {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Queue {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::QueueBackup {
                coordinator,
                start: true,
                ..
            }
            | SceneOp::Dj {
                coordinator,
                start: true,
                ..
            } => {
                let idle = control::playback(t, households, coordinator)
                    .is_ok_and(|now| now.transport.state != TransportState::Playing);
                if idle {
                    starts.push(room_primary(households, coordinator));
                }
            }
            _ => {}
        }
    }
    let wanted = |player: &PlayerId| {
        plan.ops.iter().find_map(|op| match op {
            SceneOp::Volume {
                player: p, level, ..
            } if p == player => Some(*level),
            _ => None,
        })
    };
    let unmuted = |player: &PlayerId| {
        plan.ops
            .iter()
            .any(|op| matches!(op, SceneOp::Mute { player: p, mute: false, .. } if p == player))
    };
    let mut ins = Vec::new();
    for room in rooms() {
        if !starts.contains(&leader_after(room, households, plan)) && !unmuted(&room.primary) {
            continue;
        }
        // A room discovered only after grouping was not part of this scene's
        // volume intent. It must not be silenced by an older request.
        let Some(claim) = claimed.iter().find(|(player, _)| *player == room.primary) else {
            continue;
        };
        let level =
            wanted(&room.primary).or_else(|| control::volume(t, households, &room.primary).ok());
        let Some(to) = level else {
            continue;
        };
        // Retain the recovery target even when the silence reply is lost:
        // the write may have landed. Every later write uses this same claim.
        ins.push((room.primary.clone(), to));
        let _ = fader.with_claimed(std::slice::from_ref(claim), || {
            control::set_volume(t, households, &room.primary, 0)
        });
    }
    ins
}

/// A faded scene's volumes: every room the plan sets and `ins` (the rooms
/// silenced to fade in), all together, each to its own level. If the fade
/// can't run (a player that doesn't answer), each level is set at once
/// instead, so no room is left part-way.
fn fade_volumes<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    plan: &ScenePlan,
    ins: &[(PlayerId, u8)],
    claimed: &[(PlayerId, u64)],
    (fader, over): (&Fader, Duration),
    report: &mut SceneReport,
) {
    let ops: Vec<&SceneOp> = plan
        .ops
        .iter()
        .filter(|op| matches!(op, SceneOp::Volume { .. }))
        .collect();
    let mut targets: Vec<(PlayerId, u8)> = ops
        .iter()
        .filter_map(|op| match op {
            SceneOp::Volume { player, level, .. } => Some((player.clone(), *level)),
            _ => None,
        })
        .collect();
    // A room silenced to fade in that the plan sets no volume for goes back
    // to the level it had.
    for (player, to) in ins {
        if !targets.iter().any(|(p, _)| p == player) {
            targets.push((player.clone(), *to));
        }
    }
    if targets.is_empty() {
        return;
    }
    match fader.fade_each_claimed(t, households, &targets, claimed, over) {
        Ok(left) => {
            report.faded = targets.len().saturating_sub(left.len());
            report.done.extend(ops.into_iter().cloned());
            for player in &left {
                let room = households
                    .iter()
                    .flat_map(|h| &h.rooms)
                    .find(|r| r.players.contains(player))
                    .map_or(player.0.as_str(), |r| r.name.as_str());
                report.notes.push(format!(
                    "{room}'s fade stopped where its volume was changed meanwhile"
                ));
            }
        }
        Err(_) => {
            for (player, to) in &targets {
                let op = ops
                    .iter()
                    .find(|op| matches!(op, SceneOp::Volume { player: p, .. } if p == player));
                let Some(claim) = claimed.iter().find(|(p, _)| p == player) else {
                    if let Some(op) = op {
                        report.failed.push((
                            SceneOp::clone(op),
                            "volume not changed: this room was not known before the scene started"
                                .into(),
                        ));
                    }
                    continue;
                };
                // A failed room does not acquire another room's newer intent.
                // Hold only this room's step lock across its fallback write.
                let set = fader.with_claimed(std::slice::from_ref(claim), || {
                    control::set_volume(t, households, player, *to)
                });
                match (op, set) {
                    (Some(op), Some(Ok(_))) => report.done.push(SceneOp::clone(op)),
                    (Some(op), Some(Err(e))) => {
                        report.failed.push((SceneOp::clone(op), e.to_string()));
                    }
                    // A room silenced to fade in, still silent: say so.
                    (None, Some(Err(e))) => {
                        let room = households
                            .iter()
                            .flat_map(|h| &h.rooms)
                            .find(|r| r.players.contains(player))
                            .map_or(player.0.as_str(), |r| r.name.as_str());
                        report.notes.push(format!(
                            "{room} was silenced for the fade and couldn't be put back: {e}"
                        ));
                    }
                    (_, None) => {
                        let room = households
                            .iter()
                            .flat_map(|h| &h.rooms)
                            .find(|r| r.players.contains(player))
                            .map_or(player.0.as_str(), |r| r.name.as_str());
                        report.notes.push(format!(
                            "{room}'s fade stopped where its volume was changed meanwhile"
                        ));
                    }
                    (None, Some(Ok(_))) => {}
                }
            }
        }
    }
}

/// Start `uri` on the group `coordinator` leads: a Spotify track, album,
/// playlist, artist, episode or show through the household's own Spotify
/// account (as `play` does), anything else as the renderer URI it is.
fn play_source<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
    hooks: &dyn SceneHooks,
) -> Result<(), CoreError> {
    if uri.starts_with("spotify:track:") {
        return control::play_spotify_track(t, households, coordinator, uri, uri);
    }
    if fsonos_proto::didl::SpotifyBare::of(uri).is_some() {
        return control::play_spotify_bare(t, households, coordinator, uri, uri);
    }
    if let Some(kind) = fsonos_proto::didl::SpotifyContainer::of(uri) {
        if hooks.queue_replacement_started(coordinator) {
            let receipt = control::play_spotify_container_with_receipt(
                t,
                households,
                coordinator,
                kind,
                uri,
                uri,
            )?;
            hooks.queue_replacement_finished(coordinator, receipt);
            return Ok(());
        }
        return control::play_spotify_container(t, households, coordinator, kind, uri, uri);
    }
    control::play_uri(t, households, coordinator, uri, metadata)
}

/// [`play_source`] without the Play: the group is paused first if it
/// plays, then `uri` is selected, ready to resume, and no sound starts.
fn load_source<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
    hooks: &dyn SceneHooks,
) -> Result<(), CoreError> {
    if let Some(kind) = fsonos_proto::didl::SpotifyContainer::of(uri) {
        if hooks.queue_replacement_started(coordinator) {
            let receipt = control::load_spotify_container_with_receipt(
                t,
                households,
                coordinator,
                kind,
                uri,
                uri,
            )?;
            hooks.queue_replacement_finished(coordinator, receipt);
            return Ok(());
        }
        return control::load_spotify_container(t, households, coordinator, kind, uri, uri);
    }
    control::pause_confirmed(t, households, coordinator)?;
    if uri.starts_with("spotify:track:") {
        return control::load_spotify_track(t, households, coordinator, uri, uri);
    }
    if fsonos_proto::didl::SpotifyBare::of(uri).is_some() {
        return control::load_spotify_bare(t, households, coordinator, uri, uri);
    }
    control::load_uri(t, households, coordinator, uri, metadata)
}

#[allow(clippy::too_many_lines)] // one dispatch table for scene operation completion
fn run<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    op: &SceneOp,
    options: &ApplyOptions<'_>,
    favorites: &mut HashMap<usize, Vec<Favorite>>,
) -> Result<bool, String> {
    let s = |e: CoreError| e.to_string();
    match op {
        SceneOp::Leave { player, .. } => control::leave(t, households, player).map_err(s),
        SceneOp::Join {
            player,
            coordinator,
            ..
        } => control::join(t, households, player, coordinator).map_err(s),
        SceneOp::Volume { player, level, .. } => control::set_volume(t, households, player, *level)
            .map(|_| ())
            .map_err(s),
        SceneOp::Mute { player, mute, .. } => {
            control::set_mute(t, households, player, *mute).map_err(s)
        }
        SceneOp::Favorite {
            coordinator,
            name,
            start,
        } => {
            let house = households
                .iter()
                .position(|h| h.player(coordinator).is_some())
                .ok_or_else(|| format!("unknown player {}", coordinator.0))?;
            let list = match favorites.entry(house) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(slot) => {
                    slot.insert(favorites::list(t, households, coordinator).map_err(s)?)
                }
            };
            let favorite = sources::favorite(list, name).map_err(|e| e.to_string())?;
            if favorite.kind == favorites::FavoriteKind::Container
                && options.hooks.queue_replacement_started(coordinator)
            {
                let receipt = if *start {
                    favorites::play_with_receipt(t, households, coordinator, favorite)
                } else {
                    favorites::load_with_receipt(t, households, coordinator, favorite)
                }
                .map_err(|e| e.to_string())?;
                if let Some(receipt) = receipt {
                    options
                        .hooks
                        .queue_replacement_finished(coordinator, receipt);
                }
                return Ok(true);
            }
            let done = if *start {
                favorites::play(t, households, coordinator, favorite)
            } else {
                favorites::load(t, households, coordinator, favorite)
            };
            done.map_err(|e| e.to_string())
        }
        SceneOp::SonosPlaylist {
            coordinator,
            playlist,
            start,
        } => sonos_playlist::recall(t, households, coordinator, playlist, *start, options.hooks),
        SceneOp::SonosPlaylistTracks {
            coordinator,
            selection,
            start,
        } => native_tracks::recall(t, households, coordinator, selection, *start, options.hooks),
        SceneOp::LineIn {
            coordinator,
            input,
            start,
        } => return line_in::recall(t, households, coordinator, input, *start),
        SceneOp::TvInput { coordinator, input } => {
            return input
                .recall(t, households, coordinator)
                .map_err(|error| error.to_string());
        }
        SceneOp::Tracks {
            coordinator,
            tracks,
            start,
        } => tracks::recall(t, households, coordinator, tracks, *start, options.hooks),
        SceneOp::Uri {
            coordinator,
            uri,
            start,
            ..
        } if matches!(
            fsonos_proto::didl::SpotifyBare::of(uri),
            Some(fsonos_proto::didl::SpotifyBare::Artist | fsonos_proto::didl::SpotifyBare::Show)
        ) =>
        {
            options
                .hooks
                .load_catalog_source(households, coordinator, uri, *start)
        }
        SceneOp::Uri {
            coordinator,
            uri,
            metadata,
            start: true,
        } => play_source(t, households, coordinator, uri, metadata, options.hooks).map_err(s),
        SceneOp::Uri {
            coordinator,
            uri,
            metadata,
            start: false,
        } => load_source(t, households, coordinator, uri, metadata, options.hooks).map_err(s),
        SceneOp::Queue {
            coordinator,
            queue,
            start,
        } => {
            return queue::restore(t, households, coordinator, queue, *start);
        }
        SceneOp::QueueBackup {
            coordinator,
            backup,
            start,
        } => {
            if options.hooks.queue_replacement_started(coordinator) {
                let receipt = queue_backup::restore_bound_with_receipt(
                    t,
                    households,
                    coordinator,
                    backup,
                    *start,
                    None,
                )?;
                let changed = receipt.changed;
                options.hooks.queue_backup_finished(coordinator, receipt);
                return Ok(changed);
            }
            return queue_backup::restore(t, households, coordinator, backup, *start);
        }
        SceneOp::Dj {
            coordinator,
            mood,
            direction,
            start,
        } => options.hooks.prepare_dj(
            households,
            coordinator,
            mood.as_deref(),
            direction.as_ref(),
            *start,
        ),
        SceneOp::Play { coordinator } => control::resume(t, households, coordinator).map_err(s),
        // A stream that cannot pause stops (control::pause_at).
        SceneOp::Pause { coordinator } => control::pause(t, households, coordinator).map_err(s),
    }
    .map(|()| true)
}

/// A group the DJ is playing in as a scene is saved, and the mood its
/// steering names (`None`: the time-of-day program picks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayingDj {
    pub coordinator: PlayerId,
    pub mood: Option<String>,
    pub direction: Option<DjDirection>,
}

/// The house as it is now, as a scene called `name`: every group, every
/// room's level, and what each group plays (the DJ where `djs` says it
/// plays, a favorite when the URI is one, a URI, or a guarded queue bookmark).
pub fn capture<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    name: &str,
    djs: &[PlayingDj],
    now: i64,
) -> Result<Scene, SceneError> {
    capture_source(t, households, name, djs, now, false)
}

/// Capture replayable queue contents as well as occurrence, time and mode.
/// Every queue must fit [`MAX_QUEUE_BACKUP_ENTRIES`] and
/// [`MAX_QUEUE_BACKUP_BYTES`]; incomplete or unplayable copies are refused.
/// Existing [`capture`] continues to save queue bookmarks only.
pub fn capture_with_queue_backups<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    name: &str,
    djs: &[PlayingDj],
    now: i64,
) -> Result<Scene, SceneError> {
    capture_source(t, households, name, djs, now, true)
}

fn capture_source<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    name: &str,
    djs: &[PlayingDj],
    now: i64,
    backup_queues: bool,
) -> Result<Scene, SceneError> {
    check_name(name)?;
    let mut scene = Scene {
        name: name.trim().to_string(),
        groups: Vec::new(),
        volumes: BTreeMap::new(),
        mutes: BTreeMap::new(),
        writer: None,
    };
    for (i, household) in households.iter().enumerate() {
        let room_name = |room: &Room| targets::captured_name(households, i, room);
        // Favorites are only a nicer name for a URI: carry on without them.
        let favorites = household
            .groups
            .first()
            .and_then(|g| favorites::list(t, households, &g.coordinator).ok())
            .unwrap_or_default();
        for group in &household.groups {
            let Some(lead) = household
                .rooms
                .iter()
                .find(|r| r.players.contains(&group.coordinator))
            else {
                continue;
            };
            let before_boot = queue::boot(t, households, &group.coordinator)?;
            let snap = snapshot::capture(t, households, &group.coordinator, now)?;
            for level in &snap.levels {
                if let Some(r) = household.rooms.iter().find(|r| r.primary == level.player) {
                    let name = room_name(r)?;
                    scene.volumes.insert(name.clone(), level.volume);
                    scene.mutes.insert(name, level.mute);
                }
            }
            let dj = djs.iter().find(|d| d.coordinator == group.coordinator);
            let source = match (dj, &snap.source) {
                (_, SnapshotSource::Uri { uri, .. }) if crate::tv_input::is_tv_input_uri(uri) => {
                    if !crate::tv_input::is_local_tv_input_uri(uri, &group.coordinator) {
                        return Err(CoreError::TargetChanged(
                            "the TV source is not local to the captured group".into(),
                        )
                        .into());
                    }
                    SceneSource::TvInput {
                        input: TvInputReference::capture(t, households, &group.coordinator)?,
                    }
                }
                (Some(d), _) => SceneSource::Dj {
                    mood: d.mood.clone(),
                    direction: d.direction.clone(),
                },
                (None, SnapshotSource::Uri { uri, .. }) if uri.starts_with("x-rincon-stream:") => {
                    SceneSource::LineIn {
                        input: LineInReference::capture(
                            t,
                            households,
                            &group.coordinator,
                            &PlayerId(uri["x-rincon-stream:".len()..].to_string()),
                        )?,
                    }
                }
                (None, SnapshotSource::Uri { uri, metadata, .. }) => {
                    match favorites
                        .iter()
                        .find(|f| f.uri.as_deref() == Some(uri.as_str()))
                    {
                        Some(f) => SceneSource::Favorite {
                            name: f.title.clone(),
                            uri: Some(uri.clone()),
                        },
                        None => SceneSource::Uri {
                            uri: uri.clone(),
                            metadata: metadata.clone(),
                        },
                    }
                }
                (None, SnapshotSource::Queue { .. }) if backup_queues => {
                    queue_backup::capture(t, households, &snap, before_boot)?
                        .map_or(SceneSource::Keep, |backup| SceneSource::QueueBackup {
                            backup,
                        })
                }
                (None, SnapshotSource::Queue { .. }) => {
                    queue::capture(t, households, &snap, before_boot)?
                        .map_or(SceneSource::Keep, |queue| SceneSource::Queue { queue })
                }
                (None, _) => SceneSource::Keep,
            };
            scene.groups.push(SceneGroup {
                coordinator: room_name(lead)?,
                members: household
                    .rooms
                    .iter()
                    .filter(|r| r.coordinator == group.coordinator && r.primary != lead.primary)
                    .map(room_name)
                    .collect::<Result<_, _>>()?,
                playing: (!matches!(source, SceneSource::TvInput { .. }))
                    .then_some(snap.transport_state == TransportState::Playing),
                source,
            });
        }
    }
    check(&scene, households)?;
    Ok(scene)
}

/// Store `scene` (replacing one of the same name) as of `now`.
pub fn save<S: Store + ?Sized>(store: &mut S, scene: &Scene, now: i64) -> Result<(), SceneError> {
    Ok(store.save_scene(&to_stored(scene, now)?)?)
}

/// Validate and encode the exact row used by an atomic scene change.
pub fn to_stored(scene: &Scene, now: i64) -> Result<StoredScene, SceneError> {
    check_name(&scene.name)?;
    check(scene, &[])?;
    let spec = serde_json::to_string(scene).map_err(|e| SceneError::Corrupt {
        name: scene.name.clone(),
        why: e.to_string(),
    })?;
    Ok(StoredScene {
        name: scene.name.trim().to_string(),
        spec,
        updated: now,
    })
}

/// Decode the same exact row a caller observed, without a second store read.
pub fn from_stored(stored: &StoredScene) -> Result<Scene, SceneError> {
    parse(stored)
}

fn parse(stored: &StoredScene) -> Result<Scene, SceneError> {
    let mut scene: Scene = serde_json::from_str(&stored.spec).map_err(|e| SceneError::Corrupt {
        name: stored.name.clone(),
        why: e.to_string(),
    })?;
    for group in &mut scene.groups {
        if let Some(uri) = tv::legacy_uri(&group.source) {
            group.source = SceneSource::TvInput {
                input: tv::from_legacy(uri)?,
            };
            // A captured TV's transport flag reflected the signal at capture time.
            group.playing = None;
        }
    }
    Ok(scene)
}

/// Observe one saved scene, ignoring ASCII case and surrounding input
/// whitespace. Ambiguous stored spellings fail even when one matches exactly.
/// Retain this exact row when authorizing and later comparing a scene change.
pub fn observe<S: Store + ?Sized>(
    store: &S,
    name: &str,
) -> Result<Option<StoredScene>, SceneError> {
    check_name(name)?;
    let mut matching = store
        .scenes()?
        .into_iter()
        .filter(|scene| scene.name.eq_ignore_ascii_case(name.trim()));
    let found = matching.next();
    if matching.next().is_some() {
        return Err(SceneError::AmbiguousName {
            name: name.trim().to_string(),
        });
    }
    Ok(found)
}

fn stored<S: Store + ?Sized>(store: &S, name: &str) -> Result<StoredScene, SceneError> {
    if let Some(s) = observe(store, name)? {
        return Ok(s);
    }
    Err(SceneError::Unknown {
        name: name.to_string(),
        known: store
            .scenes()?
            .into_iter()
            .map(|scene| scene.name)
            .collect(),
    })
}

/// The scene called `name` (ignoring case).
pub fn load<S: Store + ?Sized>(store: &S, name: &str) -> Result<Scene, SceneError> {
    parse(&stored(store, name)?)
}

/// Every scene, by name, with when it was last saved.
pub fn list<S: Store + ?Sized>(store: &S) -> Result<Vec<(Scene, i64)>, SceneError> {
    store
        .scenes()?
        .iter()
        .map(|s| Ok((parse(s)?, s.updated)))
        .collect()
}

/// Forget the scene called `name` (ignoring case).
pub fn delete<S: Store + ?Sized>(store: &mut S, name: &str) -> Result<(), SceneError> {
    let found = stored(store, name)?;
    store.delete_scene(&found.name)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::MemberLevel;
    use crate::store::MemStore;
    use fsonos_types::ZoneGroup;

    fn pid(s: &str) -> PlayerId {
        PlayerId(s.into())
    }

    /// One household per entry; rooms are named after their (single)
    /// players and grouped as listed, coordinator first.
    fn house(households: &[&[&[&str]]]) -> Vec<HouseholdState> {
        households
            .iter()
            .map(|groups| {
                let mut h = HouseholdState::default();
                for g in *groups {
                    h.groups.push(ZoneGroup {
                        coordinator: pid(g[0]),
                        members: g.iter().map(|m| pid(m)).collect(),
                    });
                    for m in *g {
                        h.rooms.push(Room {
                            name: (*m).into(),
                            primary: pid(m),
                            players: vec![pid(m)],
                            missing: Vec::new(),
                            coordinator: pid(g[0]),
                        });
                    }
                }
                h
            })
            .collect()
    }

    fn group(lead: &str, members: &[&str], source: SceneSource, playing: bool) -> SceneGroup {
        SceneGroup {
            coordinator: lead.into(),
            members: members.iter().map(|m| (*m).into()).collect(),
            source,
            playing: Some(playing),
        }
    }

    fn snap(
        lead: &str,
        members: &[(&str, u8, bool)],
        state: TransportState,
        source: SnapshotSource,
    ) -> ZoneSnapshot {
        ZoneSnapshot {
            household: None,
            coordinator: pid(lead),
            members: members.iter().map(|m| pid(m.0)).collect(),
            levels: members
                .iter()
                .map(|&(p, volume, mute)| MemberLevel {
                    player: pid(p),
                    volume,
                    mute,
                })
                .collect(),
            group_volume: None,
            transport_state: state,
            play_mode: None,
            crossfade: None,
            source,
            captured_at: 0,
        }
    }

    fn radio() -> SnapshotSource {
        SnapshotSource::Uri {
            uri: "x-rincon-mp3radio://radio.example/a".into(),
            metadata: String::new(),
            position_secs: None,
        }
    }

    /// The house of `house(&[&[&["A", "B"], &["C"]]])` playing radio in A+B
    /// and nothing in C, as a scene.
    fn evening() -> Scene {
        Scene {
            name: "Evening".into(),
            groups: vec![
                group(
                    "A",
                    &["B"],
                    SceneSource::Favorite {
                        name: "Radio A".into(),
                        uri: Some("x-rincon-mp3radio://radio.example/a".into()),
                    },
                    true,
                ),
                group("C", &[], SceneSource::Keep, false),
            ],
            volumes: [("A", 30), ("B", 20), ("C", 10)]
                .iter()
                .map(|(r, v)| ((*r).to_string(), *v))
                .collect(),
            mutes: [("A", false), ("B", false), ("C", true)]
                .iter()
                .map(|(r, m)| ((*r).to_string(), *m))
                .collect(),
            writer: None,
        }
    }

    fn evening_snaps() -> Vec<ZoneSnapshot> {
        vec![
            snap(
                "A",
                &[("A", 30, false), ("B", 20, false)],
                TransportState::Playing,
                radio(),
            ),
            snap(
                "C",
                &[("C", 10, true)],
                TransportState::Stopped,
                SnapshotSource::Nothing,
            ),
        ]
    }

    #[test]
    fn nothing_to_do_when_the_house_is_already_in_the_scene() {
        let h = house(&[&[&["A", "B"], &["C"]]]);
        let plan = plan_apply(&evening(), &h, &evening_snaps()).unwrap();
        assert_eq!(plan, ScenePlan::default());
        assert_eq!(zones(&evening(), &h), [pid("A"), pid("C")]);
    }

    #[test]
    fn only_what_differs_is_changed_in_order() {
        // C joined A's group, B is standalone and louder, A is paused on
        // another station.
        let h = house(&[&[&["A", "C"], &["B"]]]);
        let snaps = vec![
            snap(
                "A",
                &[("A", 30, false), ("C", 10, true)],
                TransportState::Paused,
                SnapshotSource::Uri {
                    uri: "x-rincon-mp3radio://radio.example/b".into(),
                    metadata: String::new(),
                    position_secs: None,
                },
            ),
            snap(
                "B",
                &[("B", 45, false)],
                TransportState::Stopped,
                SnapshotSource::Nothing,
            ),
        ];
        let plan = plan_apply(&evening(), &h, &snaps).unwrap();
        assert_eq!(
            plan.ops,
            [
                SceneOp::Leave {
                    room: "C".into(),
                    player: pid("C"),
                },
                SceneOp::Join {
                    room: "B".into(),
                    player: pid("B"),
                    coordinator: pid("A"),
                },
                SceneOp::Volume {
                    room: "B".into(),
                    player: pid("B"),
                    level: 20,
                },
                SceneOp::Favorite {
                    coordinator: pid("A"),
                    name: "Radio A".into(),
                    start: true,
                },
                SceneOp::Pause {
                    coordinator: pid("C"),
                },
            ]
        );
        assert_eq!(zones(&evening(), &h), [pid("A"), pid("B")]);

        // Same station, but stopped: just play. A playing C: just pause.
        let h = house(&[&[&["A", "B"], &["C"]]]);
        let mut snaps = evening_snaps();
        snaps[0].transport_state = TransportState::Stopped;
        snaps[1].transport_state = TransportState::Playing;
        let plan = plan_apply(&evening(), &h, &snaps).unwrap();
        assert_eq!(
            plan.ops,
            [
                SceneOp::Play {
                    coordinator: pid("A"),
                },
                SceneOp::Pause {
                    coordinator: pid("C"),
                },
            ]
        );
    }

    #[test]
    fn a_scene_that_requests_silence_loads_its_new_source_without_starting() {
        let h = house(&[&[&["A", "B"], &["C"]]]);
        let mut scene = evening();
        let b = "x-rincon-mp3radio://radio.example/b";
        scene.groups[1].source = SceneSource::Uri {
            uri: b.into(),
            metadata: String::new(),
        };
        let uri = |start| SceneOp::Uri {
            coordinator: pid("C"),
            uri: b.into(),
            metadata: String::new(),
            start,
        };
        let snaps = |now| {
            let mut snaps = evening_snaps();
            snaps[1].transport_state = now;
            snaps[1].source = radio();
            snaps
        };
        for now in [
            TransportState::Paused,
            TransportState::Stopped,
            TransportState::Playing,
            TransportState::Transitioning,
            TransportState::Unknown,
        ] {
            let plan = plan_apply(&scene, &h, &snaps(now)).unwrap();
            assert_eq!(
                plan.ops,
                [uri(false)],
                "{now:?}: load without Play or a later Pause"
            );
        }
        assert!(!uri(false).starts());
        // A missing snapshot cannot turn a paused scene into a brief start.
        let plan = plan_apply(&scene, &h, &evening_snaps()[..1]).unwrap();
        assert!(plan.ops.contains(&uri(false)), "{:?}", plan.ops);
        assert!(!plan.ops.iter().any(SceneOp::starts), "{:?}", plan.ops);
        // To play, it is played.
        scene.groups[1].playing = Some(true);
        let plan = plan_apply(&scene, &h, &evening_snaps()).unwrap();
        assert_eq!(plan.ops, [uri(true)]);
        assert!(uri(true).starts());
    }

    #[test]
    fn a_lead_that_is_a_member_leaves_first_and_its_rooms_follow() {
        // The scene: B leads C. Now: A leads B and C.
        let h = house(&[&[&["A", "B", "C"]]]);
        let scene = Scene {
            name: "B leads".into(),
            groups: vec![group("B", &["C"], SceneSource::Keep, false)],
            volumes: BTreeMap::new(),
            mutes: BTreeMap::new(),
            writer: None,
        };
        let snaps = [snap(
            "A",
            &[("A", 1, false)],
            TransportState::Stopped,
            SnapshotSource::Nothing,
        )];
        let plan = plan_apply(&scene, &h, &snaps).unwrap();
        assert_eq!(
            plan.ops,
            [
                SceneOp::Leave {
                    room: "B".into(),
                    player: pid("B"),
                },
                SceneOp::Join {
                    room: "C".into(),
                    player: pid("C"),
                    coordinator: pid("B"),
                },
                SceneOp::Pause {
                    coordinator: pid("B"),
                },
            ]
        );
    }

    #[test]
    fn rooms_of_two_households_never_share_a_group() {
        let h = house(&[&[&["A"]], &[&["X"]]]);
        let mut scene = evening();
        scene.groups = vec![group("A", &["X"], SceneSource::Keep, true)];
        let err = plan_apply(&scene, &h, &[]).unwrap_err();
        assert!(matches!(&err, SceneError::CrossHousehold { rooms } if rooms == &["A", "X"]));
        assert_eq!(
            err.to_string(),
            "A and X are in different households, which can never be grouped (S1 and S2 are always separate)"
        );
        scene.groups = vec![
            group("A", &[], SceneSource::Keep, true),
            group("a", &[], SceneSource::Keep, true),
        ];
        assert!(matches!(plan_apply(&scene, &h, &[]), Err(SceneError::RoomTwice(r)) if r == "a"));
    }

    #[test]
    fn rooms_that_are_gone_are_skipped_with_a_note() {
        let h = house(&[&[&["A"]]]);
        let mut scene = evening();
        scene.groups = vec![group("A", &["Attic"], SceneSource::Keep, false)];
        scene.volumes = [("Attic".to_string(), 5), ("a".to_string(), 7)].into();
        scene.mutes.clear();
        let plan = plan_apply(&scene, &h, &[]).unwrap();
        assert_eq!(plan.notes, ["Attic is not in the house now; skipped"]);
        assert_eq!(
            plan.ops,
            [
                SceneOp::Volume {
                    room: "A".into(),
                    player: pid("A"),
                    level: 7,
                },
                SceneOp::Pause {
                    coordinator: pid("A"),
                },
            ],
            "names match ignoring case; unknown levels and playback are reconciled"
        );
    }

    #[test]
    fn scenes_round_trip_through_the_store() {
        let mut store = MemStore::default();
        assert!(matches!(
            load(&store, "evening"),
            Err(SceneError::Unknown { .. })
        ));
        save(&mut store, &evening(), 100).unwrap();
        assert_eq!(load(&store, "  EVENING ").unwrap(), evening());
        let mut later = evening();
        later.volumes.insert("A".into(), 50);
        save(&mut store, &later, 200).unwrap();
        assert_eq!(list(&store).unwrap(), [(later, 200)]);
        let json = store.scene("Evening").unwrap().unwrap().spec;
        assert!(json.contains("\"kind\":\"favorite\""), "{json}");

        let mut bad = evening();
        bad.name = " ".into();
        assert!(matches!(
            save(&mut store, &bad, 1),
            Err(SceneError::BadName)
        ));
        delete(&mut store, "evening").unwrap();
        let err = delete(&mut store, "evening").unwrap_err();
        assert_eq!(
            err.to_string(),
            "no scene named \"evening\"; scenes: none yet"
        );

        // Hand-written specs need only the essentials.
        let minimal: Scene =
            serde_json::from_str(r#"{"name":"Quiet","groups":[{"coordinator":"Den"}]}"#).unwrap();
        assert_eq!(minimal.groups[0].source, SceneSource::Keep);
        assert_eq!(minimal.groups[0].playing, None, "left as it is");
    }

    #[test]
    fn a_kept_group_that_says_nothing_of_playing_is_left_as_it_is() {
        // C plays now; the scene keeps what C has and says nothing of playing.
        let h = house(&[&[&["A", "B"], &["C"]]]);
        let mut snaps = evening_snaps();
        snaps[1].transport_state = TransportState::Playing;
        let mut scene = evening();
        scene.groups[1].playing = None;
        let plan = plan_apply(&scene, &h, &snaps).unwrap();
        assert_eq!(plan, ScenePlan::default(), "C is not paused");
        // Saying paused, it pauses.
        scene.groups[1].playing = Some(false);
        let plan = plan_apply(&scene, &h, &snaps).unwrap();
        assert_eq!(
            plan.ops,
            [SceneOp::Pause {
                coordinator: pid("C")
            }]
        );
    }

    #[test]
    fn retained_sources_require_known_inactivity_to_skip_an_explicit_pause() {
        let h = house(&[&[&["A"]]]);
        let uri = "x-rincon-mp3radio://radio.example/a";
        for source in [
            SceneSource::Keep,
            SceneSource::Uri {
                uri: uri.into(),
                metadata: String::new(),
            },
            SceneSource::Favorite {
                name: "Radio A".into(),
                uri: Some(uri.into()),
            },
        ] {
            let mut scene = Scene {
                name: "Quiet".into(),
                groups: vec![group("A", &[], source, false)],
                volumes: BTreeMap::new(),
                mutes: BTreeMap::new(),
                writer: None,
            };
            for state in [
                TransportState::Playing,
                TransportState::Transitioning,
                TransportState::Unknown,
                TransportState::Paused,
                TransportState::Stopped,
            ] {
                let snaps = [snap("A", &[], state, radio())];
                let plan = plan_apply(&scene, &h, &snaps).unwrap();
                let expected = match state {
                    TransportState::Paused | TransportState::Stopped => Vec::new(),
                    _ => vec![SceneOp::Pause {
                        coordinator: pid("A"),
                    }],
                };
                assert_eq!(plan.ops, expected, "{:?} {state:?}", scene.groups[0].source);
            }
            scene.groups[0].playing = None;
            let unknown = [snap("A", &[], TransportState::Unknown, radio())];
            assert!(plan_apply(&scene, &h, &unknown).unwrap().ops.is_empty());
        }
    }

    #[test]
    fn a_paused_dj_scene_prepares_its_direction_without_start_pause_or_fade_in() {
        let h = house(&[&[&["A"]]]);
        let direction = DjDirection {
            constraints: crate::dj_direction::DjConstraints {
                include_genres: vec!["jazz".into()],
                strict: true,
                ..Default::default()
            },
            for_secs: Some(3_600),
        };
        let mut scene = Scene {
            name: "Ready for later".into(),
            groups: vec![group(
                "A",
                &[],
                SceneSource::Dj {
                    mood: Some("calm".into()),
                    direction: Some(direction.clone()),
                },
                false,
            )],
            volumes: BTreeMap::new(),
            mutes: BTreeMap::new(),
            writer: None,
        };
        let dj = |start| SceneOp::Dj {
            coordinator: pid("A"),
            mood: Some("calm".into()),
            direction: Some(direction.clone()),
            start,
        };
        for state in [
            Some(TransportState::Playing),
            Some(TransportState::Paused),
            Some(TransportState::Stopped),
            Some(TransportState::Transitioning),
            Some(TransportState::Unknown),
            None,
        ] {
            let snaps: Vec<_> = state
                .map(|state| snap("A", &[], state, radio()))
                .into_iter()
                .collect();
            let plan = plan_apply(&scene, &h, &snaps).unwrap();
            assert_eq!(plan.ops, [dj(false)], "{state:?}");
            assert!(!plan.ops[0].starts());
            assert!(fade_players(&h, &plan).is_empty(), "{state:?}");
        }
        for playing in [Some(true), None] {
            scene.groups[0].playing = playing;
            let plan = plan_apply(&scene, &h, &[]).unwrap();
            assert_eq!(plan.ops, [dj(true)], "{playing:?}");
            assert!(plan.ops[0].starts());
            assert_eq!(fade_players(&h, &plan), [pid("A")]);
        }
    }

    #[test]
    fn a_bonded_scenes_sources_and_joins_use_its_owner_while_fades_use_logical_rooms() {
        let mut h = house(&[&[&["A", "B"], &["C"]]]);
        h[0].rooms[0].players.push(pid("A-hidden"));
        h[0].rooms[0].coordinator = pid("A-hidden");
        h[0].rooms[1].coordinator = pid("A-hidden");
        h[0].groups[0].coordinator = pid("A-hidden");
        h[0].groups[0].members.push(pid("A-hidden"));
        let bookmark = QueueReference {
            coordinator: pid("A-hidden"),
            household: None,
            update_id: 1,
            track: 1,
            position_secs: 7,
            play_mode: None,
            crossfade: None,
            boot_seq: None,
        };
        let uri = "x-rincon-mp3radio://example.invalid/radio";
        for (source, expected) in [
            (
                SceneSource::Keep,
                SceneOp::Play {
                    coordinator: pid("A-hidden"),
                },
            ),
            (
                SceneSource::Uri {
                    uri: uri.into(),
                    metadata: String::new(),
                },
                SceneOp::Uri {
                    coordinator: pid("A-hidden"),
                    uri: uri.into(),
                    metadata: String::new(),
                    start: true,
                },
            ),
            (
                SceneSource::Queue {
                    queue: bookmark.clone(),
                },
                SceneOp::Queue {
                    coordinator: pid("A-hidden"),
                    queue: bookmark.clone(),
                    start: true,
                },
            ),
        ] {
            let scene = Scene {
                name: "Bonded".into(),
                groups: vec![group("A", &["C"], source, true)],
                volumes: BTreeMap::new(),
                mutes: BTreeMap::new(),
                writer: None,
            };
            let plan = plan_apply(&scene, &h, &[]).unwrap();
            assert_eq!(
                plan.ops,
                [
                    SceneOp::Leave {
                        room: "B".into(),
                        player: pid("B"),
                    },
                    SceneOp::Join {
                        room: "C".into(),
                        player: pid("C"),
                        coordinator: pid("A-hidden"),
                    },
                    expected,
                ]
            );
            assert_eq!(fade_players(&h, &plan), [pid("A"), pid("C")]);
        }
    }
}
