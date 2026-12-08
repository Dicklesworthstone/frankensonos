//! One read of what each group is playing, across both households.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::playback::PlayerPlayback;
use fsonos_core::policy::Client;
use fsonos_types::{Player, TransportState};
use serde::{Deserialize, Serialize};
use std::time::Instant;

use super::{Surface, together};
use crate::zones::{transport_state_name, zone_groups};
use crate::{ErrorCode, Failure, TrackDto, ZoneDto};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NowPlayingDto {
    /// One row per coordinator, sorted by household and room.
    pub groups: Vec<GroupPlaybackDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GroupPlaybackDto {
    pub zone: ZoneDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackDto>,
    /// Why transport state is unknown for this group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_error: Option<String>,
    /// Why the track could not be read, including when transport is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_error: Option<String>,
}

impl NowPlayingDto {
    #[must_use]
    pub fn summary(&self) -> String {
        let mut lines = Vec::with_capacity(self.groups.len());
        for group in &self.groups {
            let mut details = vec![group.zone.transport_state.clone()];
            if let Some(status) = group.transport_status.as_deref().filter(|s| *s != "OK") {
                details.push(format!("renderer {status}"));
            }
            if let Some(track) = &group.track {
                let title = track.title.as_deref().unwrap_or(&track.uri);
                details.push(match &track.creator {
                    Some(artist) => format!("{title} by {artist}"),
                    None => title.to_owned(),
                });
            }
            if let Some(error) = &group.transport_error {
                details.push(format!("transport unavailable ({error})"));
            }
            if let Some(error) = &group.track_error {
                details.push(format!("track unavailable ({error})"));
            }
            lines.push(format!(
                "{} [{}]  {}",
                group.zone.members.join(" + "),
                group.zone.household,
                details.join(" · ")
            ));
        }
        lines.join("\n")
    }
}

impl Surface {
    /// Use one topology survey and query only each coordinator's transport and track.
    pub fn now_playing(&self, client: &Client) -> Result<NowPlayingDto, Failure> {
        let guard = self.guard(client);
        for tool in ["get_now_playing", "list_zones", "get_zone_state"] {
            guard.authorize(tool, true)?;
        }
        let households = self.households()?;
        let groups = zone_groups(&households, |_| TransportState::Unknown);
        if groups.is_empty() {
            return Err(Failure::new(ErrorCode::NotReady, "no Sonos rooms answered"));
        }
        let groups = together(&groups, |(zone, household, coordinator)| {
            let mut row = GroupPlaybackDto {
                zone: zone.clone(),
                transport_status: None,
                track: None,
                transport_error: None,
                track_error: None,
            };
            let Some(player) = household.player(coordinator) else {
                let error = "No address for this group's coordinator.".to_owned();
                row.transport_error = Some(error.clone());
                row.track_error = Some(error);
                return row;
            };
            let heard = self
                .live()
                .and_then(|live| live.current_player(coordinator));
            match self.playback_transport(player, heard.as_ref()) {
                Ok((state, status)) => {
                    row.zone.transport_state = transport_state_name(state).to_owned();
                    row.transport_status = status;
                }
                Err(error) => row.transport_error = Some(error.detail),
            }
            (row.track, row.track_error) = self.playback_track(player, heard.as_ref());
            row
        });
        Ok(NowPlayingDto { groups })
    }

    pub(super) fn playback_transport(
        &self,
        player: &Player,
        group: Option<&PlayerPlayback>,
    ) -> Result<(TransportState, Option<String>), Failure> {
        Ok(match group {
            Some(group) if group.transport.is_some() => (
                group.transport.unwrap_or(TransportState::Unknown),
                group.transport_status.clone(),
            ),
            _ => {
                let transport =
                    fsonos_proto::control::get_transport_info(&*self.transport, player.ip)
                        .map_err(Failure::from)
                        .inspect_err(|f| self.notice(f))?;
                (
                    transport.state,
                    (!transport.status.trim().is_empty())
                        .then(|| transport.status.trim().to_owned()),
                )
            }
        })
    }

    pub(super) fn playback_track(
        &self,
        player: &Player,
        group: Option<&PlayerPlayback>,
    ) -> (Option<TrackDto>, Option<String>) {
        if let Some(track) = group.and_then(|g| crate::live::track(g, Instant::now())) {
            return (Some(track), None);
        }
        let selected_tv = || {
            let media = fsonos_proto::control::get_media_info(&*self.transport, player.ip).ok()?;
            TrackDto::from_tv_input(&media.uri, None)
        };
        match fsonos_proto::control::get_position_info(&*self.transport, player.ip) {
            Ok(position) => (
                TrackDto::from_position(&position).or_else(selected_tv),
                None,
            ),
            Err(error) => {
                // Some renderers omit TrackURI or decline GetPositionInfo for
                // live inputs. A failed network connection needs no second read.
                if matches!(
                    error,
                    fsonos_proto::ProtoError::Malformed(_)
                        | fsonos_proto::ProtoError::SoapFault { .. }
                ) && let Some(tv) = selected_tv()
                {
                    return (Some(tv), None);
                }
                let failure = Failure::from(error);
                self.notice(&failure);
                (None, Some(failure.detail))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::testing::{households, surface};

    #[test]
    fn selected_tv_is_visible_even_with_no_signal_or_track() {
        for reply in [
            "<CurrentTransportState>STOPPED</CurrentTransportState><TrackURI></TrackURI>\
             <CurrentURI>x-sonos-htastream:RINCON_TEST:spdif</CurrentURI>",
            "<CurrentTransportState>STOPPED</CurrentTransportState>\
             <CurrentURI>x-sonos-htastream:RINCON_TEST:spdif</CurrentURI>",
        ] {
            let (surface, _) = surface(reply, households());
            let report = surface.now_playing(&Client::Cli).unwrap();
            assert!(!report.groups.is_empty());
            for group in report.groups {
                let track = group.track.unwrap();
                assert_eq!(track.title.as_deref(), Some("TV audio"));
                assert_eq!(track.queue_position, None);
                assert_eq!(track.position_secs, None);
                assert_eq!(group.zone.transport_state, "stopped");
            }
        }
    }

    #[test]
    fn missing_coordinator_does_not_hide_the_other_households_music() {
        let mut houses = households();
        houses[0].players.retain(|p| p.room_name != "Den");
        let (surface, calls) = surface(
            "<CurrentTransportState>PLAYING</CurrentTransportState><TrackURI>test:track</TrackURI>",
            houses,
        );
        let report = surface.now_playing(&Client::Cli).unwrap();
        assert_eq!(report.groups.len(), 4);
        let missing = report
            .groups
            .iter()
            .find(|g| g.zone.coordinator_room == "Den")
            .unwrap();
        assert_eq!(missing.zone.transport_state, "unknown");
        assert!(missing.transport_error.is_some() && missing.track.is_none());
        let other = report
            .groups
            .iter()
            .find(|g| g.zone.household == "S2" && g.zone.coordinator_room == "Kitchen")
            .unwrap();
        assert_eq!(other.track.as_ref().unwrap().uri, "test:track");
        assert_eq!(other.zone.transport_state, "playing");
        assert_eq!(calls.lock().unwrap().len(), 6);
    }
}

#[cfg(test)]
mod outage_tests;
