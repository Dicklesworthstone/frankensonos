//! Topology: folding a ZoneGroupTopology snapshot into [`HouseholdState`].
//!
//! The snapshot names groups and physical players; people and agents name
//! *rooms*. A room is one player, a stereo pair (`ChannelMapSet`), or a
//! home-theater set (`HTSatChanMapSet` + satellites). Commands for a room go
//! to its primary (the visible member); group-wide commands go to the group
//! coordinator. Zone bridges cannot render audio and are left out entirely.

use crate::{HouseholdState, inventory};
use fsonos_proto::ProtoError;
use fsonos_proto::topology::{ZoneGroupState, ZoneMember};
use fsonos_types::{Generation, Player, PlayerId, ZoneGroup};
use std::collections::HashSet;
use std::iter;
use std::net::IpAddr;

mod endpoint;
pub(crate) use endpoint::read_at;

fn invalid(detail: &str) -> ProtoError {
    ProtoError::Malformed(format!("incoherent topology: {detail}"))
}

/// Check a complete topology before using it as current household evidence.
/// Parsing XML alone does not establish unique players, addresses or owners.
/// Bridges and bonded satellites participate in these checks even though a
/// bridge is later omitted from the playable inventory.
pub fn validate(topology: &ZoneGroupState) -> Result<(), ProtoError> {
    let mut coordinators = HashSet::new();
    let mut players = HashSet::new();
    let mut addresses = HashSet::new();
    for group in &topology.groups {
        if group.coordinator.0.trim().is_empty()
            || !coordinators.insert(&group.coordinator)
            || !group
                .members
                .iter()
                .any(|member| member.uuid == group.coordinator)
        {
            return Err(invalid("a group has no unique present coordinator"));
        }
        for member in group
            .members
            .iter()
            .flat_map(|member| iter::once(member).chain(&member.satellites))
        {
            if member.uuid.0.trim().is_empty() || !players.insert(&member.uuid) {
                return Err(invalid(
                    "a physical player has an empty or repeated identity",
                ));
            }
            let Some(address) = member.ip() else {
                return Err(invalid("a present player has no usable address"));
            };
            if !addresses.insert(address) {
                return Err(invalid("different players share one control address"));
            }
        }
    }
    let mut vanished = HashSet::new();
    for missing in &topology.vanished {
        if missing.uuid.0.trim().is_empty()
            || !vanished.insert(&missing.uuid)
            || players.contains(&missing.uuid)
        {
            return Err(invalid(
                "vanished-player evidence conflicts with the live players",
            ));
        }
    }
    Ok(())
}

/// Validate a topology reported by an identified physical player. A response
/// which omits its own responder is not evidence that the household vanished.
/// Invisible pair members, satellites and bridges may all answer topology.
pub fn validate_response(
    topology: &ZoneGroupState,
    responder: &PlayerId,
) -> Result<(), ProtoError> {
    validate(topology)?;
    if !topology
        .groups
        .iter()
        .flat_map(|group| &group.members)
        .flat_map(|member| iter::once(member).chain(&member.satellites))
        .any(|member| member.uuid == *responder)
    {
        return Err(invalid("the responding player is absent"));
    }
    Ok(())
}

pub(crate) fn player_at(topology: &ZoneGroupState, host: IpAddr, player: &PlayerId) -> bool {
    topology
        .groups
        .iter()
        .flat_map(|group| &group.members)
        .flat_map(|member| std::iter::once(member).chain(&member.satellites))
        .any(|member| member.uuid == *player && member.ip() == Some(host) && !member.is_zone_bridge)
}

/// A household-wide topology can be read from any player. Merely naming a
/// coordinator does not prove that the responding endpoint owns its queue.
pub(crate) fn coordinator_at(
    topology: &ZoneGroupState,
    host: IpAddr,
    coordinator: &PlayerId,
) -> Result<bool, ProtoError> {
    validate(topology)?;
    Ok(topology.groups.iter().any(|group| {
        group.coordinator == *coordinator
            && group.members.iter().any(|member| {
                member.uuid == *coordinator && member.ip() == Some(host) && !member.is_zone_bridge
            })
    }))
}

/// A logical room ("zone" in the Sonos apps), addressed by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub name: String,
    /// The player room-level commands address: the visible member of a pair
    /// or set. When every visible member is offline it falls back to the
    /// group coordinator, if the coordinator is in this room.
    pub primary: PlayerId,
    /// Every present player bonded into the room, primary first.
    pub players: Vec<PlayerId>,
    /// Players the room's channel maps bond in that the topology does not
    /// list (offline or vanished).
    pub missing: Vec<PlayerId>,
    /// Coordinator of the group the room currently plays in.
    pub coordinator: PlayerId,
}

impl Room {
    /// Whether some bonded player is missing (e.g. one half of a pair).
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        !self.missing.is_empty()
    }

    /// Whether this room's own players coordinate its group.
    #[must_use]
    pub fn is_group_coordinator(&self) -> bool {
        self.players.contains(&self.coordinator)
    }
}

impl HouseholdState {
    /// Replace groups, rooms, and players with those in `zgs`. Model and
    /// generation learned earlier (from device descriptions) carry over for
    /// players that are still present; players no longer listed are dropped.
    /// A player whose `Location` has no usable IP stays in its group and room
    /// but not in [`Self::players`], so control cannot be addressed to it.
    pub fn apply_topology(&mut self, zgs: &ZoneGroupState) {
        let previous = std::mem::take(&mut self.players);
        self.groups.clear();
        self.rooms.clear();
        for group in &zgs.groups {
            let members: Vec<&ZoneMember> =
                group.members.iter().filter(|m| !m.is_zone_bridge).collect();
            if members.is_empty() {
                continue;
            }
            let physical: Vec<&ZoneMember> = members
                .iter()
                .flat_map(|m| iter::once(*m).chain(&m.satellites))
                .collect();
            self.groups.push(ZoneGroup {
                coordinator: group.coordinator.clone(),
                members: physical.iter().map(|m| m.uuid.clone()).collect(),
            });
            self.rooms.extend(
                bonded_sets(&members)
                    .iter()
                    .map(|set| room_of(&group.coordinator, set)),
            );
            self.players
                .extend(physical.iter().filter_map(|m| player_of(m, &previous)));
        }
    }
}

/// Partition a group's members into rooms: two members share a room when
/// either one's channel maps name the other, including transitive bonds.
/// Maps need not be repeated on every member or arrive in bonding order.
fn bonded_sets<'a>(members: &[&'a ZoneMember]) -> Vec<Vec<&'a ZoneMember>> {
    let mut sets: Vec<Vec<(usize, &ZoneMember)>> = Vec::new();
    for (order, &m) in members.iter().enumerate() {
        let bonded = |o: &ZoneMember| {
            o.bonded_players().any(|p| *p == m.uuid) || m.bonded_players().any(|p| *p == o.uuid)
        };
        let matching: Vec<_> = sets
            .iter()
            .enumerate()
            .filter_map(|(index, set)| set.iter().any(|(_, o)| bonded(o)).then_some(index))
            .collect();
        if let Some(&first) = matching.first() {
            sets[first].push((order, m));
            for &index in matching[1..].iter().rev() {
                let merged = sets.remove(index);
                sets[first].extend(merged);
            }
            // Retain wire order so a merge cannot change which visible
            // member represents the room merely by concatenating two sets.
            sets[first].sort_unstable_by_key(|(order, _)| *order);
        } else {
            sets.push(vec![(order, m)]);
        }
    }
    sets.into_iter()
        .map(|set| set.into_iter().map(|(_, member)| member).collect())
        .collect()
}

fn room_of(coordinator: &PlayerId, set: &[&ZoneMember]) -> Room {
    let primary = set
        .iter()
        .find(|m| !m.invisible)
        .or_else(|| set.iter().find(|m| m.uuid == *coordinator))
        .unwrap_or(&set[0]);
    let mut players = vec![primary.uuid.clone()];
    for m in set {
        for p in iter::once(&m.uuid).chain(m.satellites.iter().map(|s| &s.uuid)) {
            if !players.contains(p) {
                players.push(p.clone());
            }
        }
    }
    let mut missing = Vec::new();
    for p in set.iter().flat_map(|m| m.bonded_players()) {
        if !players.contains(p) && !missing.contains(p) {
            missing.push(p.clone());
        }
    }
    Room {
        name: primary.zone_name.clone(),
        primary: primary.uuid.clone(),
        players,
        missing,
        coordinator: coordinator.clone(),
    }
}

fn player_of(m: &ZoneMember, previous: &[Player]) -> Option<Player> {
    let known = previous.iter().find(|p| p.id == m.uuid);
    Some(Player {
        id: m.uuid.clone(),
        room_name: m.zone_name.clone(),
        ip: m.ip()?,
        // The topology does not carry the model; it stays empty until the
        // device description is applied (see `apply_description`).
        model: known.map_or_default(|p| p.model.clone()),
        generation: m
            .sw_gen
            .and_then(inventory::generation_for_sw_gen)
            .or(known.map(|p| p.generation))
            .unwrap_or(Generation::S2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsonos_proto::topology::parse_zone_group_state;

    fn pid(s: &str) -> PlayerId {
        PlayerId(s.into())
    }

    #[test]
    fn a_coordinator_elsewhere_in_the_household_does_not_own_the_endpoint() {
        let topology = parse_zone_group_state(
            r#"<ZoneGroups>
            <ZoneGroup Coordinator="A" ID="A:1">
              <ZoneGroupMember UUID="A" Location="http://192.0.2.1:1400/x" ZoneName="A"/>
            </ZoneGroup>
            <ZoneGroup Coordinator="B" ID="B:1">
              <ZoneGroupMember UUID="B" Location="http://192.0.2.2:1400/x" ZoneName="B"/>
            </ZoneGroup></ZoneGroups>"#,
        )
        .unwrap();
        let host = "192.0.2.1".parse().unwrap();
        assert!(coordinator_at(&topology, host, &pid("A")).unwrap());
        assert!(!coordinator_at(&topology, host, &pid("B")).unwrap());
        assert!(!coordinator_at(&topology, host, &pid("missing")).unwrap());
        let mut bridge = topology;
        bridge.groups[0].members[0].is_zone_bridge = true;
        assert!(!coordinator_at(&bridge, host, &pid("A")).unwrap());
    }

    #[test]
    fn malformed_topology_cannot_establish_queue_endpoint_ownership() {
        let document = r#"<ZoneGroups><ZoneGroup Coordinator="A" ID="A:1">
            <ZoneGroupMember UUID="A" Location="http://192.0.2.1:1400/x" ZoneName="A"/>
            <ZoneGroupMember UUID="B" Location="http://192.0.2.2:1400/x" ZoneName="B"/>
            </ZoneGroup></ZoneGroups>"#;
        for malformed in [
            document.replace("UUID=\"B\"", "UUID=\"A\""),
            document.replace("192.0.2.2", "192.0.2.1"),
            document.replace("Coordinator=\"A\"", "Coordinator=\"absent\""),
            document.replace("http://192.0.2.2:1400/x", "unavailable"),
        ] {
            let topology = parse_zone_group_state(&malformed).unwrap();
            assert!(coordinator_at(&topology, "192.0.2.1".parse().unwrap(), &pid("A")).is_err());
        }
    }

    #[test]
    fn home_theater_set_is_one_room_and_bridges_are_dropped() {
        let zgs = parse_zone_group_state(
            r#"<ZoneGroupState><ZoneGroups>
            <ZoneGroup Coordinator="RINCON_SB" ID="RINCON_SB:1">
              <ZoneGroupMember UUID="RINCON_SB" Location="http://192.0.2.5:1400/x" ZoneName="TV Room"
                SWGen="2" HTSatChanMapSet="RINCON_SB:LF,RF;RINCON_SUB:SW;RINCON_RR:RR">
                <Satellite UUID="RINCON_SUB" Location="http://192.0.2.6:1400/x" ZoneName="TV Room" Invisible="1"/>
              </ZoneGroupMember>
            </ZoneGroup>
            <ZoneGroup Coordinator="RINCON_BR" ID="RINCON_BR:0">
              <ZoneGroupMember UUID="RINCON_BR" Location="http://192.0.2.7:1400/x" ZoneName="Bridge"
                Invisible="1" IsZoneBridge="1"/>
            </ZoneGroup></ZoneGroups></ZoneGroupState>"#,
        )
        .unwrap();
        let mut st = HouseholdState::default();
        st.apply_topology(&zgs);
        assert_eq!(st.groups.len(), 1);
        assert_eq!(st.groups[0].members, [pid("RINCON_SB"), pid("RINCON_SUB")]);
        assert_eq!(st.rooms.len(), 1);
        let room = &st.rooms[0];
        assert_eq!(room.name, "TV Room");
        assert_eq!(room.primary, pid("RINCON_SB"));
        assert_eq!(room.players, [pid("RINCON_SB"), pid("RINCON_SUB")]);
        assert_eq!(room.missing, [pid("RINCON_RR")]);
        assert!(room.is_degraded() && room.is_group_coordinator());
        assert_eq!(st.players.len(), 2);
        assert!(st.players.iter().all(|p| p.generation == Generation::S2));
    }

    #[test]
    fn asymmetric_bonds_form_one_room_in_every_member_order() {
        let members = [
            r#"<ZoneGroupMember UUID="RINCON_A" Location="http://192.0.2.1:1400/x" ZoneName="Lounge"/>"#,
            r#"<ZoneGroupMember UUID="RINCON_C" Location="http://192.0.2.3:1400/x" ZoneName="Lounge" Invisible="1"/>"#,
            r#"<ZoneGroupMember UUID="RINCON_B" Location="http://192.0.2.2:1400/x" ZoneName="Lounge" Invisible="1"
                ChannelMapSet="RINCON_A:LF;RINCON_B:RF" HTSatChanMapSet="RINCON_C:SW;RINCON_MISSING:RR"/>"#,
        ];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let text: String = order.into_iter().map(|index| members[index]).collect();
            let topology = parse_zone_group_state(&format!(
                r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="group">
                {text}
                <ZoneGroupMember UUID="RINCON_D" Location="http://192.0.2.4:1400/x" ZoneName="Kitchen"/>
                </ZoneGroup></ZoneGroups>"#
            ))
            .unwrap();
            validate(&topology).unwrap();
            let mut state = HouseholdState::default();
            state.apply_topology(&topology);
            assert_eq!(state.rooms.len(), 2, "member order {order:?}");
            let room = &state.rooms[0];
            assert_eq!(room.name, "Lounge");
            assert_eq!(room.primary, pid("RINCON_A"));
            let mut physical = room.players.clone();
            physical.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                physical,
                [pid("RINCON_A"), pid("RINCON_B"), pid("RINCON_C")]
            );
            assert_eq!(room.missing, [pid("RINCON_MISSING")]);
            assert_eq!(state.rooms[1].players, [pid("RINCON_D")]);
        }
    }

    #[test]
    fn merging_bonded_components_preserves_the_first_visible_member_in_wire_order() {
        let topology = parse_zone_group_state(
            r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_C" ID="group">
            <ZoneGroupMember UUID="RINCON_A" Location="http://192.0.2.1:1400/x" ZoneName="Hidden" Invisible="1"/>
            <ZoneGroupMember UUID="RINCON_C" Location="http://192.0.2.3:1400/x" ZoneName="Lounge"/>
            <ZoneGroupMember UUID="RINCON_D" Location="http://192.0.2.4:1400/x" ZoneName="Later visible" ChannelMapSet="RINCON_A:LF;RINCON_D:RF"/>
            <ZoneGroupMember UUID="RINCON_B" Location="http://192.0.2.2:1400/x" ZoneName="Hidden" Invisible="1" ChannelMapSet="RINCON_A:LF;RINCON_C:RF"/>
            </ZoneGroup></ZoneGroups>"#,
        )
        .unwrap();
        validate(&topology).unwrap();
        let mut state = HouseholdState::default();
        state.apply_topology(&topology);
        assert_eq!(state.rooms.len(), 1);
        let room = &state.rooms[0];
        assert_eq!(room.name, "Lounge");
        assert_eq!(room.primary, pid("RINCON_C"));
        assert_eq!(
            room.players,
            [
                pid("RINCON_C"),
                pid("RINCON_A"),
                pid("RINCON_D"),
                pid("RINCON_B")
            ]
        );
        assert!(room.missing.is_empty());
    }

    #[test]
    fn reapplying_keeps_learned_models_and_drops_departed_players() {
        let two = |second: &str| {
            parse_zone_group_state(&format!(
                r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="g">
                <ZoneGroupMember UUID="RINCON_A" Location="http://192.0.2.1:1400/x" ZoneName="A" SWGen="1"/>
                {second}</ZoneGroup></ZoneGroups>"#
            ))
            .unwrap()
        };
        let mut st = HouseholdState::default();
        st.apply_topology(&two(
            r#"<ZoneGroupMember UUID="RINCON_B" Location="http://192.0.2.2:1400/x" ZoneName="B"/>"#,
        ));
        assert_eq!(st.rooms.len(), 2);
        st.players[0].model = "Sonos Play:5".into();
        st.apply_topology(&two(""));
        assert_eq!(st.players.len(), 1);
        assert_eq!(st.players[0].model, "Sonos Play:5");
        assert_eq!(st.players[0].generation, Generation::S1);
        assert_eq!(st.coordinator_of(&pid("RINCON_B")), None);
    }

    #[test]
    fn player_without_usable_ip_stays_in_its_room_only() {
        let zgs = parse_zone_group_state(
            r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="g">
            <ZoneGroupMember UUID="RINCON_A" Location="garbage" ZoneName="A"/>
            </ZoneGroup></ZoneGroups>"#,
        )
        .unwrap();
        let mut st = HouseholdState::default();
        st.apply_topology(&zgs);
        assert_eq!(st.rooms.len(), 1);
        assert_eq!(st.players.len(), 0);
        assert_eq!(st.coordinator_of(&pid("RINCON_A")), Some(&pid("RINCON_A")));
    }
}
