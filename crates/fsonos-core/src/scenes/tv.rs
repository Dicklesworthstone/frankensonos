//! Keep TV selection on the physical home-theater player that owns the input.

use super::{SceneSource, sources};
use crate::{CoreError, HouseholdState, control, tv_input};
use fsonos_proto::Transport;
use fsonos_types::{HouseholdId, PlayerId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvInputReference {
    pub player: PlayerId,
    /// Older scenes recorded the player in a renderer URI, without its household.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub household: Option<HouseholdId>,
}

fn changed() -> CoreError {
    CoreError::TargetChanged(
        "the TV input must belong to the scene's original physical coordinator and household"
            .into(),
    )
}

impl TvInputReference {
    pub fn capture<T: Transport + ?Sized>(
        transport: &T,
        households: &[HouseholdState],
        player: &PlayerId,
    ) -> Result<Self, CoreError> {
        let mut owners = households
            .iter()
            .filter(|house| house.player(player).is_some());
        let household = owners
            .next()
            .and_then(|house| house.id.clone())
            .filter(|id| !id.0.trim().is_empty())
            .ok_or_else(changed)?;
        if owners.next().is_some() {
            return Err(changed());
        }
        tv_input::check_player(transport, control::locate(households, player)?)?;
        Ok(Self {
            player: player.clone(),
            household: Some(household),
        })
    }

    pub(super) fn check(
        &self,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), CoreError> {
        if coordinator != &self.player {
            return Err(changed());
        }
        let mut owners = households
            .iter()
            .filter(|house| house.player(coordinator).is_some());
        let owner = owners.next().ok_or_else(changed)?;
        if owners.next().is_some()
            || self
                .household
                .as_ref()
                .is_some_and(|id| owner.id.as_ref() != Some(id))
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn preflight<T: Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), CoreError> {
        self.check(households, coordinator)?;
        tv_input::check_player(transport, control::locate(households, coordinator)?)
    }

    pub(super) fn recall<T: Transport + ?Sized>(
        &self,
        transport: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<bool, CoreError> {
        self.check(households, coordinator)?;
        let prepared = tv_input::PreparedTvInput::prepare(
            transport,
            control::locate(households, coordinator)?,
        )?;
        sources::confirm_audience(transport, households, coordinator)?;
        if prepared.is_selected() {
            prepared.confirm(transport, households, coordinator)?;
            return Ok(false);
        }
        prepared.select(transport, households, coordinator)?;
        Ok(true)
    }
}

pub(super) fn legacy_uri(source: &SceneSource) -> Option<&str> {
    match source {
        SceneSource::Uri { uri, .. } | SceneSource::Favorite { uri: Some(uri), .. }
            if tv_input::is_tv_input_uri(uri) =>
        {
            Some(uri)
        }
        _ => None,
    }
}

pub(super) fn from_legacy(uri: &str) -> Result<TvInputReference, CoreError> {
    let id = uri
        .strip_prefix("x-sonos-htastream:")
        .and_then(|s| s.strip_suffix(":spdif"))
        .ok_or_else(changed)?;
    let player = PlayerId(id.to_owned());
    if !tv_input::is_local_tv_input_uri(uri, &player) {
        return Err(changed());
    }
    Ok(TvInputReference {
        player,
        household: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenes::from_stored;
    use crate::store::StoredScene;
    use serde_json::json;

    #[test]
    fn older_tv_scenes_keep_the_original_player_and_discard_signal_state() {
        for source in [
            json!({"kind":"uri","uri":"x-sonos-htastream:original:spdif","metadata":"old"}),
            json!({"kind":"favorite","name":"TV","uri":"x-sonos-htastream:original:spdif"}),
        ] {
            let stored = StoredScene {
                name: "TV".into(),
                updated: 1,
                spec: json!({
                    "name":"TV","groups":[{"coordinator":"Theater","source":source,"playing":false}]
                })
                .to_string(),
            };
            let scene = from_stored(&stored).unwrap();
            let group = &scene.groups[0];
            assert_eq!(group.playing, None);
            let SceneSource::TvInput { input } = &group.source else {
                panic!("expected TV input")
            };
            assert_eq!(input.player.0, "original");
            assert!(input.check(&[], &PlayerId("replacement".into())).is_err());
        }
        assert!(from_legacy("x-sonos-htastream:original:other").is_err());
    }
}
