//! A new native playlist from selected music, independently of the live queue.

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::surface::queue::QueueTrackInput;
use fsonos_api::surface::sonos_playlists::{CreateSonosPlaylistRequest, CreatedSonosPlaylistDto};
use fsonos_api::{ErrorCode, Failure};

use super::super::queue_tracks::SelectedTrack;
use super::{Backend, respond, with_backend_off_thread};

impl Backend {
    pub fn create_sonos_playlist(
        &self,
        request: &CreateSonosPlaylistRequest,
    ) -> McpResult<FinalCallToolResult> {
        request
            .validate()
            .map_err(|failure| crate::tool_error(&failure))?;
        let body = serde_json::to_value(request).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) = self.on_daemon::<CreatedSonosPlaylistDto>(
            "POST",
            "/sonos/playlists/create",
            Some(&body),
            CreatedSonosPlaylistDto::text,
        ) {
            return result;
        }
        respond(|| {
            let result = self.surface.create_sonos_playlist(&self.client, request)?;
            Ok((result.text(), result))
        })
    }
}

#[tool(
    description = "Create a new native Sonos saved playlist directly from an ordered selection of 1-10 Spotify tracks or episodes, without replacing or editing the playing queue. zone names a room on the destination household; qualify Room@S1 or Room@S2 when needed. title must be nonblank, at most 1023 UTF-8 bytes, without control characters. Each tracks entry has source_uri (a concrete Spotify track/episode URI or share link) and optional title. Preserve intentional duplicates and supplied order; albums, playlists, artists and shows are not expanded. The server learns this household's Spotify renderer; no Spotify Web API sign-in is needed, but Sonos needs working Spotify linkage. Always creates a distinct native SQ:id, even when a title already exists. Returns the confirmed new playlist, contents revision, total, canonical source_uris, titles and logging status. Uses the existing save_sonos_playlist / house-config permission; playback, queue-edit and volume permissions are not needed. No playback-history undo is claimed. An error after creation reports the assigned SQ:id when known and the confirmed occurrence count. A partial playlist may remain: inspect that exact identity in the original household, never infer it from its title and never automatically replay or delete it."
)]
async fn create_sonos_playlist(
    ctx: &McpContext,
    zone: String,
    title: String,
    tracks: Vec<SelectedTrack>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    let request = CreateSonosPlaylistRequest {
        zone,
        title,
        tracks: tracks.into_iter().map(QueueTrackInput::from).collect(),
    };
    with_backend_off_thread(ctx, move |backend| backend.create_sonos_playlist(&request)).await
}
