//! Native Sonos playlists use the shared household metadata and control path.

mod manage;
pub use manage::{RemoveSonosPlaylist, RenameSonosPlaylist};

mod edit;
pub use edit::{MoveSonosPlaylistTracks, RemoveSonosPlaylistTracks};

mod append;
pub use append::AppendSonosPlaylistTracks;

mod add;
pub use add::AddTracksToSonosPlaylist;
mod create;
pub use create::CreateSonosPlaylist;

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::surface::sonos_playlists::{
    self, PlaySonosPlaylistRequest, SaveSonosPlaylistRequest, SavedSonosPlaylistDto,
    SonosPlaylistContentsRequest, SonosPlaylistDto, SonosPlaylistSearchRequest,
    SonosPlaylistTrackDto, SonosPlaylistTrackRequest, SonosPlaylistTracksDto,
    SonosPlaylistTracksRequest,
};
use fsonos_api::{ErrorCode, Failure};
use serde::Serialize;

use super::{Backend, respond, said, segment, with_backend_off_thread};

/// Preserve successful groups and confirmed ranges while signalling partial
/// delivery to MCP callers. A tool error never triggers a second local attempt.
fn native_tracks_outcome(mut result: FinalCallToolResult) -> FinalCallToolResult {
    if result
        .structured_content
        .as_ref()
        .and_then(|value| serde_json::from_value::<SonosPlaylistTracksDto>(value.clone()).ok())
        .is_some_and(|selected| !selected.complete())
    {
        result.is_error = true;
    }
    result
}

#[derive(Serialize)]
struct PlaylistsDto {
    playlists: Vec<SonosPlaylistDto>,
}

impl Backend {
    /// Resolve an ordered native selection on the chosen daemon in one command.
    pub fn sonos_playlist_tracks(
        &self,
        req: &SonosPlaylistTracksRequest,
    ) -> McpResult<FinalCallToolResult> {
        req.validate()
            .map_err(|failure| crate::tool_error(&failure))?;
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) = self.on_daemon::<SonosPlaylistTracksDto>(
            "POST",
            "/sonos/playlists/tracks",
            Some(&body),
            SonosPlaylistTracksDto::text,
        ) {
            return result.map(native_tracks_outcome);
        }
        respond(|| {
            let selected = self.surface.sonos_playlist_tracks(&self.client, req)?;
            Ok((selected.text(), selected))
        })
        .map(native_tracks_outcome)
    }

    /// Act on the selected daemon's native occurrence once, with no local fallback.
    pub fn sonos_playlist_track(
        &self,
        req: &SonosPlaylistTrackRequest,
    ) -> McpResult<FinalCallToolResult> {
        req.validate()
            .map_err(|failure| crate::tool_error(&failure))?;
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) = self.on_daemon::<SonosPlaylistTrackDto>(
            "POST",
            "/sonos/playlists/track",
            Some(&body),
            SonosPlaylistTrackDto::text,
        ) {
            return result;
        }
        respond(|| {
            let selected = self.surface.sonos_playlist_track(&self.client, req)?;
            Ok((selected.text(), selected))
        })
    }

    /// Inspect the selected daemon's saved playlist, preserving the page's
    /// native identity and revision for explicit continuation.
    pub fn sonos_playlist_contents(
        &self,
        req: &SonosPlaylistContentsRequest,
    ) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = req.path()?;
            let contents = self.read(&path, || {
                self.surface.sonos_playlist_contents(&self.client, req)
            })?;
            Ok((contents.text(), contents))
        })
    }

    pub fn search_sonos_playlist(
        &self,
        req: &SonosPlaylistSearchRequest,
    ) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = req.path()?;
            let matches = self.read(&path, || {
                self.surface.sonos_playlist_search(&self.client, req)
            })?;
            Ok((matches.text(), matches))
        })
    }

    /// Read the selected daemon's household, never a second local catalog.
    pub fn list_sonos_playlists(&self, zone: &str) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let path = format!("/sonos/playlists?zone={}", segment(zone));
            let playlists =
                self.read(&path, || self.surface.sonos_playlists(&self.client, zone))?;
            Ok((
                sonos_playlists::text(&playlists),
                PlaylistsDto { playlists },
            ))
        })
    }

    /// Forward one validated request; failure never causes a local replay.
    pub fn play_sonos_playlist(
        &self,
        req: &PlaySonosPlaylistRequest,
    ) -> McpResult<FinalCallToolResult> {
        req.validate()
            .map_err(|failure| crate::tool_error(&failure))?;
        self.write("/sonos/playlists/play", req, || {
            respond(|| {
                self.surface
                    .play_sonos_playlist(&self.client, req)
                    .map(said)
            })
        })
    }

    /// Create on the selected daemon once; an uncertain or malformed reply
    /// cannot cause a second save through the local speakers.
    pub fn save_sonos_playlist(
        &self,
        req: &SaveSonosPlaylistRequest,
    ) -> McpResult<FinalCallToolResult> {
        req.validate()
            .map_err(|failure| crate::tool_error(&failure))?;
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) = self.on_daemon::<SavedSonosPlaylistDto>(
            "POST",
            "/sonos/playlists/save",
            Some(&body),
            SavedSonosPlaylistDto::text,
        ) {
            return result;
        }
        respond(|| {
            let saved = self.surface.save_sonos_playlist(&self.client, req)?;
            Ok((saved.text(), saved))
        })
    }
}

#[tool(
    description = "List playlists saved on a Sonos household, independently of My Sonos favorites and Spotify's library. zone is any room in that household; Room@S1 or Room@S2 disambiguates equal room names. Each result has its household-local SQ: id and title. Play it with play_sonos_playlist, or append/insert it with add_to_queue's playlist argument. Reads the selected daemon and uses the existing list_favorites permission. No Spotify library sign-in is needed.",
    annotations(read_only, idempotent)
)]
async fn list_sonos_playlists(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| backend.list_sonos_playlists(&zone)).await
}

#[tool(
    description = "Inspect a playlist saved on a Sonos household without replacing the playing queue or changing playback, volume or the DJ. This reads native SQ: contents, not Spotify's cached playlists, and needs no Spotify sign-in. Give zone (Room@S1 or Room@S2 disambiguates households) and playlist as an SQ: id, current catalog number or unambiguous title from list_sonos_playlists. Returns title, artist, album, available duration/art/renderer identity, and exact one-based positions; duplicate tracks remain separate occurrences. limit is 1-100 (default 100). Continue with next_offset, the returned playlist.id and revision as expected_revision. An offset above zero requires the revision; a changed playlist, player or group fails instead of mixing pages. Start a fresh read explicitly after change. Uses list_favorites read permission. Use sonos_playlist_track with the exact playlist.id, item position and revision to play or queue one occurrence; sonos_playlist_tracks selects 1-10 occurrences in the requested order with the same revision proof. play_sonos_playlist or add_to_queue select the whole native playlist.",
    annotations(read_only, idempotent)
)]
async fn sonos_playlist_contents(
    ctx: &McpContext,
    zone: String,
    playlist: String,
    offset: Option<u32>,
    limit: Option<u32>,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| {
        backend.sonos_playlist_contents(&SonosPlaylistContentsRequest {
            zone,
            playlist,
            offset: offset.unwrap_or(0),
            limit: limit.unwrap_or(100),
            expected_revision,
        })
    })
    .await
}

#[tool(
    description = "Find track occurrences in a saved Sonos playlist by title, artist or album. Give the source room (Room@S1 or Room@S2 if needed), the playlist from list_sonos_playlists, and your query. The default limit is 50 matches (1-100). Each match keeps its one-based playlist position, including duplicates. Each call scans a bounded part of the playlist. If complete is false, continue even after an empty page using next_offset, the exact returned playlist.id and revision as expected_revision, with the same zone and query. Restart the search if the playlist changes. Pass the id, revision and positions to sonos_playlist_track or sonos_playlist_tracks to play or queue a selection. Uses list_favorites read permission and needs no Spotify sign-in.",
    annotations(read_only, idempotent)
)]
async fn search_sonos_playlist(
    ctx: &McpContext,
    zone: String,
    playlist: String,
    query: String,
    offset: Option<u32>,
    limit: Option<u32>,
    expected_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| {
        backend.search_sonos_playlist(&SonosPlaylistSearchRequest {
            zone,
            playlist,
            query,
            offset: offset.unwrap_or(0),
            limit: limit.unwrap_or(50),
            expected_revision,
        })
    })
    .await
}

#[tool(
    description = "Replace each selected group's queue with a playlist saved on its Sonos household and start it. zone accepts a room, multi-room alias, all or everywhere; all@S1 / all@S2 selects one household. Existing groups remain independent. Read list_sonos_playlists first, then pass playlist as its SQ: id, numbered position or unambiguous title. Each household resolves its own catalog before any playback changes; ids and numbers are household-local. No Spotify library sign-in is needed. Uses play_favorite permission, volume caps, staged queue replacement and one action log/undo for the set, subject to restoration proof. Inspect SKIPPED notes for partial speaker failures. Use add_to_queue to insert without starting playback. Never automatically retry an uncertain response."
)]
async fn play_sonos_playlist(
    ctx: &McpContext,
    zone: String,
    playlist: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| {
        backend.play_sonos_playlist(&PlaySonosPlaylistRequest { zone, playlist })
    })
    .await
}

#[tool(
    description = "Save the current queue of a room's group as a new playlist on its Sonos household. Give zone (Room@S1 or Room@S2 disambiguates names) and title (nonblank, no control characters, at most 1023 UTF-8 bytes after trimming). The queue must contain tracks. Always creates a new native SQ: id; it cannot overwrite or delete a playlist. Does not start, stop or change playback, queue contents, volume or the DJ. Returns the playlist confirmed in that household's catalog and whether the separate action log was saved. Uses save_sonos_playlist / house-config permission; no Spotify sign-in is needed. Not undoable through action history. Never automatically retry an uncertain response: read list_sonos_playlists for this household first."
)]
async fn save_sonos_playlist(
    ctx: &McpContext,
    zone: String,
    title: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, move |backend| {
        backend.save_sonos_playlist(&SaveSonosPlaylistRequest { zone, title })
    })
    .await
}

#[cfg(test)]
mod tests;

#[tool(
    description = "Play or queue one exact track occurrence from a native Sonos saved playlist. First read sonos_playlist_contents, then pass its exact playlist.id (SQ:n), the item's one-based position, and that page's revision as expected_revision, on the same household/group. mode must be play, next or append. play starts only this track using the speaker's own service metadata and retains the current queue; existing volume caps and DJ handoff apply. next inserts after the current queue occurrence, or appends if the group is not using its queue; append adds at the end. Both queue modes leave playback and volume unchanged and record an exact undo range. The server rereads and validates the occurrence; it never accepts a raw media URI or client metadata. Changed saved contents, group or player return QUEUE_CHANGED and require a fresh contents read. Uses play_favorite permission for play and add_to_queue for queue modes. A failed or uncertain mutation is never automatically retried: inspect playback/queue before a new request."
)]
async fn sonos_playlist_track(
    ctx: &McpContext,
    zone: String,
    playlist: String,
    position: u32,
    expected_revision: String,
    mode: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let mode = mode
        .parse()
        .map_err(|failure| crate::tool_error(&failure))?;
    with_backend_off_thread(ctx, move |backend| {
        backend.sonos_playlist_track(&SonosPlaylistTrackRequest {
            zone,
            playlist,
            position,
            expected_revision,
            mode,
        })
    })
    .await
}

#[tool(
    description = "Play or queue an ordered selection of 1-10 exact track occurrences from one native Sonos saved playlist. First read sonos_playlist_contents, then pass its exact playlist.id (SQ:n), one-based positions in the desired order, and revision as expected_revision, keeping zone as the original source group. Optional target selects another room, saved alias or all@S1/all@S2 within that same household; grouped rooms are addressed once. expected_target_revision optionally binds the physical destination audience from resolve_rooms before source reads or writes. Repeated positions are retained deliberately. mode is required: play stages and verifies the full selection before replacing the queue and starts its first item in NORMAL order; next inserts after the current queue occurrence or appends when another source is selected; append adds at the end. Both queue modes leave playback and volume unchanged and retain exact per-group ranges under one undo action. expected_queue_revision optionally binds one destination queue and is rejected for multiple groups. Playback returns batch and queue modes return queue_batch with each confirmed success or failure; incomplete delivery is a tool error preserving these receipts. All entries are reread and validated before a write using their native service metadata; raw media URIs and client metadata are never accepted. An unavailable entry or changed saved contents/source group/player during preflight rejects all destinations before writes. Uses play_favorite for play and add_to_queue for next/append, with existing caps and action history. An uncertain partial batch is never replayed automatically; inspect the queue and playback before a new request. No Spotify sign-in is needed."
)]
async fn sonos_playlist_tracks(
    ctx: &McpContext,
    zone: String,
    target: Option<String>,
    expected_target_revision: Option<String>,
    playlist: String,
    positions: Vec<u32>,
    expected_revision: String,
    mode: String,
    expected_queue_revision: Option<String>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let mode = mode
        .parse()
        .map_err(|failure| crate::tool_error(&failure))?;
    with_backend_off_thread(ctx, move |backend| {
        backend.sonos_playlist_tracks(&SonosPlaylistTracksRequest {
            zone,
            target,
            expected_target_revision,
            playlist,
            positions,
            expected_revision,
            mode,
            expected_queue_revision,
        })
    })
    .await
}
