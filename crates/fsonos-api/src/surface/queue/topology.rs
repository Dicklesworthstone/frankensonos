//! Keep discovered endpoints while resolving a queue from current topology.
//! Only independently verified addresses may replace lagging Locations.

use fsonos_core::{CoreError, HouseholdState};
use fsonos_proto::Transport;
use fsonos_proto::ssdp::description_url;
use fsonos_proto::topology::{ZoneGroupInfo, ZoneGroupState, ZoneMember};
use fsonos_types::PlayerId;
use std::net::IpAddr;

use crate::failure::{ErrorCode, Failure};

fn changed() -> Failure {
    Failure::new(
        ErrorCode::NotCoordinator,
        "the queue's physical room, group or control address could not be confirmed",
    )
    .with_hint("Read the room's current queue before another command.")
}

fn members(group: &ZoneGroupInfo) -> impl Iterator<Item = &ZoneMember> {
    group
        .members
        .iter()
        .flat_map(|member| std::iter::once(member).chain(&member.satellites))
}

fn read_at<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    player: &PlayerId,
) -> Result<ZoneGroupState, Failure> {
    let topology =
        fsonos_core::topology::read_at(transport, host, player).map_err(CoreError::from)?;
    if !topology
        .groups
        .iter()
        .flat_map(members)
        .any(|member| member.uuid == *player && member.ip() == Some(host) && !member.is_zone_bridge)
    {
        return Err(changed());
    }
    Ok(topology)
}

/// Compare the complete physical group, ignoring only address spellings and
/// Locations for players whose contacted endpoints were independently proved.
fn normalized(group: &ZoneGroupInfo, verified: &[(PlayerId, IpAddr)]) -> ZoneGroupInfo {
    let mut group = group.clone();
    let normalize = |member: &mut ZoneMember| {
        let host = verified
            .iter()
            .find_map(|(id, host)| (*id == member.uuid).then_some(*host))
            .or_else(|| member.ip());
        if let Some(host) = host {
            member.location = description_url(host);
        }
    };
    for member in &mut group.members {
        normalize(member);
        for satellite in &mut member.satellites {
            normalize(satellite);
        }
    }
    group
}

fn read_group<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    player: &PlayerId,
    known: &[(PlayerId, IpAddr)],
    admit_new_address: bool,
) -> Result<(ZoneGroupState, ZoneGroupInfo), Failure> {
    let mut topology = read_at(transport, host, player)?;
    let index = topology
        .groups
        .iter()
        .position(|group| members(group).any(|member| member.uuid == *player))
        .ok_or_else(changed)?;
    let before = topology.groups[index].clone();
    let mut verified = vec![(player.clone(), host)];
    // The contacted member can be distinct from the current coordinator. Prove
    // that queue endpoint too, and any discovered group address that disagrees
    // with topology before its room is used for volume preparation.
    for member in members(&before).filter(|member| !member.is_zone_bridge) {
        if member.uuid == *player {
            continue;
        }
        let advertised = member.ip().ok_or_else(changed)?;
        let remembered = known
            .iter()
            .find_map(|(id, host)| (*id == member.uuid).then_some(*host));
        if member.uuid != before.coordinator && remembered.is_none_or(|host| host == advertised) {
            continue;
        }
        let candidate = remembered.unwrap_or(advertised);
        let (current, endpoint) = match read_at(transport, candidate, &member.uuid) {
            Ok(current) => (current, candidate),
            Err(_) if admit_new_address && candidate != advertised => {
                (read_at(transport, advertised, &member.uuid)?, advertised)
            }
            Err(error) => return Err(error),
        };
        let observed = current
            .groups
            .iter()
            .find(|group| group.coordinator == before.coordinator)
            .ok_or_else(changed)?;
        verified.push((member.uuid.clone(), endpoint));
        if normalized(&before, &verified) != normalized(observed, &verified) {
            return Err(changed());
        }
    }
    let group = normalized(&before, &verified);
    topology.groups[index] = group.clone();
    // Correcting a member cannot steal an address claimed by another group.
    fsonos_core::topology::validate(&topology)?;
    Ok((topology, group))
}

pub(super) fn read<T: Transport + ?Sized>(
    transport: &T,
    household: &HouseholdState,
    player: &PlayerId,
) -> Result<(ZoneGroupState, ZoneGroupInfo), Failure> {
    let host = household.player(player).ok_or_else(changed)?.ip;
    let known: Vec<_> = household
        .players
        .iter()
        .map(|player| (player.id.clone(), player.ip))
        .collect();
    read_group(transport, host, player, &known, true)
}

pub(super) fn confirm<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    expected: &ZoneGroupInfo,
) -> Result<(), Failure> {
    let known: Vec<_> = members(expected)
        .filter_map(|member| member.ip().map(|host| (member.uuid.clone(), host)))
        .collect();
    let (_, current) = read_group(transport, host, &expected.coordinator, &known, false)?;
    if current != normalized(expected, &[]) {
        return Err(changed());
    }
    Ok(())
}
