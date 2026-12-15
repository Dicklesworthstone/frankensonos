//! Scenes on every surface: list, show, save, apply and delete the named
//! house states core keeps ([`fsonos_core::scenes`]), alike over HTTP
//! (`/scenes`), the MCP tools (`list_scenes`, `save_scene`, `apply_scene`)
//! and the CLI (`fsonos scene`). A scene is saved from the house as it is,
//! or written out ([`SceneDefinition`]): its groups, what each plays, and
//! room volumes and mutes, checked against the house as it is saved.
//!
//! Applying is a control call like any other: authorize `apply_scene`,
//! snapshot the zones the scene touches, carry out only the steps the house
//! needs (none when it already matches), with each volume bounded by the
//! house policy, and log the action with its before-state, so `undo` puts the
//! house back as it was. Saving and deleting change only the store: they are
//! logged, but there is nothing on the speakers to undo.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::actions;
use fsonos_core::dj_direction::DjDirection;
use fsonos_core::fade::Fader;
use fsonos_core::favorites;
use fsonos_core::policy::Client;
use fsonos_core::rooms::{known_rooms, named_room, suggest_rooms};
use fsonos_core::scenes::{
    self, ApplyOptions, Scene, SceneError, SceneGroup, SceneHooks, SceneOp, ScenePlan, SceneReport,
    SceneSource,
};
use fsonos_core::store::{Store, StoreError, StoredScene};
use fsonos_core::{CoreError, HouseholdState, Room, control};
use fsonos_types::PlayerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use super::Surface;
use super::queue::QueueTrackInput;
use crate::dj::{DjDirectionDto, DjSpeakers};
use crate::failure::{ErrorCode, Failure, NoteCode};
use crate::guard::{Guard, Note};
use crate::plan::{Command, DjAction, VolumeScope};
use crate::request::VolumeChange;
use crate::source::{is_catalog_source, normalize_source_uri, validate_play_request_source};

mod catalog;
mod dj_direction;
mod dj_start;
mod line_in;
mod native_tracks;
mod queue_undo;
mod retained;
mod sonos_playlist;
mod tracks;
mod tv;

/// A saved scene (`GET /scenes`, `list_scenes`, `fsonos scene show`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneDto {
    pub name: String,
    /// When it was last saved (unix seconds).
    pub saved: i64,
    /// Opaque proof of the exact saved definition, including private metadata.
    /// Empty only for an unsaved local projection or an older daemon response.
    #[serde(default)]
    pub revision: String,
    /// How the rooms group, and what each group plays.
    pub groups: Vec<SceneGroupDto>,
    /// Room → volume (0-100).
    pub volumes: BTreeMap<String, u8>,
    /// Room → muted.
    pub mutes: BTreeMap<String, bool>,
}

/// One group of a scene; a room on its own is a group without members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneGroupDto {
    /// The room that leads the group.
    pub coordinator: String,
    /// The other rooms in it.
    pub members: Vec<String>,
    pub source: SceneSourceDto,
    /// Playing, or else paused or stopped; absent, the group's playback is
    /// left as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playing: Option<bool>,
}

/// What a scene group plays: `keep` (whatever the group has, its queue
/// say), a `favorite` (by `name`), a `uri` (a stream, or a Spotify track,
/// album, playlist, artist, episode or show), a `sonos_playlist` (native id in
/// `name`), the `dj`
/// (with a `mood` and reusable `direction`, if supplied), a captured `queue`
/// reference, a durable `queue_backup`, ordered concrete Spotify `tracks`, or
/// exact native `sonos_playlist_tracks` captured from reviewed playlist occurrences,
/// a physical `line_in` selected by its exact input player in `name`, or
/// `tv_input` for TV audio on the group coordinator.
/// When replacing an observed scene, `saved` with its original group's exact
/// coordinator in `name` retains that group's complete stored source. It needs
/// `expected_revision` and cannot move the source to another physical room.
/// References require the original unchanged queue. Backups retain its
/// ordered contents and can reconstruct them on the original player.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneSourceDto {
    /// Source variant. `saved` retains an original group's private source while
    /// replacing that exact scene revision; supply only `name`, the original
    /// group's exact saved coordinator. It cannot be used to create a scene.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mood: Option<String>,
    /// Selection rules and a relative lifetime to reapply before starting.
    /// An empty direction without a mood returns to automatic steering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<DjDirectionDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<SceneQueueDto>,
    /// Read-only identity pinned from the household catalog when saving a
    /// `sonos_playlist` source. Author with its native id in `name` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<ScenePlaylistDto>,
    /// Read-only physical input identity learned when saving a `line_in`
    /// source. Author with its discovered exact player id in `name` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_in: Option<SceneLineInDto>,
    /// An authored ordered selection of 1–10 concrete Spotify tracks or episodes.
    /// The supplied order and repeated occurrences are retained on every recall.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<QueueTrackInput>>,
    /// Author a frozen native playlist selection by its observed source room,
    /// one-based positions and contents revision. Saved scenes expose their
    /// exact tracks and playlist binding instead of this admission request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<SceneNativeSelectionDto>,
}

/// Read-only playlist selection evidence supplied when authoring a scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneNativeSelectionDto {
    pub zone: String,
    pub positions: Vec<u32>,
    pub expected_revision: String,
}

impl SceneSourceDto {
    /// A concrete selection in its saved order, including repeated occurrences.
    #[must_use]
    pub fn tracks_text(&self) -> Option<String> {
        let tracks = self.tracks.as_ref().filter(|tracks| {
            matches!(self.kind.as_str(), "tracks" | "sonos_playlist_tracks") && !tracks.is_empty()
        })?;
        let names = tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                format!(
                    "{}. {} [{}]",
                    index + 1,
                    track.title.as_deref().unwrap_or(&track.source_uri),
                    track.source_uri
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let origin = self.playlist.as_ref().map_or_else(String::new, |playlist| {
            format!(
                " from {} ({}, household {})",
                playlist.title, playlist.id, playlist.household
            )
        });
        let retained = if self.kind == "sonos_playlist_tracks" {
            "; frozen selection, unchanged by later playlist edits"
        } else {
            ""
        };
        Some(format!(
            "{} selected tracks{origin} in order: {names} (replaces the queue{retained})",
            tracks.len()
        ))
    }
}

/// A native saved playlist, identified independently of titles in other
/// households. Recall uses current contents and refuses a changed title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScenePlaylistDto {
    pub household: String,
    pub id: String,
    pub title: String,
}

impl ScenePlaylistDto {
    #[must_use]
    pub fn text(&self) -> String {
        format!(
            "saved Sonos playlist {} ({}, household {}; replaces the queue)",
            self.title, self.id, self.household
        )
    }
}

impl From<&scenes::SonosPlaylistReference> for ScenePlaylistDto {
    fn from(playlist: &scenes::SonosPlaylistReference) -> Self {
        Self {
            household: playlist.household.0.clone(),
            id: playlist.id.clone(),
            title: playlist.title.clone(),
        }
    }
}

/// A saved physical input. The exact player also identifies a stereo pair's
/// secondary jack; display labels never select another same-named input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneLineInDto {
    pub household: String,
    pub player: String,
    pub room: String,
    pub name: String,
}

impl SceneLineInDto {
    #[must_use]
    pub fn text(&self) -> String {
        format!(
            "line-in {} in {} ({}, household {}; preserves queues)",
            self.name, self.room, self.player, self.household
        )
    }
}

impl From<&scenes::LineInReference> for SceneLineInDto {
    fn from(input: &scenes::LineInReference) -> Self {
        Self {
            household: input.household.0.clone(),
            player: input.player.0.clone(),
            room: input.room.clone(),
            name: input.name.clone(),
        }
    }
}

/// The public summary of a captured queue. `total` identifies a durable
/// backup; its private renderer metadata remains in the scene store.
/// Authored scene definitions cannot supply either kind of captured queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneQueueDto {
    pub coordinator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub household: Option<String>,
    pub update_id: u32,
    /// One-based occurrence, so repeated track URIs remain distinct.
    pub track: u32,
    pub position_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_seq: Option<u32>,
    /// Saved entries, present only when queue contents were backed up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
}

impl SceneQueueDto {
    #[must_use]
    pub fn text(&self) -> String {
        let mode = self
            .play_mode
            .as_ref()
            .map_or_else(String::new, |mode| format!(", {mode}"));
        if let Some(total) = self.total {
            return format!(
                "saved queue backup, {total} entries, track {} at {}:{:02}{mode} (replaces the original player's current queue on recall; bounded queue undo requires a complete verified scene on unchanged groups)",
                self.track,
                self.position_secs / 60,
                self.position_secs % 60,
            );
        }
        format!(
            "original unchanged queue, track {} at {}:{:02}{mode} (queue contents are not saved)",
            self.track,
            self.position_secs / 60,
            self.position_secs % 60,
        )
    }
}

impl From<&scenes::QueueReference> for SceneQueueDto {
    fn from(queue: &scenes::QueueReference) -> Self {
        Self {
            coordinator: queue.coordinator.0.clone(),
            household: queue
                .household
                .as_ref()
                .map(|household| household.0.clone()),
            update_id: queue.update_id,
            track: queue.track,
            position_secs: queue.position_secs,
            play_mode: queue.play_mode.map(|mode| mode.as_str().to_owned()),
            crossfade: queue.crossfade,
            boot_seq: queue.boot_seq,
            total: None,
        }
    }
}

/// Capture the current house, optionally retaining complete queue contents,
/// or save an authored definition using the existing scene fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneSaveRequest {
    /// The revision reviewed before replacing a scene, or `absent` to create
    /// only when no scene of this name exists. Omit for legacy callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    #[serde(default)]
    pub groups: Vec<SceneGroupDefinition>,
    #[serde(default)]
    pub volumes: BTreeMap<String, u8>,
    #[serde(default)]
    pub mutes: BTreeMap<String, bool>,
    /// Capture complete ordinary queues. Cannot accompany an authored scene.
    #[serde(default)]
    pub backup_queues: bool,
}

impl SceneSaveRequest {
    /// Separate authored scenes from capture without reading the household.
    pub fn into_definition(self) -> Result<Option<SceneDefinition>, Failure> {
        let def = SceneDefinition {
            groups: self.groups,
            volumes: self.volumes,
            mutes: self.mutes,
        };
        if def == SceneDefinition::default() {
            return Ok(None);
        }
        if self.backup_queues {
            return Err(Failure::invalid(
                "backup_queues captures the current house and cannot accompany an authored scene",
            ));
        }
        def.validate_sources()?;
        Ok(Some(def))
    }
}

/// What applying a scene did (`POST /scenes/{name}/apply`, `apply_scene`,
/// `fsonos scene apply`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneApplyDto {
    pub scene: String,
    /// What was done, in a sentence.
    pub done: String,
    /// Whether anything was sent to a speaker (false: the house already
    /// matched the scene).
    pub changed: bool,
    /// Whether every step went through.
    pub complete: bool,
    /// The steps carried out, in order.
    pub steps: Vec<String>,
    /// The steps that failed, with why; the rest still ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<SceneStepFailureDto>,
    /// Rooms the scene names that are not in the house now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Volumes the house policy bounded (`VOLUME_CLAMPED`) and steps or fades
    /// it left out (`SKIPPED`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

/// A scene written out rather than saved from the house as it is (the
/// `PUT /scenes/{name}` body, `save_scene`'s `scene`, `fsonos scene save
/// --from`). Rooms are named as the house names them (any case) and must be
/// in it now; `volumes` and `mutes` leave the rooms they don't name alone.
/// Use `Room@S1`, `Room@S2`, `Room@<household id>` or a player id for
/// duplicate names. Explicit household scope is retained in the saved scene.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneDefinition {
    /// How the rooms group, and what each group plays.
    #[serde(default)]
    pub groups: Vec<SceneGroupDefinition>,
    /// Room → volume (0-100).
    #[serde(default)]
    pub volumes: BTreeMap<String, u8>,
    /// Room → muted.
    #[serde(default)]
    pub mutes: BTreeMap<String, bool>,
}

/// One group of a [`SceneDefinition`]; a room on its own is a group without
/// members.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneGroupDefinition {
    /// The room that leads the group.
    pub coordinator: String,
    /// The other rooms in it.
    #[serde(default)]
    pub members: Vec<String>,
    /// What it plays: `keep` (whatever it has; the default), a `favorite`
    /// (`name`), a stream or file `uri` (Spotify plays through a favorite or
    /// the DJ), or the `dj` (`mood`, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SceneSourceDto>,
    /// Playing, or else paused. By default a group with a source other than
    /// `keep` plays, and a `keep` group's playback is left as it is. A `saved`
    /// source instead preserves the original scene's optional playback intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playing: Option<bool>,
}

impl SceneDefinition {
    /// Validate source declarations without discovery or other I/O. Queue
    /// references are captured by the daemon, never accepted as authored data.
    pub fn validate_sources(&self) -> Result<(), Failure> {
        for group in &self.groups {
            if let Some(source) = &group.source
                && source.kind == "tv_input"
            {
                tv::validate(source, group.playing)?;
                continue;
            }
            if let Some(source) = &group.source
                && retained::requested(source)?.is_none()
                && line_in::requested(source)?.is_none()
                && native_tracks::requested(source)?.is_none()
                && sonos_playlist::requested(source)?.is_none()
            {
                source_of(source)?;
            }
        }
        Ok(())
    }

    /// The scene `name` this defines, its rooms named as the house names
    /// them, or why it can't be one (a room not in the house, a source that
    /// can't play, two households in one group).
    fn scene(
        &self,
        name: &str,
        households: &[HouseholdState],
        sources: &BTreeMap<usize, SceneSource>,
    ) -> Result<Scene, Failure> {
        let room =
            |asked: &str| scenes::canonical_room_name(households, asked).map_err(Failure::from);
        let mut groups = Vec::with_capacity(self.groups.len());
        for (index, g) in self.groups.iter().enumerate() {
            let source = match sources.get(&index) {
                Some(source) => source.clone(),
                None => g
                    .source
                    .as_ref()
                    .map(source_of)
                    .transpose()?
                    .unwrap_or_default(),
            };
            let playing = if matches!(source, SceneSource::TvInput { .. }) {
                tv::playback(g.playing)?;
                None
            } else {
                g.playing
                    .or((!matches!(source, SceneSource::Keep)).then_some(true))
            };
            groups.push(SceneGroup {
                coordinator: room(&g.coordinator)?,
                members: g
                    .members
                    .iter()
                    .map(|m| room(m))
                    .collect::<Result<_, _>>()?,
                playing,
                source,
            });
        }
        for (asked, level) in &self.volumes {
            if *level > 100 {
                return Err(Failure::invalid(format!(
                    "the volume for {asked} must be 0 to 100, not {level}"
                )));
            }
        }
        let volumes = scene_settings(households, &self.volumes, "volume")?;
        let mutes = scene_settings(households, &self.mutes, "mute")?;
        let scene = Scene {
            name: name.trim().to_string(),
            groups,
            volumes,
            mutes,
            writer: None,
        };
        scenes::check(&scene, households).map_err(scene_failure)?;
        Ok(scene)
    }
}

fn scene_revision(row: &StoredScene) -> String {
    let mut digest = Sha256::new();
    digest.update(b"frankensonos:scene:v1\0");
    for part in [&row.name, &row.spec] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    digest.update(row.updated.to_be_bytes());
    format!("scene-v1:{:x}", digest.finalize())
}

fn scene_changed() -> Failure {
    Failure::new(
        ErrorCode::ConfigChanged,
        "the saved scene changed after it was read",
    )
    .with_hint("Read the current scene and review the change again. No change was retried.")
}

fn validate_scene_revision(expected: Option<&str>) -> Result<(), Failure> {
    if expected.is_some_and(|revision| {
        revision.trim().is_empty()
            || revision.len() > 4096
            || revision.chars().any(char::is_control)
    }) {
        return Err(Failure::invalid(
            "expected_revision must be the observed scene revision, or absent to create a new scene",
        ));
    }
    Ok(())
}

/// Resolve a persisted reference without aliases, prefixes or first-match
/// fallbacks. This also resolves favorites in their intended household.
fn scene_room<'a>(
    households: &'a [HouseholdState],
    asked: &str,
) -> Result<(usize, &'a Room), Failure> {
    named_room(households, asked)
        .map_err(Failure::from)?
        .ok_or_else(|| {
            Failure::from(CoreError::UnknownRoom {
                name: asked.trim().to_string(),
                known: known_rooms(households),
            })
        })
}

/// Two spellings of the same physical room must not silently overwrite a
/// setting, or cause it to be applied twice with conflicting values.
fn scene_settings<T: Copy>(
    households: &[HouseholdState],
    settings: &BTreeMap<String, T>,
    kind: &str,
) -> Result<BTreeMap<String, T>, Failure> {
    let mut seen = Vec::new();
    let mut canonical = BTreeMap::new();
    for (asked, value) in settings {
        let (i, room) = scene_room(households, asked)?;
        let identity = (i, room.primary.clone());
        if seen.contains(&identity) {
            return Err(Failure::invalid(format!(
                "the scene names room {asked:?} more than once in its {kind} settings"
            )));
        }
        seen.push(identity);
        let name = scenes::canonical_room_name(households, asked).map_err(Failure::from)?;
        canonical.insert(name, *value);
    }
    Ok(canonical)
}

/// What a written-out group plays, or why that can't be a scene's source.
fn source_of(dto: &SceneSourceDto) -> Result<SceneSource, Failure> {
    if dto.line_in.is_some() || dto.kind == "line_in" {
        return Err(Failure::invalid(
            "line-in scene sources must be resolved from their discovered household before saving",
        ));
    }
    if dto.selection.is_some() || dto.kind == "sonos_playlist_tracks" {
        return Err(Failure::invalid(
            "native track scene selections must be resolved from their observed household before saving",
        ));
    }
    if dto.kind == "tracks" {
        return tracks::source(dto);
    }
    if dto.tracks.is_some() {
        return Err(Failure::invalid(
            "only a tracks scene source takes `tracks`",
        ));
    }
    if dto.playlist.is_some() {
        return Err(Failure::invalid(
            "a scene playlist identity cannot be authored; select its native SQ: id in name",
        ));
    }
    if matches!(dto.kind.as_str(), "queue" | "queue_backup") || dto.queue.is_some() {
        return Err(Failure::invalid(
            "queue references and backups can only be captured from the current house",
        )
        .with_hint("Capture without --from or an authored definition; set backup_queues or use scene save --backup-queues to retain queue contents."));
    }
    if dto.direction.is_some() && dto.kind != "dj" {
        return Err(Failure::invalid("only a dj scene source takes `direction`"));
    }
    let needs =
        |field: &str| Failure::invalid(format!("a {} source needs its `{field}`", dto.kind));
    match dto.kind.as_str() {
        "keep" => Ok(SceneSource::Keep),
        "favorite" => {
            let name = dto.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
            Ok(SceneSource::Favorite {
                name: name.ok_or_else(|| needs("name"))?.to_string(),
                uri: None,
            })
        }
        "uri" => {
            let uri = normalize_source_uri(dto.uri.as_deref().ok_or_else(|| needs("uri"))?)?;
            if fsonos_core::tv_input::is_tv_input_uri(&uri) {
                return Err(Failure::invalid(
                    "use the tv_input scene source to select the coordinator's TV input",
                ));
            }
            validate_play_request_source(&uri)?;
            Ok(SceneSource::Uri {
                uri,
                metadata: String::new(),
            })
        }
        "dj" => {
            let (mood, direction) = match &dto.direction {
                Some(direction) => {
                    let (mood, direction) = direction.normalized(dto.mood.as_deref())?;
                    (mood, Some(DjDirection::from(&direction)))
                }
                None => (dto.mood.clone(), None),
            };
            Ok(SceneSource::Dj { mood, direction })
        }
        other => Err(Failure::invalid(format!(
            "no resolved scene source {other:?}: use keep, favorite, sonos_playlist, sonos_playlist_tracks, line_in, tv_input, uri, tracks or dj"
        ))),
    }
}

/// `POST /scenes/{name}/apply` body (`apply_scene`): with `fade_secs`, the
/// scene's volumes ramp there over that long (1-60 s) instead of at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneApplyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_secs: Option<u32>,
}

/// Recall options for clients that reviewed a particular saved definition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneRecallRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_secs: Option<u32>,
    /// Exact saved revision returned by the scene read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
}

/// A step of applying a scene that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneStepFailureDto {
    pub step: String,
    pub error: String,
}

/// What deleting a scene did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneDeletedDto {
    pub deleted: String,
    pub done: String,
}

/// Delete only the saved definition that was reviewed. An absent body keeps
/// older callers compatible while still fencing changes during this call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneDeleteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
}

impl SceneDto {
    #[must_use]
    pub fn new(scene: &Scene, saved: i64) -> Self {
        Self {
            name: scene.name.clone(),
            saved,
            revision: String::new(),
            groups: scene
                .groups
                .iter()
                .map(|g| SceneGroupDto {
                    coordinator: g.coordinator.clone(),
                    members: g.members.clone(),
                    source: SceneSourceDto::from(&g.source),
                    playing: g.playing,
                })
                .collect(),
            volumes: scene.volumes.clone(),
            mutes: scene.mutes.clone(),
        }
    }

    fn from_stored(row: &StoredScene) -> Result<Self, SceneError> {
        let scene = scenes::from_stored(row)?;
        Ok(Self {
            revision: scene_revision(row),
            ..Self::new(&scene, row.updated)
        })
    }
}

impl From<&SceneSource> for SceneSourceDto {
    fn from(source: &SceneSource) -> Self {
        let dto = |kind: &str| Self {
            kind: kind.to_string(),
            name: None,
            uri: None,
            mood: None,
            direction: None,
            queue: None,
            playlist: None,
            line_in: None,
            tracks: None,
            selection: None,
        };
        match source {
            SceneSource::Keep => dto("keep"),
            SceneSource::TvInput { .. } => dto("tv_input"),
            SceneSource::Favorite { name, uri } => Self {
                name: Some(name.clone()),
                uri: uri.clone(),
                ..dto("favorite")
            },
            SceneSource::SonosPlaylist { playlist } => Self {
                name: Some(playlist.id.clone()),
                playlist: Some(ScenePlaylistDto::from(playlist)),
                ..dto("sonos_playlist")
            },
            SceneSource::SonosPlaylistTracks { selection } => Self {
                name: Some(selection.playlist.id.clone()),
                playlist: Some(ScenePlaylistDto::from(&selection.playlist)),
                tracks: Some(
                    selection
                        .tracks
                        .iter()
                        .map(|track| QueueTrackInput {
                            source_uri: track.uri.clone(),
                            title: (!track.title.trim().is_empty()).then(|| track.title.clone()),
                        })
                        .collect(),
                ),
                ..dto("sonos_playlist_tracks")
            },
            SceneSource::LineIn { input } => Self {
                name: Some(input.player.0.clone()),
                line_in: Some(SceneLineInDto::from(input)),
                ..dto("line_in")
            },
            SceneSource::Uri { uri, .. } => Self {
                uri: Some(uri.clone()),
                ..dto("uri")
            },
            SceneSource::Tracks { tracks } => Self {
                tracks: Some(
                    tracks
                        .iter()
                        .map(|track| QueueTrackInput {
                            source_uri: track.source_uri.clone(),
                            title: track.title.clone(),
                        })
                        .collect(),
                ),
                ..dto("tracks")
            },
            SceneSource::Dj { mood, direction } => Self {
                mood: mood.clone(),
                direction: direction.as_ref().map(DjDirectionDto::from),
                ..dto("dj")
            },
            SceneSource::Queue { queue } => Self {
                queue: Some(SceneQueueDto::from(queue)),
                ..dto("queue")
            },
            SceneSource::QueueBackup { backup } => Self {
                queue: Some(SceneQueueDto {
                    total: Some(u32::try_from(backup.entries.len()).unwrap_or(u32::MAX)),
                    ..SceneQueueDto::from(&backup.reference)
                }),
                ..dto("queue_backup")
            },
        }
    }
}

/// The failure a surface reports for `err`.
#[must_use]
pub fn scene_failure(err: SceneError) -> Failure {
    let detail = err.to_string();
    match err {
        SceneError::BadName | SceneError::RoomTwice(_) => Failure::invalid(detail),
        SceneError::CrossHousehold { .. } => Failure::new(ErrorCode::CrossHouseholdGroup, detail)
            .with_hint(
                "Save the scene again from the house as it is now; S1 and S2 rooms can never \
                 share a group.",
            ),
        SceneError::Unknown { name, known } => {
            let nearest = suggest_rooms(&name, &known);
            Failure::new(ErrorCode::UnknownScene, detail).with_suggestions(if nearest.is_empty() {
                known
            } else {
                nearest
            })
        }
        SceneError::AmbiguousName { .. } => Failure::new(ErrorCode::ConfigChanged, detail)
            .with_hint("Resolve the duplicate saved names before changing this scene."),
        SceneError::Corrupt { .. } => Failure::new(ErrorCode::Internal, detail)
            .with_hint("Save the scene again (fsonos scene save), or delete it."),
        SceneError::Store(e) => store_failure(&e),
        SceneError::Core(e) => Failure::from(e),
        SceneError::Favorite(e) => Failure::from(e),
    }
}

/// Store errors can carry a DB path or engine internals: they go to the log,
/// not to the caller.
fn store_failure(err: &StoreError) -> Failure {
    tracing::warn!("scene store: {err}");
    Failure::new(ErrorCode::Internal, "internal error")
}

/// The room `player` belongs to, for the steps a caller reads.
fn room_of(households: &[HouseholdState], player: &PlayerId) -> String {
    households
        .iter()
        .flat_map(|h| &h.rooms)
        .find(|r| r.primary == *player || r.players.contains(player))
        .and_then(|r| {
            scenes::canonical_room_name(households, &r.name)
                .or_else(|_| scenes::canonical_room_name(households, &r.primary.0))
                .ok()
        })
        .unwrap_or_else(|| player.0.clone())
}

/// `op` in words.
fn describe(households: &[HouseholdState], op: &SceneOp) -> String {
    let room = |p: &PlayerId| room_of(households, p);
    match op {
        SceneOp::Leave { player, .. } => format!("{} leaves its group", room(player)),
        SceneOp::Join {
            player,
            coordinator,
            ..
        } => format!("{} joins {}", room(player), room(coordinator)),
        SceneOp::Volume { player, level, .. } => format!("{} volume {level}", room(player)),
        SceneOp::Mute { player, mute, .. } => {
            format!(
                "{} {}",
                room(player),
                if *mute { "muted" } else { "unmuted" }
            )
        }
        SceneOp::Favorite {
            coordinator,
            name,
            start: true,
        } => format!("{} plays the favorite {name}", room(coordinator)),
        SceneOp::Favorite {
            coordinator,
            name,
            start: false,
        } => format!(
            "{} has the favorite {name} ready, paused",
            room(coordinator)
        ),
        SceneOp::SonosPlaylist {
            coordinator,
            playlist,
            start,
        } => format!(
            "{} {} saved Sonos playlist {} ({}){}",
            room(coordinator),
            if *start { "plays" } else { "loads" },
            playlist.title,
            playlist.id,
            if *start {
                ""
            } else {
                " ready without playback"
            },
        ),
        SceneOp::SonosPlaylistTracks {
            coordinator,
            selection,
            start,
        } => format!(
            "{} {} {} saved native track(s) from {} ({}) in their exact order{}",
            room(coordinator),
            if *start { "plays" } else { "loads" },
            selection.tracks.len(),
            selection.playlist.title,
            selection.playlist.id,
            if *start {
                ""
            } else {
                " ready without playback"
            },
        ),
        SceneOp::TvInput { coordinator, .. } => format!("{} selects TV audio", room(coordinator)),
        SceneOp::LineIn {
            coordinator,
            input,
            start,
        } => format!(
            "{} {} line-in {} in {} ({}){}",
            room(coordinator),
            if *start { "plays" } else { "loads" },
            input.name,
            input.room,
            input.player.0,
            if *start {
                ""
            } else {
                " ready without playback"
            },
        ),
        SceneOp::Uri {
            coordinator,
            uri,
            start: true,
            ..
        } => format!("{} plays {uri}", room(coordinator)),
        SceneOp::Uri {
            coordinator,
            uri,
            start: false,
            ..
        } => format!("{} has {uri} ready, paused", room(coordinator)),
        SceneOp::Dj {
            coordinator,
            mood,
            direction,
            start,
        } => {
            let detail = direction
                .as_ref()
                .map(|direction| DjDirectionDto::from(direction).summary(mood.as_deref()))
                .or_else(|| mood.clone());
            let action = if *start { "starts" } else { "loads" };
            let state = if *start {
                ""
            } else {
                " ready without playback"
            };
            match detail {
                Some(detail) => {
                    format!("{} {action} the DJ ({detail}){state}", room(coordinator))
                }
                None => format!("{} {action} the DJ{state}", room(coordinator)),
            }
        }
        SceneOp::Tracks {
            coordinator,
            tracks,
            start,
        } => format!(
            "{} {} {} selected track(s) in the supplied order{}",
            room(coordinator),
            if *start { "plays" } else { "loads" },
            tracks.len(),
            if *start {
                ""
            } else {
                " ready without playback"
            },
        ),
        SceneOp::Queue {
            coordinator,
            queue,
            start,
        } => format!(
            "{} recalls queue track {} at {}:{:02}, {}",
            room(coordinator),
            queue.track,
            queue.position_secs / 60,
            queue.position_secs % 60,
            if *start {
                "playing"
            } else {
                "ready without playback"
            },
        ),
        SceneOp::QueueBackup {
            coordinator,
            backup,
            start,
        } => format!(
            "{} restores {} saved queue entries, track {} at {}:{:02}, {}",
            room(coordinator),
            backup.entries.len(),
            backup.reference.track,
            backup.reference.position_secs / 60,
            backup.reference.position_secs % 60,
            if *start {
                "playing"
            } else {
                "ready without playback"
            },
        ),
        SceneOp::Play { coordinator } => format!("{} plays", room(coordinator)),
        SceneOp::Pause { coordinator } => format!("{} pauses", room(coordinator)),
    }
}

/// What applying the scene `scene` did, as the surfaces show it.
fn applied(
    scene: &str,
    households: &[HouseholdState],
    report: SceneReport,
    notes: Vec<Note>,
) -> SceneApplyDto {
    let steps: Vec<String> = report
        .done
        .iter()
        .map(|op| describe(households, op))
        .collect();
    let failed: Vec<SceneStepFailureDto> = report
        .failed
        .iter()
        .map(|(op, error)| SceneStepFailureDto {
            step: describe(households, op),
            error: error.clone(),
        })
        .collect();
    let mut done = if failed.is_empty() {
        format!("applied scene {scene} ({} step(s))", steps.len())
    } else {
        format!(
            "applied scene {scene} in part: {} step(s) done, {} failed",
            steps.len(),
            failed.len()
        )
    };
    if !report.notes.is_empty() {
        let _ = write!(done, "; {}", report.notes.join("; "));
    }
    SceneApplyDto {
        scene: scene.to_string(),
        done,
        changed: !report.done.is_empty(),
        complete: failed.is_empty(),
        steps,
        failed,
        skipped: report.notes,
        notes,
    }
}

/// External scene sources prepared through the surface's catalog and DJ.
struct SceneDj<'a> {
    surface: &'a Surface,
    households: &'a [HouseholdState],
    /// Who applies the scene: the session's starter.
    client: &'a Client,
    catalog: &'a catalog::Prepared,
    queues: &'a queue_undo::Recording,
}

impl<'a> SceneDj<'a> {
    fn new(
        surface: &'a Surface,
        households: &'a [HouseholdState],
        client: &'a Client,
        catalog: &'a catalog::Prepared,
        queues: &'a queue_undo::Recording,
    ) -> Self {
        Self {
            surface,
            households,
            client,
            catalog,
            queues,
        }
    }
}

impl SceneHooks for SceneDj<'_> {
    fn queue_replacement_started(&self, coordinator: &PlayerId) -> bool {
        self.queues.started(coordinator)
    }

    fn queue_replacement_finished(
        &self,
        coordinator: &PlayerId,
        receipt: control::QueueReplacement,
    ) {
        self.queues.finished(coordinator, receipt);
    }

    fn queue_backup_finished(&self, coordinator: &PlayerId, receipt: scenes::QueueRestoration) {
        self.queues.restored(coordinator, receipt);
    }

    fn load_catalog_source(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
        uri: &str,
        start: bool,
    ) -> Result<(), String> {
        let receipt = self.catalog.load(
            self.surface,
            households,
            coordinator,
            uri,
            start,
            self.queue_replacement_started(coordinator),
        )?;
        if let Some(receipt) = receipt {
            self.queue_replacement_finished(coordinator, receipt);
        }
        Ok(())
    }

    fn load_track_selection(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
        tracks: &[scenes::SceneTrack],
        start: bool,
    ) -> Option<Result<(), String>> {
        Some((|| {
            let receipt = self.catalog.load_tracks(
                self.surface,
                households,
                coordinator,
                tracks,
                start,
                self.queue_replacement_started(coordinator),
            )?;
            if let Some(receipt) = receipt {
                self.queue_replacement_finished(coordinator, receipt);
            }
            Ok(())
        })())
    }

    fn start_dj(&self, coordinator: &PlayerId, mood: Option<&str>) -> Result<(), String> {
        self.start_dj_with_direction(coordinator, mood, None)
    }

    fn start_dj_with_direction(
        &self,
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
    ) -> Result<(), String> {
        self.prepare_dj_at(self.households, coordinator, mood, direction, true)
    }

    fn load_dj_with_direction(
        &self,
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
    ) -> Result<(), String> {
        self.prepare_dj_at(self.households, coordinator, mood, direction, false)
    }

    fn prepare_dj(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
        start: bool,
    ) -> Result<(), String> {
        self.prepare_dj_at(households, coordinator, mood, direction, start)
    }
}

impl SceneDj<'_> {
    fn prepare_dj_at(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
        mood: Option<&str>,
        direction: Option<&DjDirection>,
        start: bool,
    ) -> Result<(), String> {
        let s = self.surface;
        let dj = s.dj.as_deref().ok_or("this surface runs no DJ")?;
        let steer = dj_start::steering(s, mood, direction).map_err(|failure| failure.detail)?;
        let at = DjSpeakers {
            transport: &*s.transport,
            households,
            coordinator,
        };
        let started = s.with_dj_store(|store| {
            if let Some(steer) = &steer
                && let Err(refused) = dj.steer(at, store, steer, &*s.clock)
            {
                return Ok(Err(refused));
            }
            let was_feeding = dj.feeds(coordinator);
            let started = if start {
                dj.act_as(at, store, DjAction::Start, &*s.clock, self.client)
            } else {
                dj.load_as(at, store, &*s.clock, self.client)
            };
            if started.is_ok() || (!was_feeding && dj.feeds(coordinator)) {
                s.dj_starters.started(coordinator, self.client);
            }
            Ok(started)
        });
        match started {
            Ok(Some(Ok(_))) => Ok(()),
            Ok(Some(Err(f))) | Err(f) => Err(f.detail),
            Ok(None) => Err("the DJ needs the daemon's store".into()),
        }
    }
}

impl Surface {
    /// Run `f` on the store the action log keeps, which holds the scenes.
    fn scene_store<R>(
        &self,
        f: impl FnOnce(&mut dyn Store) -> Result<R, SceneError>,
    ) -> Result<R, Failure> {
        let Some(log) = &self.log else {
            return Err(Failure::new(
                ErrorCode::NotImplemented,
                "scenes need the daemon's store, which this surface does not keep",
            )
            .with_hint("Set a data directory (FSONOS_DATA_DIR), or ask the daemon."));
        };
        let mut store = log
            .store
            .lock()
            .map_err(|_| Failure::new(ErrorCode::Internal, "store poisoned"))?;
        f(&mut **store).map_err(scene_failure)
    }

    /// The households, or `NOT_READY` when no room answered.
    fn scene_house(&self) -> Result<Vec<HouseholdState>, Failure> {
        let households = self.households()?;
        if households.iter().all(|h| h.rooms.is_empty()) {
            return Err(Failure::new(ErrorCode::NotReady, "no Sonos rooms answered"));
        }
        Ok(households)
    }

    /// Every saved scene, by name (`list_scenes`, read-only).
    pub fn scenes(&self, client: &Client) -> Result<Vec<SceneDto>, Failure> {
        self.guard(client).authorize("list_scenes", true)?;
        self.scene_store(|store| store.scenes()?.iter().map(SceneDto::from_stored).collect())
    }

    /// The scene called `name`, ignoring case (`get_scene`, read-only).
    pub fn scene(&self, client: &Client, name: &str) -> Result<SceneDto, Failure> {
        self.guard(client).authorize("get_scene", true)?;
        self.scene_store(|store| {
            let Some(row) = scenes::observe(store, name)? else {
                return Err(SceneError::Unknown {
                    name: name.to_string(),
                    known: store.scenes()?.into_iter().map(|row| row.name).collect(),
                });
            };
            SceneDto::from_stored(&row)
        })
    }

    /// Bind authorization and the caller's review to one exact stored row,
    /// retained across capture or source resolution until the atomic write.
    fn observe_scene_change(
        &self,
        client: &Client,
        tool: &str,
        name: &str,
        expected_revision: Option<&str>,
    ) -> Result<Option<StoredScene>, Failure> {
        validate_scene_revision(expected_revision)?;
        let row = self.scene_store(|store| scenes::observe(store, name))?;
        if let Some(row) = &row {
            // An unreadable legacy scene remains the owner's to repair/delete.
            let writer = match scenes::from_stored(row) {
                Ok(scene) => scene.writer,
                Err(SceneError::Corrupt { .. }) => None,
                Err(error) => return Err(scene_failure(error)),
            };
            self.authorize_change(
                client,
                tool,
                &format!("the scene {:?}", row.name),
                writer.as_deref(),
            )?;
        }
        if let Some(expected) = expected_revision
            && !match &row {
                Some(row) => expected == scene_revision(row),
                None => expected == "absent",
            }
        {
            return Err(scene_changed());
        }
        Ok(row)
    }

    /// Capture or author a scene, optionally bound to its reviewed revision.
    pub fn save_scene_with(
        &self,
        client: &Client,
        name: &str,
        request: &SceneSaveRequest,
    ) -> Result<SceneDto, Failure> {
        let expected_revision = request.expected_revision.as_deref();
        match request.clone().into_definition()? {
            Some(def) => self.save_scene_from_revision(client, name, &def, expected_revision),
            None => self.capture_scene(client, name, request.backup_queues, expected_revision),
        }
    }

    /// Save the house as it is now as the scene `name`, replacing one of
    /// that name (`save_scene`).
    pub fn save_scene(&self, client: &Client, name: &str) -> Result<SceneDto, Failure> {
        self.capture_scene(client, name, false, None)
    }

    /// Capture complete ordinary queues so recall can reconstruct them after
    /// edits or restarts. Saving still performs no speaker writes.
    pub fn save_scene_with_queue_backups(
        &self,
        client: &Client,
        name: &str,
    ) -> Result<SceneDto, Failure> {
        self.capture_scene(client, name, true, None)
    }

    fn capture_scene(
        &self,
        client: &Client,
        name: &str,
        backup_queues: bool,
        expected_revision: Option<&str>,
    ) -> Result<SceneDto, Failure> {
        let tool = "save_scene";
        self.authorize_logged(client, tool)?;
        let _configuration = self
            .dj_configuration_gate
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A bad name fails before the speakers are read.
        let length = name.trim().chars().count();
        if length == 0 || length > scenes::MAX_NAME {
            return Err(scene_failure(SceneError::BadName));
        }
        let observed = self.observe_scene_change(client, tool, name, expected_revision)?;
        let households = self.scene_house()?;
        let now = self.now();
        let djs = dj_direction::capture(self, &households)?;
        let scene = if backup_queues {
            scenes::capture_with_queue_backups(&*self.transport, &households, name, &djs, now)
        } else {
            scenes::capture(&*self.transport, &households, name, &djs, now)
        }
        .map_err(|e| self.explain(scene_failure(e)))?;
        self.store_scene(client, tool, &scene, observed.as_ref())
    }

    /// Save `def` as the scene `name` (`save_scene` with a scene): checked
    /// against the house as it is now, each favorite or native playlist found
    /// in its group's household, rather than captured from the speakers.
    pub fn save_scene_from(
        &self,
        client: &Client,
        name: &str,
        def: &SceneDefinition,
    ) -> Result<SceneDto, Failure> {
        self.save_scene_from_revision(client, name, def, None)
    }

    fn save_scene_from_revision(
        &self,
        client: &Client,
        name: &str,
        def: &SceneDefinition,
        expected_revision: Option<&str>,
    ) -> Result<SceneDto, Failure> {
        let tool = "save_scene";
        self.authorize_logged(client, tool)?;
        let _configuration = self
            .dj_configuration_gate
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let length = name.trim().chars().count();
        if length == 0 || length > scenes::MAX_NAME {
            return Err(scene_failure(SceneError::BadName));
        }
        if *def == SceneDefinition::default() {
            return Err(
                Failure::invalid("the scene written out names no group, volume or mute").with_hint(
                    "Name at least one, or leave the scene out to save the house as it is.",
                ),
            );
        }
        def.validate_sources()?;
        let observed = self.observe_scene_change(client, tool, name, expected_revision)?;
        retained::require_revision(def, expected_revision)?;
        let households = self.scene_house()?;
        let retained = retained::resolve(def, observed.as_ref(), &households)?;
        let mut sources: BTreeMap<_, _> = sonos_playlist::resolve(self, def, &households)?
            .into_iter()
            .map(|(index, playlist)| (index, SceneSource::SonosPlaylist { playlist }))
            .collect();
        sources.extend(native_tracks::resolve(self, def, &households)?);
        sources.extend(line_in::resolve(self, def, &households)?);
        for (index, group) in def.groups.iter().enumerate() {
            if group
                .source
                .as_ref()
                .is_some_and(|source| source.kind == "tv_input")
            {
                sources.insert(index, tv::resolve(self, &households, &group.coordinator)?);
            }
        }
        sources.extend(
            retained
                .iter()
                .map(|(index, group)| (*index, group.source.clone())),
        );
        let mut scene = def.scene(name, &households, &sources)?;
        for (index, group) in scene.groups.iter_mut().enumerate() {
            if let Some(saved) = retained.get(&index) {
                // A retained source is not resolved from a later favorite or
                // catalog, and an omitted intent keeps its original semantics.
                if !matches!(saved.source, SceneSource::TvInput { .. }) {
                    group.playing = def.groups[index].playing.or(saved.playing);
                }
                continue;
            }
            if let SceneSource::Dj {
                mood: Some(mood), ..
            } = &mut group.source
            {
                *mood = self.scene_mood(mood)?;
                continue;
            }
            let SceneSource::Favorite { name, uri } = &mut group.source else {
                continue;
            };
            let (_, lead) = scene_room(&households, &group.coordinator)?;
            let found = favorites::list(&*self.transport, &households, &lead.primary)
                .map_err(Failure::from)
                .inspect_err(|f| self.notice(f))?;
            let favorite = favorites::find(&found, name)?;
            if favorite
                .uri
                .as_deref()
                .is_some_and(fsonos_core::tv_input::is_tv_input_uri)
            {
                return Err(Failure::invalid(
                    "select the tv_input scene source to save a TV input",
                ));
            }
            name.clone_from(&favorite.title);
            uri.clone_from(&favorite.uri);
        }
        self.store_scene(client, tool, &scene, observed.as_ref())
    }

    /// `mood` as the DJ names it, or `UNKNOWN_MOOD`, where this surface runs
    /// the DJ; elsewhere `mood` as written (applying the scene finds out).
    fn scene_mood(&self, mood: &str) -> Result<String, Failure> {
        let Some(dj) = self.dj.as_deref() else {
            return Ok(mood.to_string());
        };
        let known = self.with_dj_store(|store| Ok(dj.moods(None, store, &*self.clock)))?;
        let Some(Ok(known)) = known else {
            return Ok(mood.to_string());
        };
        if let Some(named) = known
            .moods
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(mood.trim()))
        {
            return Ok(named.name.clone());
        }
        Err(Failure::new(
            ErrorCode::UnknownMood,
            format!("no DJ mood is called {mood:?}"),
        )
        .with_suggestions(known.moods.into_iter().map(|m| m.name)))
    }

    /// Keep `scene`, replacing one of the same name in any case, and log it.
    fn store_scene(
        &self,
        client: &Client,
        tool: &str,
        scene: &Scene,
        observed: Option<&StoredScene>,
    ) -> Result<SceneDto, Failure> {
        // Who saved it bounds its volumes when anyone applies it.
        let scene = &Scene {
            writer: Some(client.key().to_string()),
            ..scene.clone()
        };
        let now = self.now();
        let replacement = scenes::to_stored(scene, now).map_err(scene_failure)?;
        let saved = self.scene_store(|store| {
            Ok(store.compare_and_swap_scene(&scene.name, observed, Some(&replacement))?)
        })?;
        if !saved {
            return Err(scene_changed());
        }
        // The receipt must describe this write, not a later controller's row.
        let over = observed.cloned().map(|was| actions::SceneBefore {
            was: was.into(),
            left: Some(replacement.clone().into()),
        });
        let replaced = over.is_some();
        let rooms = scene.volumes.len();
        let done = format!(
            "{} scene {} ({} group(s), {rooms} room(s))",
            if replaced { "replaced" } else { "saved" },
            scene.name,
            scene.groups.len()
        );
        let before = over.and_then(|over| actions::before_state_config(&[over], &[]));
        self.record(
            client,
            format!("{tool}: {}", scene.name),
            "allow".into(),
            done,
            before,
        );
        SceneDto::from_stored(&replacement).map_err(scene_failure)
    }

    /// Forget the scene called `name` (`delete_scene`).
    pub fn delete_scene(&self, client: &Client, name: &str) -> Result<SceneDeletedDto, Failure> {
        self.delete_scene_with(client, name, &SceneDeleteRequest::default())
    }

    /// Delete a reviewed scene without removing a newer saved definition.
    pub fn delete_scene_with(
        &self,
        client: &Client,
        name: &str,
        request: &SceneDeleteRequest,
    ) -> Result<SceneDeletedDto, Failure> {
        let tool = "delete_scene";
        self.authorize_logged(client, tool)?;
        let observed =
            self.observe_scene_change(client, tool, name, request.expected_revision.as_deref())?;
        let Some(was) = observed else {
            return self.scene_store(|store| {
                Err(SceneError::Unknown {
                    name: name.to_string(),
                    known: store.scenes()?.into_iter().map(|row| row.name).collect(),
                })
            });
        };
        let removed =
            self.scene_store(|store| Ok(store.compare_and_swap_scene(name, Some(&was), None)?))?;
        if !removed {
            return Err(scene_changed());
        }
        let deleted = was.name.clone();
        let done = format!("deleted scene {deleted}");
        let before = actions::before_state_config(
            &[actions::SceneBefore {
                was: was.into(),
                left: None,
            }],
            &[],
        );
        self.record(
            client,
            format!("{tool}: {deleted}"),
            "allow".into(),
            done.clone(),
            before,
        );
        Ok(SceneDeletedDto { deleted, done })
    }

    /// Put the house in the scene `name` (`apply_scene`): only the steps it
    /// needs, volumes within the house policy, logged with the before-state
    /// so `undo` restores the house.
    pub fn apply_scene(&self, client: &Client, name: &str) -> Result<SceneApplyDto, Failure> {
        self.apply_scene_reviewed(client, name, &SceneRecallRequest::default())
    }

    /// Read-only source prerequisites for a scheduled scene, before its
    /// occurrence is claimed. With no playback snapshots, planning includes
    /// every source that the scene may need to load on its prospective group.
    pub(super) fn scene_sources_ready(
        &self,
        client: &Client,
        scene: &Scene,
        households: &[HouseholdState],
    ) -> Result<(), Failure> {
        dj_direction::validate(scene)?;
        let mut plan = scenes::plan_apply(scene, households, &[]).map_err(scene_failure)?;
        let writer = scene
            .writer
            .as_deref()
            .map(super::schedules::client_of)
            .filter(|writer| writer != client);
        let policy = self.policy();
        // Execution omits a step either identity cannot perform. Its unused
        // source dependencies must not hold the scene's permitted work due.
        for who in std::iter::once(client).chain(writer.as_ref()) {
            let guard = Guard {
                policy: policy.clone(),
                client: who,
                clock: &*self.clock,
            };
            (plan, _) = Self::permitted_ops(&guard, households, plan);
        }
        self.scene_plan_sources_ready(scene, households, &plan)
            .map(|_| ())
    }

    /// Validate only the operations both callers may perform. This also
    /// protects legacy saved scenes that predate source-kind validation.
    fn scene_plan_sources_ready(
        &self,
        scene: &Scene,
        households: &[HouseholdState],
        plan: &ScenePlan,
    ) -> Result<catalog::Prepared, Failure> {
        for op in &plan.ops {
            match op {
                SceneOp::Uri { uri, .. } => validate_play_request_source(uri)?,
                SceneOp::Play { coordinator } => {
                    // A prior failed Play may leave this URI loaded, so the
                    // diff only resumes it instead of selecting it again.
                    for group in &scene.groups {
                        if let SceneSource::Uri { uri, .. } = &group.source
                            && scene_room(households, &group.coordinator)
                                .is_ok_and(|(_, room)| room.players.contains(coordinator))
                        {
                            validate_play_request_source(uri)?;
                        }
                    }
                }
                _ => {}
            }
        }
        dj_start::check_readiness(self, households, plan)?;
        // Core checks local Sonos catalogs and native Spotify renderers. A
        // catalog source is validated as its concrete selection below, never
        // as an unsupported bare artist/show renderer.
        let native = ScenePlan {
            ops: plan
                .ops
                .iter()
                .filter(|op| !matches!(op, SceneOp::Uri { uri, .. } if is_catalog_source(uri)))
                .cloned()
                .collect(),
            notes: Vec::new(),
        };
        scenes::check_sources(&*self.transport, households, &native).map_err(scene_failure)?;
        catalog::Prepared::read(self, households, plan)
    }

    /// [`Self::apply_scene`], its volumes ramping over `req.fade_secs` when
    /// given (1-60 s; the call answers once the fade is done).
    pub fn apply_scene_with(
        &self,
        client: &Client,
        name: &str,
        req: &SceneApplyRequest,
    ) -> Result<SceneApplyDto, Failure> {
        self.apply_scene_reviewed(
            client,
            name,
            &SceneRecallRequest {
                fade_secs: req.fade_secs,
                expected_revision: None,
            },
        )
    }

    /// The daemon's fader for applying `plan`, once every fade in flight on
    /// the rooms whose volume it sets has ended (`volumes_changing`), so none
    /// overwrites the scene's levels a step later.
    fn fader_for<R>(
        &self,
        households: &[HouseholdState],
        plan: &ScenePlan,
        fading: bool,
        f: impl FnOnce(&Fader) -> R,
    ) -> R {
        let set: Vec<PlayerId> = if fading {
            // Implicit fade-ins have the same volume intent as declared levels,
            // including a sleep fade whose pause is already in flight.
            scenes::fade_players(households, plan)
        } else {
            plan.ops
                .iter()
                .filter_map(|op| match op {
                    SceneOp::Volume { player, .. } => Some(player.clone()),
                    _ => None,
                })
                .collect()
        };
        self.volumes_changing(households, &set);
        self.with_fader(f)
    }

    /// Check the exact saved row before any speaker reads or writes. The
    /// admitted definition is retained across subsequent edits to its name.
    pub fn apply_scene_reviewed(
        &self,
        client: &Client,
        name: &str,
        req: &SceneRecallRequest,
    ) -> Result<SceneApplyDto, Failure> {
        let fade = req.fade_secs.map(super::schedules::call_fade).transpose()?;
        self.authorize_logged(client, "apply_scene")?;
        let scene = if let Some(expected) = req.expected_revision.as_deref() {
            if expected == "absent" {
                return Err(Failure::invalid(
                    "recall requires an existing scene revision",
                ));
            }
            validate_scene_revision(Some(expected))?;
            let row = self
                .scene_store(|store| scenes::observe(store, name))?
                .ok_or_else(scene_changed)?;
            if expected != scene_revision(&row) {
                return Err(scene_changed());
            }
            scenes::from_stored(&row).map_err(scene_failure)?
        } else {
            self.scene_store(|store| scenes::load(store, name))?
        };
        self.apply_loaded_scene(client, &scene, fade)
    }

    /// Apply an already authorized scene definition. A scheduled run retains
    /// its admitted definition while checking live topology, source readiness
    /// and current policy just as an immediate recall does.
    pub(super) fn apply_loaded_scene(
        &self,
        client: &Client,
        scene: &Scene,
        fade: Option<Duration>,
    ) -> Result<SceneApplyDto, Failure> {
        dj_direction::validate(scene)?;
        let households = self.scene_house()?;
        // Reject ambiguous legacy definitions before even capturing state;
        // policy preflight and scene execution must see the same targets.
        scenes::check(scene, &households).map_err(scene_failure)?;
        let zones = scenes::zones(scene, &households);
        let (snaps, missed) =
            actions::capture_zones(&*self.transport, &households, &zones, self.now());
        let plan = scenes::plan_apply(scene, &households, &snaps).map_err(scene_failure)?;
        let (plan, notes, fade, catalog) =
            self.bound_scene(client, scene, &households, plan, fade)?;
        if plan.ops.is_empty() {
            return Ok(SceneApplyDto {
                scene: scene.name.clone(),
                done: format!("the house already matches scene {}", scene.name),
                changed: false,
                complete: true,
                steps: Vec::new(),
                failed: Vec::new(),
                skipped: plan.notes,
                notes,
            });
        }
        // Starting or silently loading the DJ changes its stored steering too.
        let dj_zones: Vec<PlayerId> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                SceneOp::Dj { coordinator, .. } => Some(coordinator.clone()),
                _ => None,
            })
            .collect();
        let sessions = if dj_zones.is_empty() || self.log.is_none() {
            Vec::new()
        } else {
            self.scene_store(|store| Ok(actions::capture_sessions(store, &dj_zones)?))?
        };
        let queues = queue_undo::Recording::capture(self, &households, &plan);
        let hooks = SceneDj::new(self, &households, client, &catalog, &queues);
        let report = self.fader_for(&households, &plan, fade.is_some(), |fader| {
            scenes::apply(
                &*self.transport,
                &households,
                &plan,
                &ApplyOptions {
                    fade: fade.map(|over| (fader, over)),
                    hooks: &hooks,
                },
            )
        });
        let faded = fade.filter(|_| report.faded > 0);
        let regrouped = report
            .done
            .iter()
            .chain(report.failed.iter().map(|(op, _)| op))
            .any(|op| matches!(op, SceneOp::Leave { .. } | SceneOp::Join { .. }));
        if regrouped {
            self.invalidate();
        }
        let before = self.with_after(actions::before_state_with(&snaps, &sessions), &snaps, &[]);
        let (before, queue_barrier) = queues.attach(self, &households, &report, before);
        let mut applied = applied(&scene.name, &households, report, notes);
        if queue_barrier {
            applied
                .done
                .push_str(" (action-history undo cannot restore replaced queue contents)");
        }
        if let Some(over) = faded {
            let _ = write!(applied.done, " (volumes faded over {}s)", over.as_secs());
        }
        let decision = if applied.notes.is_empty() {
            "allow".to_string()
        } else {
            let clamps: Vec<&str> = applied.notes.iter().map(|n| n.detail.as_str()).collect();
            format!("clamp: {}", clamps.join("; "))
        };
        let mut logged = applied.done.clone();
        if !missed.is_empty() {
            let _ = write!(
                logged,
                " (before-state missing for {} zone(s): undo cannot fully restore)",
                missed.len()
            );
        }
        self.record(
            client,
            format!("apply_scene: {}", scene.name),
            decision,
            logged,
            before,
        );
        Ok(applied)
    }

    /// Authorize `tool` (a write), logging a refusal as every control call
    /// does.
    pub(super) fn authorize_logged(&self, client: &Client, tool: &str) -> Result<(), Failure> {
        self.guard(client)
            .authorize(tool, false)
            .inspect_err(|denied| {
                self.record(
                    client,
                    tool.to_string(),
                    format!("deny: {}", denied.detail),
                    denied.detail.clone(),
                    None,
                );
            })
    }

    /// `plan` held to the house policy for `client` and for whoever saved
    /// `scene` (a capped client's scene stays within its caps when the CLI,
    /// or a schedule made from it, applies it): each of its volumes bounded
    /// ([`Self::bound_volumes`]), then each room it starts music in that
    /// stands above a cap now lowered to it first, as a play does
    /// ([`Self::lower_scene_rooms`]). A fade also sets volumes implicitly,
    /// including rooms with no Volume op, so both clients must be allowed
    /// `fade_volume` before it is enabled.
    fn bound_scene(
        &self,
        client: &Client,
        scene: &Scene,
        households: &[HouseholdState],
        mut plan: ScenePlan,
        fade: Option<Duration>,
    ) -> Result<(ScenePlan, Vec<Note>, Option<Duration>, catalog::Prepared), Failure> {
        let writer = scene
            .writer
            .as_deref()
            .map(super::schedules::client_of)
            .filter(|writer| writer != client);
        let clients: Vec<&Client> = std::iter::once(client).chain(writer.as_ref()).collect();
        // Only dependencies permitted to both identities are resolved.
        let policy = self.policy();
        let mut notes = Vec::new();
        for who in &clients {
            let guard = Guard {
                policy: policy.clone(),
                client: who,
                clock: &*self.clock,
            };
            let (permitted, more) = Self::permitted_ops(&guard, households, plan);
            plan = permitted;
            notes.extend(more);
        }
        // Every source is ready before cap writes, fade cancellation or
        // regrouping. Catalog work may be slow, so permissions and volume
        // limits are observed again after it completes.
        let catalog = self.scene_plan_sources_ready(scene, households, &plan)?;
        self.guard(client).authorize("apply_scene", false)?;
        let policy = self.policy();
        let mut allowed_fade = fade;
        for who in &clients {
            let guard = Guard {
                policy: policy.clone(),
                client: who,
                clock: &*self.clock,
            };
            let (permitted, more) = Self::permitted_ops(&guard, households, plan);
            notes.extend(more);
            let (bounded, more) = self.bound_volumes(&guard, households, permitted);
            plan = bounded;
            notes.extend(more);
            if fade.is_some()
                && let Err(denied) = guard.authorize("fade_volume", false)
            {
                allowed_fade = None;
                notes.push(Note {
                    code: NoteCode::Skipped,
                    detail: format!("scene fade omitted: {}", denied.detail),
                });
            }
        }
        catalog.confirm(self, households, &plan)?;
        notes.extend(self.lower_scene_rooms(households, &plan, &clients)?);
        Ok((plan, notes, allowed_fade, catalog))
    }

    /// `plan` without the steps the house policy denies `client`, each with
    /// a note: a client denied `set_volume` (or the class `volume`) applies a
    /// scene with the volumes left as they are. Each step is held to the
    /// tools it is the work of. A queue recall is authorized as one operation:
    /// denying any of its source, seek, mode or transport steps omits it all.
    fn permitted_ops(
        guard: &Guard<'_>,
        households: &[HouseholdState],
        plan: ScenePlan,
    ) -> (ScenePlan, Vec<Note>) {
        let mut notes = Vec::new();
        let mut ops = Vec::with_capacity(plan.ops.len());
        for op in plan.ops {
            match authorize_op(guard, &op) {
                Ok(()) => ops.push(op),
                Err(denied) => notes.push(Note {
                    code: if matches!(op, SceneOp::Volume { .. } | SceneOp::Mute { .. }) {
                        NoteCode::VolumeClamped
                    } else {
                        NoteCode::Skipped
                    },
                    detail: format!(
                        "{} left as it is: {}",
                        op_subject(households, &op),
                        denied.detail
                    ),
                }),
            }
        }
        (
            ScenePlan {
                ops,
                notes: plan.notes,
            },
            notes,
        )
    }

    /// `plan` with each volume bounded by the house policy for `client`: a
    /// level over a cap is lowered to it, and a raise the policy refuses is
    /// left out; each with a `VOLUME_CLAMPED` note.
    fn bound_volumes(
        &self,
        guard: &Guard<'_>,
        households: &[HouseholdState],
        plan: ScenePlan,
    ) -> (ScenePlan, Vec<Note>) {
        let mut notes = Vec::new();
        let mut ops = Vec::with_capacity(plan.ops.len());
        for op in plan.ops {
            let (room, player, level) = match op {
                SceneOp::Volume {
                    room,
                    player,
                    level,
                } => (room, player, level),
                other => {
                    ops.push(other);
                    continue;
                }
            };
            let asked = Command::Volume {
                member: player.clone(),
                target: player.clone(),
                scope: VolumeScope::Room,
                change: VolumeChange::Set(level),
            };
            match guard.bound(&*self.transport, households, asked) {
                Ok((bounded, clamped)) => {
                    let level = match bounded {
                        Command::Volume {
                            change: VolumeChange::Set(allowed),
                            ..
                        } => allowed,
                        _ => level,
                    };
                    notes.extend(clamped);
                    ops.push(SceneOp::Volume {
                        room,
                        player,
                        level,
                    });
                }
                Err(refused) => notes.push(Note {
                    code: NoteCode::VolumeClamped,
                    detail: format!("{room}'s volume left as it is: {}", refused.detail),
                }),
            }
        }
        (
            ScenePlan {
                ops,
                notes: plan.notes,
            },
            notes,
        )
    }
}

/// The tool a scene step is the work of, under the house policy.
fn op_tool(op: &SceneOp) -> &'static str {
    match op {
        SceneOp::Leave { .. } => "ungroup",
        SceneOp::Join { .. } => "group",
        SceneOp::Volume { .. } => "set_volume",
        SceneOp::Mute { .. } => "mute",
        SceneOp::Favorite { .. } => "play_favorite",
        SceneOp::SonosPlaylist { .. } | SceneOp::SonosPlaylistTracks { .. } => "play_favorite",
        SceneOp::TvInput { .. }
        | SceneOp::LineIn { .. }
        | SceneOp::Uri { .. }
        | SceneOp::Tracks { .. }
        | SceneOp::Play { .. } => "play",
        SceneOp::Dj { .. } => "dj_start",
        SceneOp::Pause { .. } => "pause",
        SceneOp::Queue { .. } | SceneOp::QueueBackup { .. } => "play_queue",
    }
}

fn authorize_op(guard: &Guard<'_>, op: &SceneOp) -> Result<(), Failure> {
    guard.authorize(op_tool(op), false)?;
    if matches!(
        op,
        SceneOp::Dj {
            direction: Some(_),
            ..
        }
    ) {
        guard.authorize("dj_steer", false)?;
    }
    if matches!(
        op,
        SceneOp::Favorite { start: false, .. }
            | SceneOp::LineIn { start: false, .. }
            | SceneOp::Uri { start: false, .. }
            | SceneOp::SonosPlaylist { start: false, .. }
            | SceneOp::SonosPlaylistTracks { start: false, .. }
            | SceneOp::Tracks { start: false, .. }
            | SceneOp::Dj { start: false, .. }
    ) {
        // Silent loading may pause the old source before selecting the new one.
        guard.authorize("pause", false)?;
    }
    let queue = match op {
        SceneOp::Queue { queue, start, .. } => Some((queue, *start)),
        SceneOp::QueueBackup { backup, start, .. } => {
            guard.authorize("add_to_queue", false)?;
            guard.authorize("remove_from_queue", false)?;
            // Staging a durable replacement first establishes silence.
            guard.authorize("pause", false)?;
            Some((&backup.reference, *start))
        }
        _ => None,
    };
    if let Some((queue, start)) = queue {
        guard.authorize("seek", false)?;
        if queue.play_mode.is_some() {
            guard.authorize("set_play_mode", false)?;
        }
        if queue.crossfade.is_some() {
            guard.authorize("set_crossfade", false)?;
        }
        guard.authorize(if start { "play" } else { "pause" }, false)?;
    }
    Ok(())
}

/// What a scene step changes, in words: "Kitchen's volume".
fn op_subject(households: &[HouseholdState], op: &SceneOp) -> String {
    let room_of = |player: &PlayerId| {
        households
            .iter()
            .flat_map(|h| h.rooms.iter())
            .find(|r| r.primary == *player || r.coordinator == *player)
            .map_or_else(|| "a room".to_owned(), |r| r.name.clone())
    };
    match op {
        SceneOp::Leave { room, .. } | SceneOp::Join { room, .. } => format!("{room}'s grouping"),
        SceneOp::Volume { room, .. } => format!("{room}'s volume"),
        SceneOp::Mute { room, .. } => format!("{room}'s mute"),
        SceneOp::Dj { coordinator, .. } => format!("the DJ in {}", room_of(coordinator)),
        SceneOp::Favorite { coordinator, .. }
        | SceneOp::SonosPlaylist { coordinator, .. }
        | SceneOp::SonosPlaylistTracks { coordinator, .. }
        | SceneOp::TvInput { coordinator, .. }
        | SceneOp::LineIn { coordinator, .. }
        | SceneOp::Uri { coordinator, .. }
        | SceneOp::Tracks { coordinator, .. }
        | SceneOp::Queue { coordinator, .. }
        | SceneOp::QueueBackup { coordinator, .. }
        | SceneOp::Play { coordinator }
        | SceneOp::Pause { coordinator } => {
            format!("what {} plays", room_of(coordinator))
        }
    }
}

#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod direction_tests;

#[cfg(test)]
mod revision_tests;
