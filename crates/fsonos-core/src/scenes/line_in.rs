//! Exact physical inputs retained across scene recalls and scheduled regrouping.

use super::sources;
use crate::{CoreError, HouseholdState, audio_inputs, control};
use fsonos_proto::{Transport, audio_in, control as soap};
use fsonos_types::{HouseholdId, PlayerId, TransportState};
use serde::{Deserialize, Serialize};

/// A discovered input in one household, including a stereo pair's secondary
/// jack. Labels are display context; the household and player select the input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineInReference {
    pub household: HouseholdId,
    pub player: PlayerId,
    pub room: String,
    pub name: String,
}

fn invalid(detail: impl std::fmt::Display) -> CoreError {
    CoreError::LineInChanged(format!("saved line-in scene refused: {detail}"))
}

fn household<'a>(
    households: &'a [HouseholdState],
    player: &PlayerId,
) -> Result<&'a HouseholdId, CoreError> {
    let mut owners = households
        .iter()
        .filter(|house| house.player(player).is_some());
    let owner = owners
        .next()
        .ok_or_else(|| CoreError::UnknownPlayer(player.0.clone()))?;
    if owners.next().is_some() {
        return Err(invalid("the selected player's household is ambiguous"));
    }
    owner
        .id
        .as_ref()
        .filter(|id| !id.0.trim().is_empty())
        .ok_or_else(|| invalid("the selected household has no confirmed identity"))
}

impl LineInReference {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.household.0.trim().is_empty()
            || self.household.0.len() > 1024
            || self.household.0.chars().any(char::is_control)
            || self.room.trim().is_empty()
            || self.room.len() > 4096
            || self.name.len() > 4096
            || self
                .room
                .chars()
                .chain(self.name.chars())
                .any(char::is_control)
        {
            return Err(
                "a line-in scene needs its household, exact player and input labels".into(),
            );
        }
        audio_in::source_uri(&self.player).map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Read and bind an exact input without changing the speakers. The room
    /// may currently be a member that the scene will make coordinator later.
    pub fn capture<T: Transport + ?Sized>(
        transport: &T,
        households: &[HouseholdState],
        destination: &PlayerId,
        source: &PlayerId,
    ) -> Result<Self, CoreError> {
        let owner = household(households, destination)?.clone();
        if household(households, source)? != &owner {
            return Err(invalid(
                "the input and destination must share one household",
            ));
        }
        let source = audio_inputs::check_input(transport, households, destination, source)?;
        let input = Self {
            household: owner,
            player: source.player,
            room: source.room,
            name: source.name,
        };
        input.validate().map_err(invalid)?;
        Ok(input)
    }

    pub(super) fn check_household(
        &self,
        households: &[HouseholdState],
        destination: &PlayerId,
    ) -> Result<(), CoreError> {
        self.validate().map_err(invalid)?;
        if household(households, destination)? != &self.household
            || household(households, &self.player)? != &self.household
        {
            return Err(invalid(
                "the input or target room no longer belongs to the saved household; save the scene again",
            ));
        }
        Ok(())
    }

    pub(super) fn resolve<T: Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        destination: &PlayerId,
    ) -> Result<(), CoreError> {
        self.check_household(households, destination)?;
        audio_inputs::check_input(transport, households, destination, &self.player)?;
        Ok(())
    }
}

pub(super) fn recall<T: Transport + ?Sized>(
    transport: &T,
    households: &[HouseholdState],
    coordinator: &PlayerId,
    input: &LineInReference,
    start: bool,
) -> Result<bool, String> {
    let run = || -> Result<bool, CoreError> {
        input.resolve(transport, households, coordinator)?;
        sources::confirm_audience(transport, households, coordinator)?;
        let prepared = audio_inputs::prepare(transport, households, coordinator, &input.player)?;
        // A second recall still validates the physical input and audience,
        // but does not interrupt an already-correct source or repeat Play.
        let host = control::locate(households, coordinator)?.ip;
        let media = soap::get_media_info(transport, host)?;
        let state = soap::get_transport_info(transport, host)?;
        if media.uri == audio_in::source_uri(&input.player)?
            && state.status != "ERROR_OCCURRED"
            && if start {
                state.state == TransportState::Playing
            } else {
                matches!(
                    state.state,
                    TransportState::Paused | TransportState::Stopped
                )
            }
        {
            prepared.confirm(transport, households, coordinator)?;
            return Ok(false);
        }
        sources::confirm_audience(transport, households, coordinator)?;
        if start {
            audio_inputs::play_prepared(transport, households, coordinator, &prepared)?;
        } else {
            audio_inputs::load_prepared(transport, households, coordinator, &prepared)?;
        }
        Ok(true)
    };
    run().map_err(|error| error.to_string())
}
