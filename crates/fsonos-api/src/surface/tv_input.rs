//! Select the TV input on the physical home-theater room that owns it.

use fsonos_core::policy::Client;
use fsonos_core::tv_input::PreparedTvInput;
use fsonos_proto::Transport;

use super::Surface;
use crate::plan::{Rooms, resolve};
use crate::request::zone_name;
use crate::{Command, ErrorCode, Failure, OutcomeDto, ZoneRequest};

pub(crate) fn plan_tv_input(
    transport: &dyn Transport,
    rooms: &Rooms<'_>,
    zone: &str,
) -> Result<Command, Failure> {
    let target = resolve(rooms, zone_name("zone", zone)?)?;
    if target.player.id != target.coordinator.id {
        return Err(Failure::new(
            ErrorCode::NotCoordinator,
            format!(
                "{} must lead its group to select its own TV input",
                target.room.name
            ),
        )
        .with_hint(
            "Ungroup the TV room or group the other rooms under it, then select TV audio.",
        ));
    }
    Ok(Command::TvInput {
        coordinator: target.player.id.clone(),
        prepared: PreparedTvInput::prepare(transport, target.player)?,
    })
}

impl Surface {
    pub fn tv_input(&self, client: &Client, request: &ZoneRequest) -> Result<OutcomeDto, Failure> {
        self.control_set_io(client, "play", |transport, rooms| {
            Ok(vec![plan_tv_input(transport, rooms, &request.zone)?])
        })
    }
}
