//! Select the local home-theater input on the player that owns it. The
//! renderer takes over when TV audio arrives; a separate Play is unnecessary.

use crate::control::{SourceDestination, locate};
use crate::{CoreError, HouseholdState};
use fsonos_proto::description::parse_device_description;
use fsonos_proto::{ProtoError, Transport, control, ssdp};
use fsonos_types::{Player, PlayerId};

/// The home-theater service, advertised by players with a TV input.
const HT_CONTROL: &str = "urn:schemas-upnp-org:service:HTControl:1";

/// A renderer TV source, including malformed or foreign inputs that must never
/// be replayed as ordinary media.
#[must_use]
pub fn is_tv_input_uri(uri: &str) -> bool {
    uri.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("x-sonos-htastream"))
}

fn source_uri(player: &PlayerId) -> String {
    format!("x-sonos-htastream:{}:spdif", player.0)
}

/// Whether this is the canonical local TV source of the addressed player.
#[must_use]
pub fn is_local_tv_input_uri(uri: &str, player: &PlayerId) -> bool {
    valid_player_id(player) && uri == source_uri(player)
}

fn valid_player_id(player: &PlayerId) -> bool {
    !player.0.is_empty()
        && player.0.len() <= 128
        && player
            .0
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// Retain the addressed player, group, boot epoch and current source between
/// admission and dispatch. The caller supplies only a room, never a URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedTvInput {
    coordinator: PlayerId,
    destination: SourceDestination,
}

pub(crate) fn check_player<T: Transport + ?Sized>(
    transport: &T,
    player: &Player,
) -> Result<(), CoreError> {
    if !valid_player_id(&player.id) {
        return Err(ProtoError::Malformed("invalid TV input player identifier".into()).into());
    }
    let description =
        parse_device_description(&transport.http_get(&ssdp::description_url(player.ip))?)?;
    if description.udn != player.id {
        return Err(CoreError::TargetChanged(
            "the TV input address now belongs to a different player".into(),
        ));
    }
    if !description.is_renderer() || !description.has_service(HT_CONTROL) {
        return Err(CoreError::TvInputUnavailable(format!(
            "{} does not advertise a TV input",
            player.room_name
        )));
    }
    Ok(())
}

impl PreparedTvInput {
    pub fn prepare<T: Transport + ?Sized>(
        transport: &T,
        player: &Player,
    ) -> Result<Self, CoreError> {
        check_player(transport, player)?;
        Ok(Self {
            coordinator: player.id.clone(),
            destination: SourceDestination::read(transport, player.ip, &player.id)?,
        })
    }

    /// Whether the verified destination already had its local TV input selected.
    pub(crate) fn is_selected(&self) -> bool {
        self.destination
            .has_source(&source_uri(&self.coordinator), "")
    }

    pub fn confirm<T: Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), CoreError> {
        if coordinator != &self.coordinator {
            return Err(CoreError::TargetChanged(
                "the TV input player changed".into(),
            ));
        }
        let player = locate(households, coordinator)?;
        check_player(transport, player)?;
        if self.destination != SourceDestination::read(transport, player.ip, coordinator)? {
            return Err(CoreError::TargetChanged(
                "the TV input's group, player or current source changed".into(),
            ));
        }
        Ok(())
    }

    pub fn select<T: Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), CoreError> {
        self.confirm(transport, households, coordinator)?;
        let host = locate(households, coordinator)?.ip;
        let uri = source_uri(coordinator);
        // TV selection never requires a queue operation, Play or a transport
        // state assertion (a connected TV may be off or silent).
        if let Err(error @ ProtoError::SoapFault { code: 1.., .. }) =
            control::set_av_transport_uri(transport, host, &uri, "")
        {
            return Err(error.into());
        }
        // An ambiguous acknowledgement gets one read-back, never another write.
        let selected = SourceDestination::read(transport, host, coordinator);
        if selected.is_ok_and(|now| self.destination.same_group(&now) && now.has_source(&uri, "")) {
            Ok(())
        } else {
            Err(CoreError::Uncertain(
                "TV source selection could not be confirmed on the original group; inspect the room before trying again".into()
            ))
        }
    }
}

#[cfg(test)]
mod tests;
