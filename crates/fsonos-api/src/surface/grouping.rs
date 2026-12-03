//! Admit group edits against the selected rooms' current topology.

use fsonos_core::policy::Client;
use fsonos_core::{ControlTarget, HouseholdState, control, resolve_room};
use fsonos_proto::ssdp::description_url;
use fsonos_proto::topology::ZoneGroupState;
use fsonos_types::PlayerId;
use std::net::IpAddr;

use super::{Surface, room_view, set_runs};
use crate::plan::{plan_group, plan_ungroup_targets, resolve, resolve_set};
use crate::{ErrorCode, Failure, GroupRequest, OutcomeDto, ZoneRequest};

struct Endpoint {
    player: PlayerId,
    host: IpAddr,
    boot: Option<u32>,
}

fn retain_endpoints(topology: &mut ZoneGroupState, verified: &[Endpoint]) -> Result<(), Failure> {
    for endpoint in verified {
        let members = || {
            topology
                .groups
                .iter()
                .flat_map(|group| &group.members)
                .flat_map(|member| std::iter::once(member).chain(&member.satellites))
        };
        let original = members().find(|member| member.uuid == endpoint.player);
        if original.is_none_or(|member| member.boot_seq != endpoint.boot)
            || members()
                .any(|member| member.uuid != endpoint.player && member.ip() == Some(endpoint.host))
        {
            return Err(Failure::new(
                ErrorCode::NotCoordinator,
                "a verified grouping endpoint changed boot or address ownership",
            ));
        }
        // Another selected room may still advertise this player's old
        // Location. Preserve only addresses independently proved in this
        // request, including the same boot and unchanged physical room.
        for group in &mut topology.groups {
            for member in &mut group.members {
                if member.uuid == endpoint.player {
                    member.location = description_url(endpoint.host);
                }
                for satellite in &mut member.satellites {
                    if satellite.uuid == endpoint.player {
                        satellite.location = description_url(endpoint.host);
                    }
                }
            }
        }
    }
    fsonos_core::topology::validate(topology)?;
    Ok(())
}

impl Surface {
    /// Group the named physical room into the named destination's current
    /// group, including when the live cache still says they are together.
    pub fn group(&self, client: &Client, request: &GroupRequest) -> Result<OutcomeDto, Failure> {
        self.authorize_logged(client, "group")?;
        let (zone, to) = request.zones()?;
        let households = self.households()?;
        let aliases = self.aliases();
        let rooms = room_view(&households, aliases.as_ref(), client);
        let mover = resolve(&rooms, zone).map_err(|failure| self.explain(failure))?;
        let destination = resolve(&rooms, to).map_err(|failure| self.explain(failure))?;
        if !std::ptr::eq(mover.household, destination.household) {
            return Err(Failure::new(
                ErrorCode::CrossHouseholdGroup,
                "rooms in different households cannot be grouped",
            ));
        }
        let request = GroupRequest {
            zone: mover.room.primary.0.clone(),
            to: destination.room.primary.0.clone(),
        };
        let current = self.grouping_households(&households, &[mover, destination])?;
        let command = plan_group(&current, &request)?;
        self.control_prepared_set(
            client,
            "group",
            &current,
            vec![command],
            set_runs::Execution::Ordinary,
        )
    }

    /// Separate the selected physical rooms using the current group leaders.
    /// Members leave first; a selected leader keeps playing once it is alone.
    pub fn ungroup(&self, client: &Client, request: &ZoneRequest) -> Result<OutcomeDto, Failure> {
        self.authorize_logged(client, "ungroup")?;
        let households = self.households()?;
        let aliases = self.aliases();
        let rooms = room_view(&households, aliases.as_ref(), client);
        let targets =
            resolve_set(&rooms, request.zone()?).map_err(|failure| self.explain(failure))?;
        let current = self.grouping_households(&households, &targets)?;
        let targets = targets
            .iter()
            .map(|target| resolve_room(&current, &target.room.primary.0))
            .collect::<Result<Vec<_>, _>>()?;
        let commands = plan_ungroup_targets(&targets);
        self.control_prepared_set(
            client,
            "ungroup",
            &current,
            commands,
            set_runs::Execution::Ordinary,
        )
    }

    /// Read only the requested room endpoints. Each response must retain the
    /// original bonded room and agree with the selected rooms already read;
    /// cached group membership is deliberately allowed to change at admission.
    fn grouping_households(
        &self,
        households: &[HouseholdState],
        targets: &[ControlTarget<'_>],
    ) -> Result<Vec<HouseholdState>, Failure> {
        let mut current = households.to_vec();
        let mut verified: Vec<Vec<Endpoint>> = (0..households.len()).map(|_| Vec::new()).collect();
        for (position, target) in targets.iter().enumerate() {
            if targets[..position]
                .iter()
                .any(|prior| prior.room.primary == target.room.primary)
            {
                continue;
            }
            let index = households
                .iter()
                .position(|household| std::ptr::eq(household, target.household))
                .ok_or_else(|| Failure::new(ErrorCode::NotReady, "the room lost its household"))?;
            let mut topology =
                control::grouping_topology(&*self.transport, households, &target.room.primary)?;
            retain_endpoints(&mut topology, &verified[index])?;
            let boot = topology
                .boot_seqs()
                .find_map(|(id, boot)| (id == &target.room.primary).then_some(boot));
            let mut fresh = households[index].clone();
            fresh.apply_topology(&topology);
            let coordinator = fresh.coordinator_of(&target.room.primary).ok_or_else(|| {
                Failure::new(ErrorCode::NotCoordinator, "the grouping room disappeared")
            })?;
            target.require_group(&fresh, coordinator)?;
            for prior in &targets[..position] {
                if std::ptr::eq(prior.household, target.household) {
                    let coordinator = current[index]
                        .coordinator_of(&prior.room.primary)
                        .ok_or_else(|| {
                            Failure::new(ErrorCode::NotCoordinator, "a grouping room disappeared")
                        })?;
                    prior.require_group(&fresh, coordinator)?;
                }
            }
            verified[index].push(Endpoint {
                player: target.room.primary.clone(),
                host: target.player.ip,
                boot,
            });
            current[index] = fresh;
        }
        Ok(current)
    }
}
