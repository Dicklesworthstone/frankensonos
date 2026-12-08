//! The control tools, and the [`Backend`] of speakers they act on.
//!
//! Every tool is a thin wrapper: authorize the call under the house policy,
//! plan the shared `fsonos-api` request against the current households, carry
//! it out (volume bounded for capped callers), and answer with the outcome's
//! sentence as text and its JSON as structured content. Failures answer as
//! tool errors (`CODE: detail. Hint: ...`, see `docs/ERRORS.md`).

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, ContentBlock, FinalCallToolResult};
use fsonos_api::plan::{self, DjAction, TransportAction};
use fsonos_api::{
    ActionDto, ActionsQuery, DjStartRequest, DjStatusDto, DjSteerRequest, ErrorCode, Failure,
    GroupRequest, MoveRequest, MuteRequest, OutcomeDto, PartyRequest, PlayFavoriteRequest,
    PlayRequest, SearchPlayRequest, SearchRequest, SteerConstraints, Surface, TransportRequest,
    UndoDto, VolumeRequest, ZoneRequest,
};
use fsonos_core::clock::Clock;
use fsonos_core::policy::{Client, Policy};
use fsonos_proto::Transport;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use crate::tool_error;

pub mod dj_config;
pub mod dj_feedback;
pub mod dj_prefs;
pub mod dj_rehearse;
pub mod dj_rehearse_set;
pub mod dj_sync;
pub mod room_config;
pub mod schedules;

mod house_policy;
pub use house_policy::{ConfigurePolicy, GetPolicy, PolicyConfiguration};

mod scenes;
pub use scenes::{ApplyScene, DeleteScene, GetScene, ListScenes, SaveScene};

mod players;
pub use players::{ListPlayers, RefreshDiscovery};

mod reviewed_sources;
pub use reviewed_sources::{ControlSource, ResolveRooms};

mod announce;
pub use announce::{
    AbandonAnnouncementRecovery, Announce, AnnounceStart, CancelAnnouncement, GetAnnouncement,
    ListAnnouncements,
};

mod eq;
pub use eq::{GetEq, SetEq};

mod queue_add;
pub use queue_add::AddToQueue;

mod queue_tracks;
pub use queue_tracks::{AddTracksToQueue, PlayTracks};

mod queue_selection;
pub use queue_selection::QueueSelection;

mod queue_search;
pub use queue_search::SearchQueue;

mod favorite_management;
mod sonos_playlists;
pub use favorite_management::{
    CurrentFavorite, InspectFavorite, RemoveFavorite, RenameFavorite, SaveFavorite,
};
pub use sonos_playlists::{
    AddTracksToSonosPlaylist, AppendSonosPlaylistTracks, CreateSonosPlaylist, ListSonosPlaylists,
    MoveSonosPlaylistTracks, PlaySonosPlaylist, RemoveSonosPlaylist, RemoveSonosPlaylistTracks,
    RenameSonosPlaylist, SaveSonosPlaylist, SearchSonosPlaylist, SonosPlaylistContents,
    SonosPlaylistTrack, SonosPlaylistTracks,
};

mod spotify_search;
pub use spotify_search::SearchSpotify;

mod line_in;
pub use line_in::{ListLineIn, PlayLineIn, TvInput};

mod controls;
mod documents;

#[cfg(test)]
mod daemon_tests;

mod events;
pub use events::Events;
/// Finds the households (a LAN survey, say); see [`fsonos_api::surface`].
pub use fsonos_api::surface::Survey;

/// What the tools act on: the shared [`Surface`] (LAN, households, house
/// policy) and a caller's identity. Stdio retains its installed identity;
/// native HTTP requests clone the shared surface with their admitted caller.
#[derive(Clone)]
pub struct Backend {
    surface: Arc<Surface>,
    client: Client,
    /// The running daemon the stdio server hands house operations to
    /// ([`Backend::with_daemon`]).
    daemon: Option<Arc<dyn Daemon>>,
}

/// The daemon owning live state, DJ queues, timers, policy and the action log.
/// Stdio tools use it for reads as well as writes; otherwise a read could
/// describe a different model than the next mutation uses. The bridge must
/// preserve the stdio caller's identity, never upgrade it to the local CLI.
pub trait Daemon: Send + Sync {
    /// `method path`, with `body` as JSON, on the daemon if one runs now: its
    /// answer, or its failure. `None` means no daemon was selected and permits
    /// standalone execution. Once a request is dispatched, every failure must
    /// be `Some(Err(...))`: it must never cause a second local mutation.
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Option<Result<serde_json::Value, Failure>>;
}

impl Backend {
    /// Keep each admitted request's caller with the work it schedules. Native
    /// HTTP authentication is sealed by the transport; tool arguments cannot
    /// choose the client, and concurrent requests never mutate shared identity.
    pub(crate) fn for_request(&self, ctx: &McpContext) -> Result<Self, Failure> {
        let Some(auth) = ctx.auth() else {
            return Ok(self.clone());
        };
        if self.daemon.is_some() {
            return Err(Failure::new(
                ErrorCode::NotReady,
                "a named MCP HTTP caller cannot use the stdio daemon bridge",
            ));
        }
        Ok(Self {
            surface: Arc::clone(&self.surface),
            client: crate::identity::client(auth.subject.as_deref()),
            daemon: None,
        })
    }

    /// Authorize a subscription against one policy snapshot, so a concurrent
    /// reload cannot combine event access and document access from two rules.
    /// Which MCP tools this caller is offered ([`fsonos_core::policy::Policy::mcp_profile`]).
    pub(crate) fn mcp_profile(&self) -> Option<fsonos_core::policy::McpProfile> {
        self.surface.policy().mcp_profile(&self.client)
    }

    pub(crate) fn authorize_reads(&self, tools: &[&str]) -> Result<(), Failure> {
        use fsonos_core::policy::{Decision, ToolCall};

        let policy = self.surface.policy();
        for tool in tools {
            if let Decision::Deny { reason } = policy.authorize(
                ToolCall {
                    name: tool,
                    read_only: true,
                },
                &self.client,
            ) {
                return Err(Failure::new(
                    ErrorCode::PolicyDenied,
                    format!("{} may not use {tool}: {reason}", self.client),
                ));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn new(
        transport: Box<dyn Transport + Send + Sync>,
        survey: Survey,
        policy: Policy,
        client: Client,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self::shared(
            Arc::new(Surface::new(transport, survey, policy, clock)),
            client,
        )
    }

    /// Act on a surface the process shares with other servers (the daemon's
    /// HTTP API, say), as `client`.
    #[must_use]
    pub fn shared(surface: Arc<Surface>, client: Client) -> Self {
        Self {
            surface,
            client,
            daemon: None,
        }
    }

    /// Use `daemon` for house operations whenever it runs. Standalone mode
    /// is used only when the bridge reports that no daemon was selected.
    #[must_use]
    pub fn with_daemon(mut self, daemon: Arc<dyn Daemon>) -> Self {
        self.daemon = Some(daemon);
        self
    }

    /// `method path` on the daemon when one runs: its answer as `T`, said
    /// with `say`. `None` to act here instead.
    fn on_daemon<T: Serialize + DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        say: impl FnOnce(&T) -> String,
    ) -> Option<McpResult<FinalCallToolResult>> {
        let answer = self.daemon.as_ref()?.call(method, path, body)?;
        Some(respond(|| {
            let value: T = from_daemon(answer, method, path)?;
            Ok((say(&value), value))
        }))
    }

    /// Read typed daemon data while keeping MCP's own response envelope and
    /// wording. An error or malformed response is terminal, not a LAN fallback.
    fn read<T: DeserializeOwned>(
        &self,
        path: &str,
        here: impl FnOnce() -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        match self.daemon.as_ref().and_then(|d| d.call("GET", path, None)) {
            Some(answer) => from_daemon(answer, "GET", path),
            None => here(),
        }
    }

    /// Prefer the daemon for an ordinary control request. Serialize before
    /// dispatch; a serialization failure must not become an empty request.
    fn write<R: Serialize>(
        &self,
        path: &str,
        request: &R,
        here: impl FnOnce() -> McpResult<FinalCallToolResult>,
    ) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(request)
            .map_err(|error| tool_error(&Failure::new(ErrorCode::Internal, error.to_string())))?;
        self.on_daemon::<OutcomeDto>("POST", path, Some(&body), sentence)
            .unwrap_or_else(here)
            .map(control_outcome)
    }

    /// The `dj_start` tool: on the daemon when one runs (its DJ keeps the
    /// queue fed), else here.
    pub fn dj_start(&self, req: &DjStartRequest) -> McpResult<FinalCallToolResult> {
        req.zone().map_err(|failure| tool_error(&failure))?;
        req.steer().map_err(|failure| tool_error(&failure))?;
        self.write("/dj/start", req, || {
            self.control_set("dj_start", |h| plan::plan_dj_start_set(h, req))
        })
        .map(control_outcome)
    }

    /// The `dj_steer` tool, on the daemon when one runs.
    pub fn dj_steer(&self, req: &DjSteerRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).ok();
        self.on_daemon("POST", "/dj/steer", body.as_ref(), sentence)
            .unwrap_or_else(|| self.control_set("dj_steer", |h| plan::plan_dj_steer_set(h, req)))
            .map(control_outcome)
    }

    /// `dj_skip` / `dj_stop`, on the daemon's DJ when one runs.
    pub fn dj_action(
        &self,
        tool: &str,
        zone: String,
        action: DjAction,
    ) -> McpResult<FinalCallToolResult> {
        let req = ZoneRequest { zone };
        let path = match action {
            DjAction::Skip => Some("/dj/skip"),
            DjAction::Stop => Some("/dj/stop"),
            DjAction::Start => None,
        };
        let body = serde_json::to_value(&req).ok();
        path.and_then(|path| self.on_daemon("POST", path, body.as_ref(), sentence))
            .unwrap_or_else(|| self.control_set(tool, |h| plan::plan_dj_set(h, &req, action)))
            .map(control_outcome)
    }

    /// The `move_playback` tool: on the daemon when one runs, so its DJ and
    /// sleep timer follow the music (as `fsonos move` does), else here.
    pub fn move_playback(&self, req: &MoveRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).ok();
        self.on_daemon("POST", "/move", body.as_ref(), sentence)
            .unwrap_or_else(|| self.control("move_playback", |h| plan::plan_move(h, req)))
            .map(control_outcome)
    }

    /// Run a control tool: authorize `tool`, plan, execute under the policy.
    pub fn control(
        &self,
        tool: &str,
        plan: impl FnOnce(&fsonos_api::plan::Rooms<'_>) -> Result<fsonos_api::Command, Failure>,
    ) -> McpResult<FinalCallToolResult> {
        respond(|| Ok(said(self.surface.control(&self.client, tool, plan)?))).map(control_outcome)
    }

    /// [`Self::control`] for the tools that accept a set of rooms (`all`,
    /// `everywhere`, a multi-room alias): one command per room or group,
    /// carried out and logged as a single action.
    pub fn control_set(
        &self,
        tool: &str,
        plan: impl FnOnce(&fsonos_api::plan::Rooms<'_>) -> Result<Vec<fsonos_api::Command>, Failure>,
    ) -> McpResult<FinalCallToolResult> {
        respond(|| Ok(said(self.surface.control_set(&self.client, tool, plan)?)))
            .map(control_outcome)
    }

    /// The `dj_status` tool.
    pub fn dj_status(&self, zone: &str) -> McpResult<FinalCallToolResult> {
        let path = format!("/zones/{}/dj", segment(zone));
        if let Some(answer) = self.on_daemon("GET", &path, None, DjStatusDto::summary) {
            return answer;
        }
        respond(|| {
            let status = self.surface.dj_status(&self.client, zone)?;
            Ok((status.summary(), status))
        })
    }

    /// The `dj_moods` tool.
    pub fn dj_moods(&self, zone: Option<&str>) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = zone.map_or_else(
                || "/dj/moods".to_owned(),
                |zone| format!("/dj/moods?zone={}", segment(zone)),
            );
            let moods = self.read(&path, || self.surface.dj_moods(&self.client, zone))?;
            Ok((moods.summary(), moods))
        })
    }

    /// The `get_queue` tool.
    pub fn queue(&self, zone: &str, offset: u32, limit: u32) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = format!(
                "/zones/{}/queue?offset={offset}&limit={limit}",
                segment(zone)
            );
            let queue = self.read(&path, || {
                self.surface.queue(&self.client, zone, offset, limit)
            })?;
            Ok((queue.text(), queue))
        })
    }

    /// The `get_zone_state` tool.
    pub fn zone_state(&self, zone: &str) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = format!("/zones/{}/state", segment(zone));
            let state = self.read(&path, || self.surface.zone_state(&self.client, zone))?;
            let on = state.track.as_ref().map_or_else(
                || {
                    if state.track_error.is_some() {
                        "track details unavailable".to_string()
                    } else {
                        "nothing".to_string()
                    }
                },
                |t| {
                    let title = t.title.clone().unwrap_or_else(|| t.uri.clone());
                    t.creator
                        .as_ref()
                        .map_or_else(|| title.clone(), |c| format!("{title} by {c}"))
                },
            );
            let mut volume = state
                .volume
                .map_or_else(String::new, |v| format!(", volume {v}"));
            if state.mute == Some(true) {
                volume.push_str(", muted");
            }
            if let Some(group) = state.group_volume {
                let _ = write!(volume, ", group volume {group}");
            }
            if let Some(mode) = state.play_mode_text() {
                let _ = write!(volume, ", {mode}");
            }
            if let Some(notice) = state.playback_notice() {
                let _ = write!(volume, ". {notice}");
            }
            if let Some(error) = &state.track_error {
                let _ = write!(volume, ". Track details unavailable: {error}");
            }
            let text = format!(
                "{} [{}]: {} ({on}){volume}",
                state.zone.members.join(" + "),
                state.zone.household,
                state.transport_state
            );
            Ok((text, state))
        })
    }

    /// The `get_zone` tool.
    pub fn zone(&self, room: &str) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = format!("/zones/{}", segment(room));
            let zone = self.read(&path, || self.surface.zone(&self.client, room))?;
            let degraded = if zone.degraded.is_empty() {
                String::new()
            } else {
                format!(", degraded: {}", zone.degraded.join(", "))
            };
            let text = format!(
                "{} [{}]: {}{degraded}",
                zone.members.join(" + "),
                zone.household,
                zone.transport_state
            );
            Ok((text, zone))
        })
    }

    /// The `list_favorites` tool.
    pub fn list_favorites(&self, zone: &str) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = format!("/favorites?zone={}", segment(zone));
            let favorites = self.read(&path, || self.surface.favorites(&self.client, zone))?;
            let text = favorites
                .iter()
                .enumerate()
                .map(|(i, f)| format!("{}. {} ({})", i + 1, f.title, f.kind))
                .collect::<Vec<_>>()
                .join("\n");
            Ok((text, FavoritesDto { favorites }))
        })
    }

    /// The `play_favorite` tool.
    pub fn play_favorite(&self, zone: String, favorite: String) -> McpResult<FinalCallToolResult> {
        let request = PlayFavoriteRequest { zone, favorite };
        self.write("/play/favorite", &request, || {
            respond(|| self.surface.play_favorite(&self.client, &request).map(said))
        })
    }

    /// The `search_library` tool.
    pub fn search_library(&self, req: &SearchRequest) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let mut path = format!("/library/search?q={}", segment(&req.query));
            if let Some(zone) = &req.zone {
                let _ = write!(path, "&zone={}", segment(zone));
            }
            if let Some(limit) = req.limit {
                let _ = write!(path, "&limit={limit}");
            }
            let hits = self.read(&path, || self.surface.search_library(&self.client, req))?;
            let text = if hits.is_empty() {
                format!("nothing matches {:?}", req.query.trim())
            } else {
                hits.iter()
                    .enumerate()
                    .map(|(i, h)| {
                        let by = h
                            .subtitle
                            .as_deref()
                            .map_or_else(String::new, |s| format!(" ({s})"));
                        let how = match (&h.source_uri, &h.favorite) {
                            (Some(uri), _) => format!("play source_uri={uri}"),
                            (None, Some(id)) => format!("play_favorite favorite={id}"),
                            (None, None) => String::new(),
                        };
                        format!("{}. {}{by}: {how}", i + 1, h.title)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((text, HitsDto { hits }))
        })
    }

    /// Search and play through the daemon when one runs, so the mutation uses
    /// the daemon's library/store, policy, action log and live topology.
    pub fn search_and_play(&self, req: &SearchPlayRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) =
            self.on_daemon::<OutcomeDto>("POST", "/library/play", Some(&body), sentence)
        {
            return result;
        }
        respond(|| Ok(said(self.surface.search_and_play(&self.client, req)?)))
    }

    /// The `recent_plays` tool.
    pub fn recent_plays(&self, zone: Option<&str>, limit: usize) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let mut path = format!("/history?limit={limit}");
            if let Some(zone) = zone {
                let _ = write!(path, "&zone={}", segment(zone));
            }
            let plays = self.read(&path, || {
                self.surface.recent_plays(&self.client, zone, limit)
            })?;
            let text = if plays.is_empty() {
                "no plays recorded".to_string()
            } else {
                plays
                    .iter()
                    .map(|p| {
                        let room = p.room.as_deref().unwrap_or("a room no longer seen");
                        let what = match (&p.title, &p.artist) {
                            (Some(title), Some(artist)) => {
                                format!("{title} by {artist} ({})", p.source_uri)
                            }
                            (Some(title), None) => format!("{title} ({})", p.source_uri),
                            _ => p.source_uri.clone(),
                        };
                        format!("{what} in {room} at {}", p.played_at)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((text, PlaysDto { plays }))
        })
    }

    /// Read an archive page while retaining integer cursor precision for JSON clients.
    pub fn listening_history_page(
        &self,
        zone: Option<&str>,
        before: Option<&str>,
        limit: u32,
    ) -> McpResult<FinalCallToolResult> {
        self.search_listening_history_page(zone, None, before, limit)
    }

    /// Search the recording archive without changing the recent-plays contract.
    pub fn search_listening_history_page(
        &self,
        zone: Option<&str>,
        query: Option<&str>,
        before: Option<&str>,
        limit: u32,
    ) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let query = fsonos_api::reads::history_search_query(query)?;
            let before = before
                .map(|value| {
                    value
                        .parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or_else(|| Failure::invalid("before must be a positive history cursor"))
                })
                .transpose()?;
            if !(1..=500).contains(&limit) {
                return Err(Failure::invalid("limit must be 1 to 500"));
            }
            let mut path = format!("/history/page?limit={limit}");
            if let Some(zone) = zone {
                let _ = write!(path, "&zone={}", segment(zone));
            }
            if let Some(cursor) = before {
                let _ = write!(path, "&before={cursor}");
            }
            if let Some(query) = query {
                let _ = write!(path, "&query={}", segment(query));
            }
            let page = self.read(&path, || {
                self.surface
                    .search_history_page(&self.client, zone, query, before, limit as usize)
            })?;
            Ok((json_document(&page)?, page))
        })
    }

    /// `sonos://zones`: every zone, as `list_zones` returns them.
    pub fn zones_document(&self) -> Result<String, Failure> {
        let zones = self.read("/zones", || self.surface.zones(&self.client))?;
        json_document(&ZonesDto { zones })
    }

    /// `sonos://zones/{room}`: the room's zone state, as `get_zone_state`.
    pub fn zone_document(&self, room: &str) -> Result<String, Failure> {
        let path = format!("/zones/{}/state", segment(room));
        json_document(&self.read(&path, || self.surface.zone_state(&self.client, room))?)
    }

    /// The `recent_actions` tool.
    pub fn recent_actions(&self, query: &ActionsQuery) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let mut path = format!("/actions?limit={}", query.limit.unwrap_or(20));
            if let Some(client) = &query.client {
                let _ = write!(path, "&client={}", segment(client));
            }
            if let Some(since) = query.since {
                let _ = write!(path, "&since={since}");
            }
            let actions: Vec<ActionDto> = self.read(&path, || {
                self.surface
                    .recent_actions(&self.client, &query.filter())
                    .map(|actions| actions.iter().map(ActionDto::from).collect())
            })?;
            let text = if actions.is_empty() {
                "no actions logged".to_string()
            } else {
                actions
                    .iter()
                    .map(|a| format!("#{} [{}] {} -> {}", a.id, a.client, a.intent, a.result))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((text, ActionsDto { actions }))
        })
    }

    /// The `undo_last` tool: undo this caller's own newest action.
    pub fn undo_last(&self) -> McpResult<FinalCallToolResult> {
        let body = serde_json::json!({ "own_only": true });
        if let Some(answer) = self.on_daemon::<UndoDto>("POST", "/undo", Some(&body), undo_text) {
            return answer.map(undo_outcome);
        }
        respond(|| {
            let undone = UndoDto::from(self.surface.undo(&self.client, true)?);
            Ok((undo_text(&undone), undone))
        })
        .map(undo_outcome)
    }

    /// The `doctor` tool.
    pub fn doctor(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let report = self.surface.doctor(&self.client)?;
            let counts = report.counts();
            let mut lines = vec![format!(
                "{} pass, {} warn, {} fail, {} skipped",
                counts.pass, counts.warn, counts.fail, counts.skip
            )];
            for entry in &report.entries {
                let status = serde_json::to_value(entry.result.status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_uppercase))
                    .unwrap_or_default();
                let mut line = format!("{status} {}: {}", entry.id, entry.result.summary);
                if let Some(remedy) = &entry.result.remedy {
                    line.push_str(" -- ");
                    line.push_str(remedy);
                }
                lines.push(line);
            }
            Ok((lines.join("\n"), report.to_json()))
        })
    }

    /// The `diagnostics` tool: the daemon's own warnings.
    pub fn diagnostics(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let view = self.surface.warnings(&self.client)?;
            let mut lines = Vec::new();
            if view.storming.is_empty() {
                lines.push("no warning is storming in the last hour".to_owned());
            } else {
                for storm in &view.storming {
                    lines.push(format!(
                        "STORM {} ({}): {} this hour, storm at {} -- \"{}\"",
                        storm.kind, storm.level, storm.last_hour, storm.threshold, storm.sample
                    ));
                }
            }
            for kind in &view.kinds {
                let total: u32 = kind.last_day.iter().copied().sum();
                lines.push(format!(
                    "{} ({}): {} in the last day, usual hour {}",
                    kind.kind, kind.level, total, kind.usual_hour
                ));
            }
            Ok((lines.join("\n"), view))
        })
    }

    pub fn now_playing(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let report = self.read("/now-playing", || self.surface.now_playing(&self.client))?;
            Ok((report.summary(), report))
        })
    }

    /// The `list_zones` tool.
    /// The `list_rooms` tool.
    pub fn list_rooms(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let rooms = self.read("/rooms", || self.surface.rooms(&self.client))?;
            let text = rooms
                .iter()
                .map(|r| {
                    let aliases = if r.aliases.is_empty() {
                        String::new()
                    } else {
                        format!(", aliases: {}", r.aliases.join(", "))
                    };
                    format!("{} [{}] in {}'s zone{aliases}", r.name, r.household, r.zone)
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok((text, RoomsDto { rooms }))
        })
    }

    pub fn list_zones(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let zones = self.read("/zones", || self.surface.zones(&self.client))?;
            let text = zones
                .iter()
                .map(|z| {
                    format!(
                        "{} [{}]: {}",
                        z.members.join(" + "),
                        z.household,
                        z.transport_state
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok((text, ZonesDto { zones }))
        })
    }
}

/// `recent_actions` structured content.
#[derive(Serialize)]
struct ActionsDto {
    actions: Vec<ActionDto>,
}

/// `list_rooms` structured content.
#[derive(Serialize)]
struct RoomsDto {
    rooms: Vec<fsonos_api::RoomDto>,
}

/// `search_library` structured content.
#[derive(Serialize)]
struct HitsDto {
    hits: Vec<fsonos_api::HitDto>,
}

/// `recent_plays` structured content.
#[derive(Serialize)]
struct PlaysDto {
    plays: Vec<fsonos_api::PlayDto>,
}

fn json_document<T: Serialize>(value: &T) -> Result<String, Failure> {
    serde_json::to_string_pretty(value)
        .map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))
}

/// `list_favorites` structured content.
#[derive(Serialize)]
struct FavoritesDto {
    favorites: Vec<fsonos_api::FavoriteDto>,
}

/// `list_zones` structured content (MCP wants an object).
#[derive(Serialize)]
struct ZonesDto {
    zones: Vec<fsonos_api::ZoneDto>,
}

/// A control outcome as a tool says it: the sentence, then its notes.
fn said(outcome: OutcomeDto) -> (String, OutcomeDto) {
    (sentence(&outcome), outcome)
}

/// Keep a partial batch's complete receipt while making its incomplete
/// outcome visible to tool consumers. Never turn it into a replay request.
fn control_outcome(mut result: FinalCallToolResult) -> FinalCallToolResult {
    if result
        .structured_content
        .as_ref()
        .and_then(|value| serde_json::from_value::<OutcomeDto>(value.clone()).ok())
        .is_some_and(|outcome| !outcome.complete())
    {
        result.is_error = true;
    }
    result
}

/// Recovery can consume an action even when some of its state cannot be
/// restored. Preserve that receipt and signal the failure without replaying
/// the undo or discarding its successful parts.
fn undo_outcome(mut result: FinalCallToolResult) -> FinalCallToolResult {
    if result
        .structured_content
        .as_ref()
        .and_then(|value| serde_json::from_value::<UndoDto>(value.clone()).ok())
        .is_some_and(|undone| !undone.failures.is_empty())
    {
        result.is_error = true;
    }
    result
}

fn undo_text(undone: &UndoDto) -> String {
    std::iter::once(undone.summary.clone())
        .chain(
            undone
                .failures
                .iter()
                .map(|why| format!("Not restored: {why}")),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

/// A control outcome's sentence, then its notes.
fn sentence(outcome: &OutcomeDto) -> String {
    std::iter::once(outcome.done.clone())
        .chain(outcome.notes.iter().map(|n| format!("Note: {}.", n.detail)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The daemon's `answer` to `method path`, read as `T`.
fn from_daemon<T: DeserializeOwned>(
    answer: Result<serde_json::Value, Failure>,
    method: &str,
    path: &str,
) -> Result<T, Failure> {
    serde_json::from_value(answer?).map_err(|e| {
        // The bridge decoded JSON, but a malformed receipt cannot confirm a write.
        let code = if matches!(method, "POST" | "PUT" | "DELETE") && path != "/discovery/refresh" {
            ErrorCode::OutcomeUncertain
        } else {
            ErrorCode::Internal
        };
        Failure::new(
            code,
            format!("the daemon's answer to {method} {path} is unreadable: {e}"),
        )
    })
}

/// `s` percent-encoded for a path segment or query value.
fn segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// A tool result: `text` plus `value` as structured content, or the failure
/// as a tool error.
fn respond<T: Serialize>(
    run: impl FnOnce() -> Result<(String, T), Failure>,
) -> McpResult<FinalCallToolResult> {
    let (text, value) = run().map_err(|failure| tool_error(&failure))?;
    Ok(FinalCallToolResult {
        content: vec![ContentBlock::text(text)],
        is_error: false,
        structured_content: serde_json::to_value(value).ok(),
    })
}

static BACKEND: OnceLock<Backend> = OnceLock::new();

/// Install the process-wide backend the tools act on. `false` when one is
/// already installed (the new one is dropped).
#[must_use]
pub fn install(backend: Backend) -> bool {
    BACKEND.set(backend).is_ok()
}

/// The installed backend, or `NOT_READY` before one is.
pub(crate) fn backend() -> Result<&'static Backend, Failure> {
    BACKEND.get().ok_or_else(|| {
        Failure::new(
            ErrorCode::NotReady,
            "this MCP server has no speakers attached yet",
        )
    })
}

/// Resolve a caller before moving the owned backend into a worker.
pub(crate) fn backend_for(ctx: &McpContext) -> Result<Backend, Failure> {
    backend()?.for_request(ctx)
}

/// Run tool I/O on bounded workers, so waiting on the daemon, speakers, or
/// Spotify leaves the MCP request runtime free to serve other requests.
async fn with_backend_off_thread(
    ctx: &McpContext,
    run: impl FnOnce(&Backend) -> McpResult<FinalCallToolResult> + Send + 'static,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    crate::worker::run(ctx, run).await
}

#[tool(
    description = "Search the owner's saved Spotify library for music, and with `zone` also that room's household Sonos favorites. `query` is title words, a composer or performer, an album or playlist name, or a catalog number ('goldberg gould', 'bwv 988', 'dvorak 9', 'op 67'); case, accents and small typos are forgiven. Results come best first: play a track, a saved album or one of the owner's playlists with `play` (zone, source_uri; an album or playlist replaces the queue) or a favorite with `play_favorite` (zone, favorite). `limit` 1-50, default 10.",
    annotations(read_only, idempotent)
)]
async fn search_library(
    ctx: &McpContext,
    query: String,
    zone: Option<String>,
    limit: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = SearchRequest {
        query,
        zone,
        limit: limit.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
    };
    with_backend_off_thread(ctx, move |b| b.search_library(&req)).await
}

#[tool(
    description = "Search the owner's library plus the target room's household Sonos favorites and immediately play one ranked match. `pick` is one-based and defaults to 1; use search_library first when you want to inspect choices. The selected hit is played through the same guarded play/play_favorite path, so volume policy, action logging, undo, history and household-specific Spotify rendering still apply. Do not retry automatically after an uncertain playback error."
)]
async fn search_and_play(
    ctx: &McpContext,
    zone: String,
    query: String,
    pick: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = SearchPlayRequest {
        zone,
        query,
        pick: pick.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
    };
    with_backend_off_thread(ctx, move |b| b.search_and_play(&req)).await
}

#[tool(
    description = "What played recently, newest first: each play's URI, the room whose group played it, and when (unix seconds). Plays started through fsonos and by the DJ are recorded. Optional `zone` (a room) narrows it to that group; `limit` default 20, at most 500.",
    annotations(read_only, idempotent)
)]
async fn recent_plays(
    ctx: &McpContext,
    zone: Option<String>,
    limit: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let limit = limit.map_or(20, |n| {
        usize::try_from(n).unwrap_or(usize::MAX).clamp(1, 500)
    });
    with_backend_off_thread(ctx, move |b| b.recent_plays(zone.as_deref(), limit)).await
}

#[tool(
    description = "Read a page of recorded plays in newest recording order. Optional query searches title, artist and source URI using case-insensitive literal text (at most 200 characters; surrounding whitespace is ignored). Omit before for the first page. Pass its next_before string unchanged as before to continue with the same zone and query. Each page returns items and next_before; null means the end of the matching archive. Optional zone narrows to a room's group. Limit defaults to 20 and must be 1-500.",
    annotations(read_only, idempotent)
)]
async fn listening_history_page(
    ctx: &McpContext,
    zone: Option<String>,
    query: Option<String>,
    before: Option<String>,
    limit: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| {
        b.search_listening_history_page(
            zone.as_deref(),
            query.as_deref(),
            before.as_deref(),
            limit.unwrap_or(20),
        )
    })
    .await
}

#[tool(
    description = "The queue a room's group plays from: its tracks in order (position, title, artist, album, URI), how many there are, and the position playing now (absent when the group isn't playing from its queue). `zone` is a room; `offset` skips that many tracks from the start (default 0); `limit` 1-100, default 50. search_queue finds title, artist or album words across a bounded section and returns exact occurrences with this queue's revision.",
    annotations(read_only, idempotent)
)]
async fn get_queue(
    ctx: &McpContext,
    zone: String,
    offset: Option<u32>,
    limit: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let limit = limit.map_or(50, |n| n.clamp(1, 100));
    with_backend_off_thread(ctx, move |b| b.queue(&zone, offset.unwrap_or(0), limit)).await
}

#[tool(
    description = "List every room: its household (S1/S2), the zone (group) it plays in, and the owner's aliases for it. Any tool's `zone` accepts a room name, Room@S1 / Room@S2, or one of these aliases.",
    annotations(read_only, idempotent)
)]
async fn list_rooms(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::list_rooms).await
}

#[tool(
    description = "Read what is playing across the house in one request. Each group appears once with its household, member rooms, transport status, and current track or station. An unavailable room or track has its own error. Use get_zone_state for the volume or settings of one room.",
    annotations(read_only, idempotent)
)]
async fn get_now_playing(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::now_playing).await
}

#[tool(
    description = "List the zone groups: which rooms play together, in which household (S1/S2), and whether each group is playing, paused or stopped.",
    annotations(read_only, idempotent)
)]
async fn list_zones(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::list_zones).await
}

#[tool(
    description = "What a room is doing right now: its group, whether that group is playing, paused or stopped, the renderer's reported transport_status (ERROR_OCCURRED means a playback failure; absence means unknown), the current track or station (title, artist, position), and the room's volume (and the whole group's, when it plays with others). A track_error means track details could not be read; independently observed transport and levels remain available. Do not mistake an absent track with track_error for an empty source or a playback failure. Call this before changing anything relative ('a bit louder', 'what's playing?'). `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household).",
    annotations(read_only, idempotent)
)]
async fn get_zone_state(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.zone_state(&zone)).await
}

#[tool(
    description = "The zone (group) a room plays in: the rooms grouped with it (coordinator first), the household (S1/S2), whether the group is playing, paused or stopped, and any degraded rooms (e.g. one half of a stereo pair offline). For the current track and volume use get_zone_state. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household).",
    annotations(read_only, idempotent)
)]
async fn get_zone(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.zone(&zone)).await
}

#[tool(
    description = "List the Sonos favorites of the household a room belongs to (tracks, stations, albums and playlists the owner saved in the Sonos app), numbered. Play one with play_favorite. `zone` is any room of that household.",
    annotations(read_only, idempotent)
)]
async fn list_favorites(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.list_favorites(&zone)).await
}

#[tool(
    description = "Play a Sonos favorite in each existing group selected by a room, multi-room alias, all or everywhere; all@S1 / all@S2 selects one household. Groups remain independent. `favorite` is its title (case, accents and punctuation ignored; a unique prefix or all its words in any order will do), its number from list_favorites, or its FV:2/<n> id. Resolve it independently on every selected household; numbers and ids are household-local. Albums and playlists replace each selected queue. All source reads complete before playback changes. One action log and undo cover the set, subject to successful restoration proof; inspect SKIPPED notes for partial speaker failures."
)]
async fn play_favorite(
    ctx: &McpContext,
    zone: String,
    favorite: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.play_favorite(zone, favorite)).await
}

#[tool(
    description = "Diagnose the setup: can the daemon reach the speakers, is Spotify linked in each household, are the listeners bound safely. Each check says pass, warn or fail, what was seen, and what to do about it. Read-only; nothing changes.",
    annotations(read_only, idempotent)
)]
async fn doctor(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::doctor).await
}

#[tool(
    description = "The daemon's own warnings: the kinds storming in the last hour and every kind logged in the last day, with per-hour counts. A quick read of what the daemon is complaining about (events the daemon logged, not your command's result); lighter than `doctor`, which also reads every speaker. Each kind is its source site; a storm's sample message has rooms, the home directory and logins removed.",
    annotations(read_only, idempotent)
)]
async fn diagnostics(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::diagnostics).await
}

#[tool(
    description = "The house's recent actions, newest first: who asked (client), what (intent), the policy decision (allow / clamp / deny) and what happened, and whether each can be undone. Optional `limit` (default 20), `since` (unix seconds) and `client` filter.",
    annotations(read_only, idempotent)
)]
async fn recent_actions(
    ctx: &McpContext,
    limit: Option<u32>,
    since: Option<i64>,
    client: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let query = ActionsQuery {
        client,
        since,
        limit: limit.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
    };
    with_backend_off_thread(ctx, move |b| b.recent_actions(&query)).await
}

#[tool(
    description = "Undo your own most recent action: restore the volumes, grouping and what was playing in the zones it changed. Partial restoration marks the tool result as an error and retains the summary and failures. Inspect those details; the action may already be consumed, so never automatically replay an undo."
)]
async fn undo_last(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::undo_last).await
}

#[tool(
    description = "Play a source in every existing group selected by a room, multi-room alias, all or everywhere; Room@S1 / Room@S2 or all@S1 / all@S2 picks a household. Groups remain independent, without regrouping or synchronized starts. `source_uri` is a Spotify track, album, playlist, artist, episode or show URI/link, or a radio/HTTP stream or Sonos favorite URI. Albums and playlists replace each selected queue. An artist requires the owner's Spotify catalog sign-in and resolves once per request to up to ten top tracks or a bounded album sample; a show resolves to up to ten available episodes from its first page. Every group receives the same ordered selection through its own household's Spotify linkage. Source preparation completes before speaker changes; one action log and undo cover the set subject to restoration proof. Inspect SKIPPED notes for partial speaker failures. Optional `title` labels the request."
)]
async fn play(
    ctx: &McpContext,
    zone: String,
    source_uri: String,
    title: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| {
        b.play(&PlayRequest {
            zone,
            source_uri,
            title,
        })
    })
    .await
}

async fn transport(
    ctx: &McpContext,
    zone: String,
    expected_revision: Option<String>,
    action: TransportAction,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = TransportRequest {
        zone,
        expected_revision,
    };
    with_backend_off_thread(ctx, move |b| b.control_transport(&req, action)).await
}

#[tool(
    description = "Pause the group a room plays in. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room. To keep the reviewed audience, pass the target from resolve_rooms as zone and its revision as expected_revision. A mismatch requires a fresh room review.",
    annotations(idempotent)
)]
async fn pause(
    ctx: &McpContext,
    zone: String,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    transport(ctx, zone, expected_revision, TransportAction::Pause).await
}

#[tool(
    description = "Resume (or start) playback in the group a room plays in. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room. To keep the reviewed audience, pass the target from resolve_rooms as zone and its revision as expected_revision. A mismatch requires a fresh room review.",
    annotations(idempotent)
)]
async fn resume(
    ctx: &McpContext,
    zone: String,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    transport(ctx, zone, expected_revision, TransportAction::Resume).await
}

#[tool(
    description = "Skip to the next track in the group a room plays in. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room. To keep the reviewed audience, pass the target from resolve_rooms as zone and its revision as expected_revision. A mismatch requires a fresh room review."
)]
async fn next(
    ctx: &McpContext,
    zone: String,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    transport(ctx, zone, expected_revision, TransportAction::Next).await
}

#[tool(
    description = "Go back a track in the group a room plays in. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room. To keep the reviewed audience, pass the target from resolve_rooms as zone and its revision as expected_revision. A mismatch requires a fresh room review."
)]
async fn previous(
    ctx: &McpContext,
    zone: String,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    transport(ctx, zone, expected_revision, TransportAction::Previous).await
}

#[tool(
    description = "Move within the track the group a room plays in is on. Give exactly one of `to_secs` (seconds from its start; 0 starts it over) or `by_secs` (seconds from where it is now: 30 skips ahead, -15 goes back; kept within the track). A radio stream has no position to move in. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household) or one of your aliases."
)]
async fn seek(
    ctx: &McpContext,
    zone: String,
    to_secs: Option<u32>,
    by_secs: Option<i64>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| {
        b.seek(&fsonos_api::SeekRequest {
            zone,
            to_secs,
            by_secs,
        })
    })
    .await
}

#[tool(
    description = "Change a room's volume: give exactly one of `volume` (0-100, absolute) or `delta` (-100..100, relative; e.g. +5 for 'a bit louder'). With `group` true the change applies to the room's whole group. The house policy may lower a loud request; the reply then says so. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room."
)]
async fn set_volume(
    ctx: &McpContext,
    zone: String,
    volume: Option<i64>,
    delta: Option<i64>,
    group: Option<bool>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| {
        b.set_volume(&VolumeRequest {
            zone,
            volume,
            delta,
            group: group.unwrap_or(false),
        })
    })
    .await
}

#[tool(
    name = "mute",
    description = "Mute a room, or unmute it with `mute` false (default true). `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to act on every room.",
    annotations(idempotent)
)]
async fn mute_tool(
    ctx: &McpContext,
    zone: String,
    mute: Option<bool>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| {
        b.mute(&MuteRequest {
            zone,
            mute: mute.unwrap_or(true),
        })
    })
    .await
}

#[tool(
    description = "Move the room `zone` into the group that the room `to` plays in, so they play the same thing in sync. Both must be in the same household. Room names are case-insensitive; Room@S1 / Room@S2 picks a household.",
    annotations(idempotent)
)]
async fn group(
    ctx: &McpContext,
    zone: String,
    to: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.group(&GroupRequest { zone, to })).await
}

#[tool(
    description = "Take a room out of its group so it plays on its own. `zone` is a room name (case-insensitive; Room@S1 / Room@S2 picks a household), one of your aliases, or `all`/`everywhere` to break every group up (each group's leading room plays on).",
    annotations(idempotent)
)]
async fn ungroup(ctx: &McpContext, zone: String) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.ungroup(&ZoneRequest { zone })).await
}

#[tool(
    description = "Move the music a room plays to another room, as if it followed you: in one household the group is handed over (or regrouped) without a gap; between households (S1 and S2 never group) set `copy` true to replay the same track, at the same position, there and stop it here. `zone` is the room the music is in, `to` the room it goes to (names case-insensitive; Room@S1 / Room@S2 picks a household; aliases work)."
)]
async fn move_playback(
    ctx: &McpContext,
    zone: String,
    to: String,
    copy: Option<bool>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = MoveRequest {
        zone,
        to,
        copy: copy.unwrap_or(false),
    };
    with_backend_off_thread(ctx, move |b| b.move_playback(&req)).await
}

#[tool(
    description = "Party mode: group every room of a household into one zone. Give `zone` (the room whose group the others join), or `household` (S1, S2: the group playing now leads, else the first room); with a single household, neither.",
    annotations(idempotent)
)]
async fn group_all(
    ctx: &McpContext,
    zone: Option<String>,
    household: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = PartyRequest { zone, household };
    with_backend_off_thread(ctx, move |b| b.group_all(&req)).await
}

async fn dj(
    ctx: &McpContext,
    zone: String,
    tool: &'static str,
    action: DjAction,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.dj_action(tool, zone, action)).await
}

#[tool(
    description = "Start the DJ in every selected group. `zone` accepts a room, multi-room alias, all/everywhere, or all@S1 / all@S2. Each distinct group acts once and keeps its membership; DJs remain independent. Multi-group start checks every selected group's readiness before changes. Inspect SKIPPED notes for incomplete groups; partial results mark the tool result as an error and retain every group outcome. Do not replay a partial batch. It plays from the owner's own library, in any genre, to their taste (songs one at a time, classical works whole, every movement in order) and keeps the queue topped up. Give a mood (dj_moods lists them), structured constraints, or both to apply them before new picks in this one start request. A fresh session selects its first work under these settings; an existing feed keeps already queued works and uses the new settings for later selections. The constraints match dj_steer: include/exclude artists, genres, composers, periods, decades and keywords; min_minutes/max_minutes bound work length; energy_bias is -2 to 2; allow_long admits long works. For example, 'start jazz from the sixties for two hours' is include_genres [\"jazz\"], decades [1960], for_minutes 120; 'start Miles Davis' is include_artists [\"Miles Davis\"]. A supplied mood or constraints replaces the group's previous session steering. for_minutes requires a mood or nonempty constraints; omit it to keep the new steering until cleared. With no mood, constraints or duration, starts under the group's existing steering or time-of-day program. `strict` true keeps every steering filter even when few works match; no match defers new selections while queued music continues. Omit strict for the existing filter relaxation. Strict does not change standing-preference fallback. Selection otherwise uses the same standing preferences as dj_steer."
)]
#[allow(clippy::too_many_arguments)] // the same optional steering vocabulary as dj_steer
async fn dj_start(
    ctx: &McpContext,
    zone: String,
    mood: Option<String>,
    include_composers: Option<Vec<String>>,
    exclude_composers: Option<Vec<String>>,
    include_artists: Option<Vec<String>>,
    exclude_artists: Option<Vec<String>>,
    include_genres: Option<Vec<String>>,
    exclude_genres: Option<Vec<String>>,
    periods: Option<Vec<String>>,
    exclude_periods: Option<Vec<String>>,
    decades: Option<Vec<u16>>,
    exclude_decades: Option<Vec<u16>>,
    include_keywords: Option<Vec<String>>,
    exclude_keywords: Option<Vec<String>>,
    min_minutes: Option<u32>,
    max_minutes: Option<u32>,
    energy_bias: Option<i8>,
    allow_long: Option<bool>,
    strict: Option<bool>,
    for_minutes: Option<u32>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = DjStartRequest {
        zone,
        mood,
        constraints: SteerConstraints {
            include_composers: include_composers.unwrap_or_default(),
            exclude_composers: exclude_composers.unwrap_or_default(),
            include_artists: include_artists.unwrap_or_default(),
            exclude_artists: exclude_artists.unwrap_or_default(),
            include_genres: include_genres.unwrap_or_default(),
            exclude_genres: exclude_genres.unwrap_or_default(),
            periods: periods.unwrap_or_default(),
            exclude_periods: exclude_periods.unwrap_or_default(),
            decades: decades.unwrap_or_default(),
            exclude_decades: exclude_decades.unwrap_or_default(),
            include_keywords: include_keywords.unwrap_or_default(),
            exclude_keywords: exclude_keywords.unwrap_or_default(),
            min_work_minutes: min_minutes,
            max_work_minutes: max_minutes,
            energy_bias: energy_bias.unwrap_or(0),
            allow_long_works: allow_long.unwrap_or(false),
            strict: strict.unwrap_or(false),
        },
        for_secs: for_minutes.map(|m| u64::from(m) * 60),
    };
    with_backend_off_thread(ctx, move |b| b.dj_start(&req)).await
}

#[tool(
    description = "Steer the DJ in every selected group. `zone` accepts a room, multi-room alias, all/everywhere, or all@S1 / all@S2. Each distinct group acts once and keeps its membership; DJs remain independent. Every selected group's direction is validated before changing sessions. Inspect SKIPPED notes for incomplete groups; partial results mark the tool result as an error and retain every group outcome. Do not replay a partial batch. Turn the owner's words into these fields; the daemon never parses language. `mood`: a preset (dj_moods lists them: focus, dinner, sunday-morning, bright, calm, and the owner's own). `include_artists` / `exclude_artists`: any credited artist (\"Miles Davis\", \"The Beatles\"; a classical work's performers count, \"Yo-Yo Ma\"). `include_genres` / `exclude_genres`: the genre tags the library read gave (\"jazz\" finds \"cool jazz\"; every classical work is \"classical\"). `include_composers` / `exclude_composers`: classical composers (\"Bach\", \"J.S. Bach\", \"Saint-Saëns\"). `periods`, for classical works only (a song has none): medieval, renaissance, baroque, classical, romantic, late_romantic, impressionist, modern, contemporary. `decades`: release decades, each by its first year (1960 for the sixties). `exclude_decades` / `exclude_periods`: never these ('no 80s tonight' is exclude_decades [1980]; 'no baroque' is exclude_periods [\"baroque\"]). `include_keywords` / `exclude_keywords`: piano, chamber, orchestral, choral, opera, song and vocal find their forms; other words match whole words. `min_minutes` / `max_minutes`: work length. `energy_bias`: -2 (much calmer) to 2 (much brighter). `allow_long`: let operas and Passions in. `strict`: keep all steering filters, even for a small matching set; if none match, defer new selections while queued music continues. Omit strict for the existing filter relaxation. Strict does not change standing-preference fallback. `for_minutes`: how long, then the time-of-day program returns (omit: until cleared). Examples: 'play some Miles Davis' is include_artists [\"Miles Davis\"]; 'no Beatles today' is exclude_artists [\"The Beatles\"]; 'something calmer for an hour' is energy_bias -1, for_minutes 60; 'no opera' is exclude_keywords [\"opera\"]; 'just piano' is include_keywords [\"piano\"]; 'dinner music' is mood \"dinner\"; 'Bach for the next two hours' is include_composers [\"Bach\"], for_minutes 120; 'jazz from the sixties' is include_genres [\"jazz\"], decades [1960]; 'no classical for now' is exclude_genres [\"classical\"]. A steer replaces the group's previous steering and applies from the DJ's next piece, whether or not it is running. `clear` true, alone, goes back to the time-of-day program. undo_last puts the previous steering back."
)]
#[allow(clippy::too_many_arguments)] // one optional argument per steering field, as agents call it
async fn dj_steer(
    ctx: &McpContext,
    zone: String,
    mood: Option<String>,
    include_composers: Option<Vec<String>>,
    exclude_composers: Option<Vec<String>>,
    include_artists: Option<Vec<String>>,
    exclude_artists: Option<Vec<String>>,
    include_genres: Option<Vec<String>>,
    exclude_genres: Option<Vec<String>>,
    periods: Option<Vec<String>>,
    exclude_periods: Option<Vec<String>>,
    decades: Option<Vec<u16>>,
    exclude_decades: Option<Vec<u16>>,
    include_keywords: Option<Vec<String>>,
    exclude_keywords: Option<Vec<String>>,
    min_minutes: Option<u32>,
    max_minutes: Option<u32>,
    energy_bias: Option<i8>,
    allow_long: Option<bool>,
    strict: Option<bool>,
    for_minutes: Option<u32>,
    clear: Option<bool>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let req = DjSteerRequest {
        zone,
        mood,
        constraints: SteerConstraints {
            include_composers: include_composers.unwrap_or_default(),
            exclude_composers: exclude_composers.unwrap_or_default(),
            include_artists: include_artists.unwrap_or_default(),
            exclude_artists: exclude_artists.unwrap_or_default(),
            include_genres: include_genres.unwrap_or_default(),
            exclude_genres: exclude_genres.unwrap_or_default(),
            periods: periods.unwrap_or_default(),
            exclude_periods: exclude_periods.unwrap_or_default(),
            decades: decades.unwrap_or_default(),
            exclude_decades: exclude_decades.unwrap_or_default(),
            include_keywords: include_keywords.unwrap_or_default(),
            exclude_keywords: exclude_keywords.unwrap_or_default(),
            min_work_minutes: min_minutes,
            max_work_minutes: max_minutes,
            energy_bias: energy_bias.unwrap_or(0),
            allow_long_works: allow_long.unwrap_or(false),
            strict: strict.unwrap_or(false),
        },
        for_secs: for_minutes.map(|m| u64::from(m) * 60),
        clear: clear.unwrap_or(false),
    };
    with_backend_off_thread(ctx, move |b| b.dj_steer(&req)).await
}

#[tool(
    description = "What the DJ plays in the group a room plays in, and why: the song or work (with the movement, i of n, for a classical work), its artist or composer, performers, album, the reason it was chosen (a summary and the weighted factors), the next two works, and the steering in effect (from dj_steer, or the time-of-day program: mood, constraints, how long it lasts). `zone` is a room name.",
    annotations(read_only, idempotent)
)]
async fn dj_status(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.dj_status(&zone)).await
}

#[tool(
    description = "The DJ's moods (built-in and the owner's moods.toml) with their constraints, the time-of-day programs (which mood plays when a zone isn't steered), and the steering in effect now: in `zone`'s group when a room is given, else the house's program. Use a mood's name with dj_steer or dj_start.",
    annotations(read_only, idempotent)
)]
async fn dj_moods(
    ctx: &McpContext,
    zone: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |b| b.dj_moods(zone.as_deref())).await
}

#[tool(
    description = "Skip the DJ's current piece in every selected group. `zone` accepts a room, multi-room alias, all/everywhere, or all@S1 / all@S2. Each distinct group acts once and keeps its membership; DJs remain independent. An idle group's failure does not prevent another selected group from skipping. Inspect SKIPPED notes for incomplete groups; partial results mark the tool result as an error and retain every group outcome. Do not replay a partial batch."
)]
async fn dj_skip(ctx: &McpContext, zone: String) -> McpResult<CompleteResult<FinalCallToolResult>> {
    dj(ctx, zone, "dj_skip", DjAction::Skip).await
}

#[tool(
    description = "Stop the DJ in every selected group. `zone` accepts a room, multi-room alias, all/everywhere, or all@S1 / all@S2. Each distinct group acts once and keeps its membership; DJs remain independent. An idle group's failure does not prevent another selected group from stopping. Inspect SKIPPED notes for incomplete groups; partial results mark the tool result as an error and retain every group outcome. Do not replay a partial batch."
)]
async fn dj_stop(ctx: &McpContext, zone: String) -> McpResult<CompleteResult<FinalCallToolResult>> {
    dj(ctx, zone, "dj_stop", DjAction::Stop).await
}

#[cfg(test)]
mod identity_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use fsonos_core::HouseholdState;
    use fsonos_core::Room;
    use fsonos_core::clock::SystemClock;
    use fsonos_proto::ProtoError;
    use fsonos_types::{Generation, Player, PlayerId, ZoneGroup};
    use std::net::IpAddr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GROUPED_HOUSE: &str = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_DEN" ID="g">
      <ZoneGroupMember UUID="RINCON_DEN" ZoneName="Den" SWGen="2"
        Location="http://192.0.2.10:1400/xml/device_description.xml"/>
      <ZoneGroupMember UUID="RINCON_KIT" ZoneName="Kitchen" SWGen="2"
        Location="http://192.0.2.11:1400/xml/device_description.xml"/>
    </ZoneGroup></ZoneGroups>"#;

    /// Answers topology with the household layout and other actions with
    /// success and `out_args`; records action names.
    #[derive(Default)]
    struct Canned {
        out_args: &'static str,
        sent: Arc<Mutex<Vec<String>>>,
    }

    impl Transport for Canned {
        fn soap_post(
            &self,
            _: IpAddr,
            _: &str,
            action: &str,
            _: &str,
        ) -> Result<String, ProtoError> {
            let action = action
                .trim_matches('"')
                .rsplit('#')
                .next()
                .unwrap_or_default()
                .to_string();
            self.sent.lock().unwrap().push(action.clone());
            let out_args = if action == "GetZoneGroupState" {
                fsonos_proto::soap::args_xml(&[("ZoneGroupState", GROUPED_HOUSE)])
            } else {
                self.out_args.to_string()
            };
            Ok(format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
                 <u:{action}Response xmlns:u=\"urn:x\">{out_args}</u:{action}Response></s:Body></s:Envelope>"
            ))
        }
    }

    /// One S2 household: `Den` coordinating `Kitchen`.
    fn house() -> Vec<HouseholdState> {
        let id = |s: &str| PlayerId(s.into());
        let player = |pid: &str, room: &str| Player {
            id: id(pid),
            room_name: room.into(),
            ip: if pid == "RINCON_DEN" {
                "192.0.2.10"
            } else {
                "192.0.2.11"
            }
            .parse()
            .unwrap(),
            model: String::new(),
            generation: Generation::S2,
        };
        let room = |name: &str, pid: &str| Room {
            name: name.into(),
            primary: id(pid),
            players: vec![id(pid)],
            missing: Vec::new(),
            coordinator: id("RINCON_DEN"),
        };
        vec![HouseholdState {
            players: vec![player("RINCON_DEN", "Den"), player("RINCON_KIT", "Kitchen")],
            groups: vec![ZoneGroup {
                coordinator: id("RINCON_DEN"),
                members: vec![id("RINCON_DEN"), id("RINCON_KIT")],
            }],
            rooms: vec![room("Den", "RINCON_DEN"), room("Kitchen", "RINCON_KIT")],
            ..Default::default()
        }]
    }

    fn backend(
        out_args: &'static str,
        client: Client,
    ) -> (Backend, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let canned = Canned {
            out_args,
            ..Canned::default()
        };
        let sent = Arc::clone(&canned.sent);
        let surveys = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&surveys);
        let survey: Survey = Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(house())
        });
        let b = Backend::new(
            Box::new(canned),
            survey,
            Policy::default(),
            client,
            Box::new(SystemClock),
        );
        (b, sent, surveys)
    }

    /// A daemon that answers every call with `answer` (`None`: none runs),
    /// recording each call.
    struct FakeDaemon {
        answer: Option<serde_json::Value>,
        calls: Mutex<Vec<(String, String, Option<serde_json::Value>)>>,
    }

    impl Daemon for FakeDaemon {
        fn call(
            &self,
            method: &str,
            path: &str,
            body: Option<&serde_json::Value>,
        ) -> Option<Result<serde_json::Value, Failure>> {
            self.calls
                .lock()
                .unwrap()
                .push((method.into(), path.into(), body.cloned()));
            self.answer.clone().map(Ok)
        }
    }

    fn fake(answer: Option<serde_json::Value>) -> Arc<FakeDaemon> {
        Arc::new(FakeDaemon {
            answer,
            calls: Mutex::new(Vec::new()),
        })
    }

    #[test]
    fn strict_standing_avoids_survive_mcp_reads_sets_and_unsets_without_speaker_io() {
        use fsonos_api::surface::dj_prefs::{DjPreferRequest, PreferencesDto};

        for (value, unset) in [(Some("true"), false), (Some("false"), false), (None, true)] {
            let request = DjPreferRequest {
                key: "strict_avoids".into(),
                value: value.map(str::to_owned),
                unset,
            };
            let preferences = PreferencesDto {
                strict_avoids: value == Some("true") && !unset,
                ..PreferencesDto::default()
            };
            let receipt = serde_json::json!({
                "done": "Standing avoid policy saved; the next pick follows it",
                "changed": true,
                "preferences": preferences,
            });
            let daemon = fake(Some(receipt.clone()));
            let (writer, sent, surveys) = backend("", Client::McpStdio);
            let writer = writer.with_daemon(daemon.clone());
            let result = writer.dj_prefer(&request).unwrap();
            assert!(!result.is_error);
            assert_eq!(result.structured_content, Some(receipt));
            assert_eq!(
                *daemon.calls.lock().unwrap(),
                [(
                    "POST".into(),
                    "/dj/preferences".into(),
                    Some(serde_json::to_value(&request).unwrap())
                )]
            );
            assert!(sent.lock().unwrap().is_empty());
            assert_eq!(surveys.load(Ordering::SeqCst), 0);

            let daemon = fake(Some(serde_json::to_value(&preferences).unwrap()));
            let (reader, sent, surveys) = backend("", Client::McpStdio);
            let result = reader.with_daemon(daemon.clone()).dj_preferences().unwrap();
            assert!(!result.is_error);
            assert_eq!(
                result.structured_content,
                Some(serde_json::to_value(&preferences).unwrap())
            );
            assert_eq!(
                *daemon.calls.lock().unwrap(),
                [("GET".into(), "/dj/preferences".into(), None)]
            );
            assert!(sent.lock().unwrap().is_empty());
            assert_eq!(surveys.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn partial_dj_results_keep_all_receipts_and_never_fall_back_or_replay() {
        let receipt = serde_json::json!({
            "done": "Den@S2: the DJ is playing",
            "changed": true,
            "notes": [{
                "code": "SKIPPED",
                "detail": "Kitchen@S1 failed: the renderer refused; do not replay the batch"
            }]
        });
        let daemon = fake(Some(receipt.clone()));
        let (backend, sent, surveys) = backend("", Client::McpStdio);
        let backend = backend.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let start = DjStartRequest {
            zone: "all".into(),
            mood: Some("calm".into()),
            constraints: SteerConstraints {
                exclude_composers: vec!["mahler".into()],
                ..SteerConstraints::default()
            },
            for_secs: Some(900),
        };
        let steer = DjSteerRequest {
            zone: "selected".into(),
            clear: true,
            ..DjSteerRequest::default()
        };
        let results = [
            backend.dj_start(&start),
            backend.dj_steer(&steer),
            backend.dj_action("dj_skip", "everywhere".into(), DjAction::Skip),
            backend.dj_action("dj_stop", "all@S2".into(), DjAction::Stop),
        ];
        for result in results {
            let result = result.unwrap();
            assert!(result.is_error, "incomplete batches are visible to agents");
            assert!(text(&result).contains("Den@S2") && text(&result).contains("Kitchen@S1"));
            let structured = result.structured_content.unwrap();
            assert_eq!(structured["done"], receipt["done"]);
            assert_eq!(structured["notes"], receipt["notes"]);
        }
        let calls = daemon.calls.lock().unwrap();
        assert_eq!(calls.len(), 4, "one request per batch, with no replay");
        assert_eq!(
            calls[0].2.as_ref().unwrap(),
            &serde_json::to_value(&start).unwrap()
        );
        assert_eq!(
            calls[1].2.as_ref().unwrap(),
            &serde_json::to_value(&steer).unwrap()
        );
        assert_eq!(calls[2].2.as_ref().unwrap()["zone"], "everywhere");
        assert_eq!(calls[3].2.as_ref().unwrap()["zone"], "all@S2");
        assert_eq!(
            calls.iter().map(|call| call.1.as_str()).collect::<Vec<_>>(),
            ["/dj/start", "/dj/steer", "/dj/skip", "/dj/stop"]
        );
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(surveys.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stateful_tools_go_to_a_running_daemon() {
        let (b, sent, _) = backend("", Client::McpStdio);
        let daemon = fake(Some(serde_json::json!({
            "done": "the DJ plays in Den's group",
            "changed": true
        })));
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let r = b
            .dj_start(&DjStartRequest {
                zone: "Den".into(),
                mood: None,
                constraints: SteerConstraints::default(),
                for_secs: None,
            })
            .unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert_eq!(text(&r), "the DJ plays in Den's group");
        assert!(sent.lock().unwrap().is_empty(), "nothing sent from here");
        let calls = daemon.calls.lock().unwrap().clone();
        assert_eq!(
            (calls[0].0.as_str(), calls[0].1.as_str()),
            ("POST", "/dj/start")
        );
        assert_eq!(calls[0].2.as_ref().unwrap()["zone"], "Den");

        // A room name is percent-encoded into the path; a list keeps its shape.
        let daemon = fake(Some(serde_json::json!([])));
        let (b, _, _) = backend("", Client::McpStdio);
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let r = b.list_sleep_timers(Some("Living Room")).unwrap();
        assert_eq!(text(&r), "no sleep timer runs");
        assert_eq!(
            r.structured_content.unwrap(),
            serde_json::json!({ "timers": [] })
        );
        assert_eq!(
            daemon.calls.lock().unwrap()[0].1,
            "/sleep?zone=Living%20Room"
        );
    }

    #[test]
    fn invalid_start_steering_is_rejected_before_daemon_or_speaker_io() {
        let (backend, sent, surveys) = backend("", Client::McpStdio);
        let daemon = fake(Some(serde_json::json!({
            "done": "must not be dispatched", "changed": true
        })));
        let backend = backend.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let valid = DjStartRequest {
            zone: "Den".into(),
            constraints: SteerConstraints {
                include_genres: vec!["jazz".into()],
                ..SteerConstraints::default()
            },
            for_secs: Some(7200),
            ..DjStartRequest::default()
        };
        for request in [
            DjStartRequest {
                zone: " ".into(),
                ..valid.clone()
            },
            DjStartRequest {
                constraints: SteerConstraints::default(),
                ..valid.clone()
            },
            DjStartRequest {
                for_secs: Some(8 * 86_400),
                ..valid.clone()
            },
            DjStartRequest {
                constraints: SteerConstraints {
                    energy_bias: 3,
                    ..SteerConstraints::default()
                },
                ..valid
            },
        ] {
            let error = backend.dj_start(&request).unwrap_err();
            assert_eq!(error.data.unwrap()["code"], "INVALID_ARGUMENT");
        }
        assert!(daemon.calls.lock().unwrap().is_empty());
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(surveys.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn moves_and_fades_go_to_a_running_daemon() {
        let daemon = fake(Some(serde_json::json!({
            "done": "moved the music from Kitchen to Den (handed the group over)",
            "changed": true
        })));
        let (b, sent, _) = backend("<CurrentVolume>10</CurrentVolume>", Client::McpStdio);
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let moved = b.move_playback(&MoveRequest {
            zone: "Kitchen".into(),
            to: "Den".into(),
            copy: false,
        });
        assert_eq!(
            text(&moved.unwrap()),
            "moved the music from Kitchen to Den (handed the group over)"
        );
        let faded = b.fade_volume(&fsonos_api::surface::schedules::FadeVolumeRequest {
            zone: "Kitchen".into(),
            volume: 30,
            fade_secs: 5,
        });
        assert!(!faded.unwrap().is_error);
        let paused = b.fade_and_pause(&fsonos_api::surface::schedules::FadePauseRequest {
            zone: "Den".into(),
            fade_secs: 5,
            expected_revision: None,
        });
        assert!(!paused.unwrap().is_error);
        assert!(sent.lock().unwrap().is_empty(), "nothing sent from here");
        let calls = daemon.calls.lock().unwrap().clone();
        let routes: Vec<(&str, &str)> = calls
            .iter()
            .map(|(method, path, _)| (method.as_str(), path.as_str()))
            .collect();
        assert_eq!(
            routes,
            [
                ("POST", "/move"),
                ("POST", "/volume/fade"),
                ("POST", "/pause/fade")
            ]
        );
        assert_eq!(calls[0].2.as_ref().unwrap()["to"], "Den");
        assert_eq!(calls[1].2.as_ref().unwrap()["volume"], 30);
    }

    /// A daemon answering by path: the first `(prefix, answer)` whose prefix
    /// starts `METHOD path`, recording each call.
    struct Routed {
        answers: Vec<(&'static str, serde_json::Value)>,
        calls: Mutex<Vec<String>>,
    }

    impl Daemon for Routed {
        fn call(
            &self,
            method: &str,
            path: &str,
            _: Option<&serde_json::Value>,
        ) -> Option<Result<serde_json::Value, Failure>> {
            let call = format!("{method} {path}");
            let answer = self
                .answers
                .iter()
                .find(|(prefix, _)| call.starts_with(prefix))
                .map(|(_, a)| Ok(a.clone()));
            self.calls.lock().unwrap().push(call);
            answer
        }
    }

    #[test]
    fn announcements_scene_saves_and_the_dj_document_go_to_a_running_daemon() {
        let steering = serde_json::json!({ "source": "none" });
        let daemon = Arc::new(Routed {
            answers: vec![
                (
                    "POST /announce",
                    serde_json::json!({ "done": "announced in Den", "clean": true, "households": [] }),
                ),
                (
                    "PUT /scenes/Evening",
                    serde_json::json!({
                        "name": "Evening", "saved": 0, "groups": [], "volumes": {}, "mutes": {}
                    }),
                ),
                (
                    "GET /dj/moods",
                    serde_json::json!({ "moods": [], "programs": [], "now": steering }),
                ),
                (
                    "GET /zones/",
                    serde_json::json!({ "zone": "Den", "running": true, "steering": steering }),
                ),
                (
                    "GET /zones",
                    serde_json::to_value(fsonos_api::zones::zone_views(&house(), |_| {
                        fsonos_types::TransportState::Unknown
                    }))
                    .unwrap(),
                ),
            ],
            calls: Mutex::new(Vec::new()),
        });
        let (b, _, _) = backend("", Client::McpStdio);
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let req = fsonos_api::surface::announce::AnnounceRequest {
            chime: Some("bell".into()),
            ..Default::default()
        };
        assert_eq!(text(&b.announce(&req).unwrap()), "announced in Den");
        let saved = b.save_scene("Evening").unwrap();
        assert!(
            text(&saved).starts_with("Saved Evening"),
            "{}",
            text(&saved)
        );
        let document: serde_json::Value = serde_json::from_str(&b.dj_document().unwrap()).unwrap();
        let zones = document["zones"].as_array().unwrap();
        assert!(!zones.is_empty() && zones.iter().all(|z| z["running"] == true));
        let calls = daemon.calls.lock().unwrap().clone();
        assert_eq!(
            calls[..4],
            [
                "POST /announce",
                "PUT /scenes/Evening",
                "GET /zones",
                "GET /dj/moods"
            ]
        );
        assert!(
            calls[4..]
                .iter()
                .all(|c| c.starts_with("GET /zones/") && c.ends_with("/dj"))
        );
    }

    #[test]
    fn the_djs_library_feedback_and_preferences_go_to_a_running_daemon() {
        let (b, sent, _) = backend("", Client::McpStdio);
        let daemon = fake(Some(serde_json::json!({
            "done": "a library refresh started",
            "running": true
        })));
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let r = b.dj_sync().unwrap();
        assert_eq!(text(&r), "a library refresh started");
        let r = b.dj_sync_status().unwrap();
        assert!(!r.is_error, "{}", text(&r));
        let feedback = fake(Some(serde_json::json!({
            "zone": "Den",
            "work": "Symphony No. 5",
            "composer": "Ludwig van Beethoven",
            "signal": "like",
            "done": "noted: more like Symphony No. 5"
        })));
        let (b, _, _) = backend("", Client::McpStdio);
        let b = b.with_daemon(Arc::clone(&feedback) as Arc<dyn Daemon>);
        let req = fsonos_api::surface::dj_feedback::DjFeedbackRequest {
            zone: Some("Den".into()),
            signal: "like".into(),
        };
        assert_eq!(
            text(&b.dj_feedback(&req).unwrap()),
            "noted: more like Symphony No. 5"
        );
        assert!(sent.lock().unwrap().is_empty(), "nothing sent from here");
        let paths = |d: &FakeDaemon| {
            d.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, p, _)| format!("{m} {p}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&daemon), ["POST /dj/sync", "GET /dj/sync"]);
        assert_eq!(paths(&feedback), ["POST /dj/feedback"]);
    }

    #[test]
    fn without_a_daemon_running_the_tools_act_here() {
        let (b, sent, _) = backend(
            "<RemainingSleepTimerDuration></RemainingSleepTimerDuration>",
            Client::McpStdio,
        );
        let daemon = fake(None);
        let b = b.with_daemon(Arc::clone(&daemon) as Arc<dyn Daemon>);
        let r = b.list_sleep_timers(Some("Den")).unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert_eq!(daemon.calls.lock().unwrap().len(), 1, "it asked first");
        assert!(
            sent.lock()
                .unwrap()
                .iter()
                .any(|a| a == "GetRemainingSleepTimerDuration"),
            "then read the speaker itself"
        );
    }

    fn text(result: &FinalCallToolResult) -> String {
        serde_json::to_value(result).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn error_text(result: McpResult<FinalCallToolResult>) -> String {
        match result {
            Ok(r) => panic!("expected a tool error, got {}", text(&r)),
            Err(e) => e.message,
        }
    }

    #[test]
    fn list_players_reports_every_player() {
        let (b, _, _) = backend("", Client::McpStdio);
        let r = b.list_players().unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert!(
            text(&r).contains("Den") && text(&r).contains("Kitchen"),
            "{}",
            text(&r)
        );
        // Kitchen plays in Den's group, and both the line and the data say so.
        assert!(text(&r).contains("Kitchen [S2]"), "{}", text(&r));
        assert!(text(&r).contains("(in Den's group)"), "{}", text(&r));
        let structured = r.structured_content.unwrap();
        let players = structured["players"].as_array().unwrap();
        assert_eq!(players.len(), 2);
        assert_eq!(players[0]["room"], "Den");
        assert_eq!(players[0]["generation"], "S2");
        assert_eq!(players[0]["ip"], "192.0.2.10");
        assert_eq!(players[1]["room"], "Kitchen");
        assert_eq!(players[1]["coordinator_room"], "Den");
    }

    #[test]
    fn get_zone_reports_a_rooms_group() {
        let (b, _, _) = backend(
            "<CurrentTransportState>PLAYING</CurrentTransportState>",
            Client::McpStdio,
        );
        let r = b.zone("Kitchen").unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert!(
            text(&r).contains("Den") && text(&r).contains("Kitchen"),
            "{}",
            text(&r)
        );
        let z = r.structured_content.unwrap();
        assert_eq!(z["coordinator_room"], "Den");
        assert!(
            z["members"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m.as_str() == Some("Kitchen"))
        );
    }

    #[test]
    fn standalone_transport_rejects_a_different_audience_before_pausing() {
        let (backend, sent, _) = backend("", Client::McpStdio);
        let stale = TransportRequest {
            zone: "Kitchen".into(),
            expected_revision: Some("0".repeat(64)),
        };
        assert!(
            backend
                .control_transport(&stale, TransportAction::Pause)
                .is_err()
        );
        assert!(!sent.lock().unwrap().iter().any(|action| action == "Pause"));

        let view = backend
            .resolve_rooms("Kitchen")
            .unwrap()
            .structured_content
            .unwrap();
        let reviewed = TransportRequest {
            expected_revision: Some(view["revision"].as_str().unwrap().to_owned()),
            ..stale
        };
        let result = backend
            .control_transport(&reviewed, TransportAction::Pause)
            .unwrap();
        assert!(!result.is_error);
        let sent = sent.lock().unwrap();
        assert_eq!(sent.iter().filter(|action| *action == "Pause").count(), 1);
    }

    #[test]
    fn control_tools_plan_execute_and_report() {
        // A capped caller's resume reads each room's level first (p7vq.13).
        let (b, sent, surveys) = backend("<CurrentVolume>10</CurrentVolume>", Client::McpStdio);
        let r = b
            .control("pause", |h| {
                plan::plan_transport(
                    h,
                    &ZoneRequest {
                        zone: "kitchen".into(),
                    },
                    TransportAction::Pause,
                )
            })
            .unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert_eq!(text(&r), "paused Den's group");
        assert_eq!(r.structured_content.as_ref().unwrap()["changed"], true);
        assert_eq!(*sent.lock().unwrap(), ["GetZoneGroupState", "Pause"]);
        // A second call within the refresh interval reuses the survey.
        b.control("resume", |h| {
            plan::plan_transport(
                h,
                &ZoneRequest { zone: "Den".into() },
                TransportAction::Resume,
            )
        })
        .unwrap();
        assert_eq!(surveys.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fade_volume_ramps_in_steps() {
        let (b, sent, _) = backend("<CurrentVolume>10</CurrentVolume>", Client::McpStdio);
        let r = b
            .fade_volume(&fsonos_api::surface::schedules::FadeVolumeRequest {
                zone: "Kitchen".into(),
                volume: 30,
                fade_secs: 1,
            })
            .unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert!(
            text(&r).starts_with("ramped Kitchen's volume to 30"),
            "{}",
            text(&r)
        );
        let sets = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|a| *a == "SetVolume")
            .count();
        assert!(sets > 1, "a ramp, not a jump: {sets}");
    }

    #[test]
    fn set_tools_reach_every_room_the_zone_names() {
        let (b, sent, _) = backend("", Client::McpStdio);
        // Den and Kitchen share a group: pausing everywhere pauses it once.
        let r = b
            .control_set("pause", |h| {
                plan::plan_transport_set(
                    h,
                    &ZoneRequest {
                        zone: "everywhere".into(),
                    },
                    TransportAction::Pause,
                )
            })
            .unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert_eq!(text(&r), "paused Den's group");
        assert_eq!(*sent.lock().unwrap(), ["GetZoneGroupState", "Pause"]);
        // Muting all mutes each room's own player.
        sent.lock().unwrap().clear();
        b.control_set("mute", |h| {
            plan::plan_mute_set(
                h,
                &MuteRequest {
                    zone: "all".into(),
                    mute: true,
                },
            )
        })
        .unwrap();
        let sent = sent.lock().unwrap();
        assert_eq!(
            sent.iter().filter(|a| *a == "SetMute").count(),
            2,
            "{sent:?}"
        );
    }

    #[test]
    fn agents_get_clamped_volume_with_a_note() {
        let (b, sent, _) = backend("<CurrentVolume>60</CurrentVolume>", Client::McpStdio);
        let r = b
            .control("set_volume", |h| {
                plan::plan_volume(
                    h,
                    &VolumeRequest {
                        zone: "Kitchen".into(),
                        volume: Some(100),
                        delta: None,
                        group: false,
                    },
                )
            })
            .unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert!(
            text(&r).starts_with("Kitchen volume is 70 Note: volume 100 lowered to 70"),
            "{}",
            text(&r)
        );
        let structured = r.structured_content.unwrap();
        assert_eq!(structured["notes"][0]["code"], "VOLUME_CLAMPED");
        assert_eq!(
            *sent.lock().unwrap(),
            [
                "GetZoneGroupState",
                "GetVolume",
                "GetZoneGroupState",
                "SetVolume"
            ]
        );
    }

    #[test]
    fn failures_are_tool_errors_with_codes() {
        let (b, sent, _) = backend("", Client::McpStdio);
        let message = error_text(b.control("pause", |h| {
            plan::plan_transport(
                h,
                &ZoneRequest {
                    zone: "Kitchn".into(),
                },
                TransportAction::Pause,
            )
        }));
        assert!(message.starts_with("UNKNOWN_ROOM: "), "{message}");
        assert!(message.ends_with("Did you mean: Kitchen@S2?"), "{message}");
        assert_eq!(*sent.lock().unwrap(), Vec::<String>::new());
    }

    #[test]
    fn unknown_callers_cannot_control() {
        let (b, sent, surveys) = backend("", Client::Unknown);
        let message = error_text(b.control("pause", |_| unreachable!("denied before planning")));
        assert!(
            message.starts_with("POLICY_DENIED: unknown may not use pause"),
            "{message}"
        );
        assert_eq!(
            (sent.lock().unwrap().len(), surveys.load(Ordering::SeqCst)),
            (0, 0)
        );
    }

    #[test]
    fn zone_state_surfaces_renderer_errors_in_text_and_structured_replies() {
        let reply = "<CurrentTransportState>STOPPED</CurrentTransportState>\
                     <CurrentTransportStatus>ERROR_OCCURRED</CurrentTransportStatus><TrackURI/>";
        let (backend, _, _) = backend(reply, Client::McpStdio);
        let direct = backend.zone_state("Kitchen").unwrap();
        assert!(!direct.is_error);
        assert!(text(&direct).contains("Playback error reported by the speaker"));
        assert_eq!(
            direct.structured_content.as_ref().unwrap()["transport_status"],
            "ERROR_OCCURRED"
        );
        let daemon = fake(direct.structured_content);
        let backend = backend.with_daemon(daemon.clone());
        let forwarded = backend.zone_state("Kitchen").unwrap();
        assert!(!forwarded.is_error);
        assert!(text(&forwarded).contains("Playback error reported by the speaker"));
        assert_eq!(
            forwarded.structured_content.unwrap()["transport_status"],
            "ERROR_OCCURRED"
        );
        assert_eq!(
            *daemon.calls.lock().unwrap(),
            [("GET".into(), "/zones/Kitchen/state".into(), None)]
        );
    }

    #[test]
    fn zone_state_keeps_partial_reads_and_their_error_through_a_daemon() {
        // Transport and levels answered, but TrackURI is missing. This must
        // not claim nothing is playing or discard the observed controls.
        let (backend, _, _) = backend(
            "<CurrentTransportState>PLAYING</CurrentTransportState>\
             <CurrentVolume>18</CurrentVolume><CurrentMute>0</CurrentMute>",
            Client::McpStdio,
        );
        let direct = backend.zone_state("Kitchen").unwrap();
        assert!(!direct.is_error);
        assert!(text(&direct).contains("playing (track details unavailable)"));
        assert!(!text(&direct).contains("nothing"));
        let state = direct.structured_content.unwrap();
        assert_eq!(state["volume"], 18);
        assert!(state["track_error"].is_string());
        assert!(state.get("track").is_none());
        let daemon = fake(Some(state.clone()));
        let forwarded = backend.with_daemon(daemon).zone_state("Kitchen").unwrap();
        assert!(!forwarded.is_error);
        assert!(text(&forwarded).contains("Track details unavailable:"));
        assert_eq!(forwarded.structured_content.unwrap(), state);
    }

    #[test]
    fn list_zones_reports_groups_and_state() {
        let (b, _, _) = backend(
            "<CurrentTransportState>PLAYING</CurrentTransportState>",
            Client::McpStdio,
        );
        let r = b.list_zones().unwrap();
        assert!(!r.is_error, "{}", text(&r));
        assert_eq!(text(&r), "Den + Kitchen [S2]: playing");
        let zones = &r.structured_content.unwrap()["zones"];
        assert_eq!(zones[0]["members"], serde_json::json!(["Den", "Kitchen"]));
    }

    #[test]
    fn without_a_backend_tools_say_not_ready() {
        // The process-wide backend is never installed in unit tests.
        let runtime = asupersync::runtime::RuntimeBuilder::new()
            .worker_threads(1)
            .build()
            .unwrap();
        let ctx = McpContext::new(
            runtime.request_cx_with_budget(asupersync::Budget::INFINITE),
            1,
        );
        let Err(failure) = backend_for(&ctx) else {
            panic!("expected NOT_READY")
        };
        let err = tool_error(&failure);
        assert!(err.message.starts_with("NOT_READY: "), "{}", err.message);
    }
}
