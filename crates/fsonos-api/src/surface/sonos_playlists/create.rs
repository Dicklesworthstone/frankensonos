//! Build a new saved playlist directly from selected music. The playing queue
//! is not a staging area, and no playback permission or Web API grant is needed.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::policy::Client;
use fsonos_core::{control, playlists};
use serde::{Deserialize, Serialize};

use super::{SAVE, SonosPlaylistDto, Surface};
use crate::execute::spotify_failure;
use crate::surface::queue::{PlayTracksRequest, QueueTrackInput};
use crate::{ErrorCode, Failure};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSonosPlaylistRequest {
    /// A room in the destination household; grouped rooms use their coordinator.
    pub zone: String,
    /// A new title; equal titles create distinct playlists, never replacements.
    pub title: String,
    /// 1–10 exact Spotify track or episode occurrences, in the requested order.
    pub tracks: Vec<QueueTrackInput>,
}

impl CreateSonosPlaylistRequest {
    pub fn validate(&self) -> Result<(), Failure> {
        self.normalized().map(|_| ())
    }

    fn normalized(&self) -> Result<Self, Failure> {
        let title = playlists::validate_title(&self.title).map_err(Failure::invalid)?;
        let selection = PlayTracksRequest {
            zone: self.zone.clone(),
            tracks: self.tracks.clone(),
            expected_revision: None,
        }
        .normalized()?;
        Ok(Self {
            zone: selection.zone,
            title: title.into(),
            tracks: selection.tracks,
        })
    }
}

/// Every requested occurrence has been confirmed in this new native playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreatedSonosPlaylistDto {
    pub done: String,
    pub zone: String,
    pub playlist: SonosPlaylistDto,
    pub revision: String,
    pub total: u32,
    pub source_uris: Vec<String>,
    pub titles: Vec<String>,
    pub logged: bool,
}

impl CreatedSonosPlaylistDto {
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = format!("{}\nRevision: {}\n", self.done, self.revision);
        if !self.logged {
            text.push_str(
                "The new playlist was confirmed, but the action log could not be written; do not repeat this creation.\n",
            );
        }
        text
    }
}

impl Surface {
    pub fn create_sonos_playlist(
        &self,
        client: &Client,
        req: &CreateSonosPlaylistRequest,
    ) -> Result<CreatedSonosPlaylistDto, Failure> {
        // Creation shares the established save_sonos_playlist/house-config
        // authority, independently of playback and queue-edit permissions.
        self.authorize_logged(client, SAVE)?;
        let asked = req.normalized()?;
        let intent = format!(
            "create_sonos_playlist: {} {:?}, {} selected occurrences",
            asked.zone,
            asked.title,
            asked.tracks.len(),
        );
        let _creating = self.log.as_ref().map(|log| {
            log.restoring
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let result: Result<CreatedSonosPlaylistDto, Failure> = (|| {
            let (households, group) = self.queue_households(client, &asked.zone)?;
            let player = control::locate(&households, &group.coordinator)?;
            let selection: Vec<_> = asked
                .tracks
                .iter()
                .map(|track| {
                    (
                        track.source_uri.as_str(),
                        track.title.as_deref().unwrap_or(&track.source_uri),
                    )
                })
                .collect();
            let tracks = playlists::prepare_spotify_tracks(
                &*self.transport,
                &households,
                &group.coordinator,
                &selection,
            )
            .map_err(spotify_failure)?;
            self.guard(client).authorize(SAVE, false)?;
            self.queue_group_unchanged(player.ip, &group)?;
            let created = playlists::create_tracks(
                &*self.transport,
                &households,
                &group.coordinator,
                &asked.title,
                &tracks,
            )?;
            Ok(CreatedSonosPlaylistDto {
                done: format!(
                    "created Sonos playlist {:?} ({}) with {} selected occurrences on {}'s household",
                    created.playlist.title, created.playlist.id, created.total, player.room_name,
                ),
                zone: player.room_name.clone(),
                playlist: SonosPlaylistDto::from(&created.playlist),
                revision: created.revision,
                total: created.total,
                source_uris: asked
                    .tracks
                    .iter()
                    .map(|track| track.source_uri.clone())
                    .collect(),
                titles: tracks.into_iter().map(|track| track.title).collect(),
                logged: false,
            })
        })();
        match result {
            Ok(mut created) => {
                created.logged =
                    self.record(client, intent, "allow".into(), created.done.clone(), None);
                Ok(created)
            }
            Err(mut failure) => {
                if failure.code == ErrorCode::OutcomeUncertain {
                    failure = failure.with_hint(
                        "Read saved playlists on the original household and inspect the exact SQ: id reported, if available. A partial playlist may exist; do not repeat the creation or infer its identity from its title.",
                    );
                }
                self.notice(&failure);
                let decision = if failure.code == ErrorCode::PolicyDenied {
                    format!("deny: {}", failure.detail)
                } else {
                    "allow".into()
                };
                self.record(
                    client,
                    intent,
                    decision,
                    format!("failed: {}", failure.detail),
                    None,
                );
                Err(failure)
            }
        }
    }
}

#[cfg(test)]
mod tests;
