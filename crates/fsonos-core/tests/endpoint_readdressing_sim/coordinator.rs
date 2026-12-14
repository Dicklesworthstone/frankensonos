//! Automation follows only the current group proved by its retained player.

use super::*;
use fsonos_core::moving::coordinator_now;

#[test]
fn a_coordinator_lookup_uses_the_current_group_at_a_verified_readdressed_player() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let houses = f.repaired();
        control::join(&f.sim.lan(), &houses, &f.target, &f.peer_id).unwrap();
        let mut t = f.evidence();
        t.topology = set_member_attribute(
            &document(&f.sim.lan(), f.host),
            &f.target,
            "Location",
            &description_url(f.original_host),
        );
        let marker = f.sim.soap_log().len();
        assert_eq!(
            coordinator_now(&t, &houses, &f.target).unwrap(),
            f.peer_id,
            "the cached standalone group must not keep automation behind"
        );
        assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
        assert!(writes(&f.sim, marker).is_empty());
    }
}

#[test]
fn a_reassigned_endpoint_cannot_choose_the_automation_coordinator() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation);
        let IpAddr::V4(reused) = f.host else {
            unreachable!();
        };
        f.sim.change_address("Target").unwrap();
        f.sim
            .move_to("Peer", reused, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .unwrap();
        let t = f.evidence();
        let marker = f.sim.soap_log().len();
        assert!(matches!(
            coordinator_now(&t, &f.repaired(), &f.target),
            Err(CoreError::TargetChanged(_))
        ));
        assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
        assert!(writes(&f.sim, marker).is_empty());
    }
}

#[test]
fn incoherent_or_claimed_topology_cannot_redirect_automation() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let duplicate = satellite(
            &f.stale,
            &f.peer_id,
            &format!(
                "<Satellite UUID=\"{}\" Location=\"http://192.0.2.250:1400/x\"/>",
                f.target.0,
            ),
        );
        let claimed =
            set_member_attribute(&f.stale, &f.peer_id, "Location", &description_url(f.host));
        let bridge = set_member_attribute(&f.stale, &f.target, "IsZoneBridge", "1");
        for topology in [duplicate, claimed, bridge] {
            let mut t = f.evidence();
            t.topology = topology;
            let marker = f.sim.soap_log().len();
            assert!(coordinator_now(&t, &f.repaired(), &f.target).is_err());
            assert!(t.descriptions.borrow().is_empty());
            assert!(writes(&f.sim, marker).is_empty());
        }
    }
}

#[test]
fn a_bonded_satellite_resolves_its_group_after_independent_address_verification() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let mut t = f.evidence();
        t.topology = format!(
            "<ZoneGroups><ZoneGroup Coordinator=\"{coordinator}\">\
             <ZoneGroupMember UUID=\"{coordinator}\" Location=\"{peer}\" ZoneName=\"Peer\">\
             <Satellite UUID=\"{target}\" Location=\"{original}\"/>\
             </ZoneGroupMember></ZoneGroup></ZoneGroups>",
            coordinator = f.peer_id.0,
            peer = description_url(f.peer),
            target = f.target.0,
            original = description_url(f.original_host),
        );
        let marker = f.sim.soap_log().len();
        assert_eq!(
            coordinator_now(&t, &f.repaired(), &f.target).unwrap(),
            f.peer_id
        );
        assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
        assert!(writes(&f.sim, marker).is_empty());
    }
}

fn handed_over(f: &Fixture) -> (Vec<HouseholdState>, Evidence) {
    let lan = f.sim.lan();
    soap::join_group(&lan, f.host, &f.peer_id).unwrap();
    let mut houses = f.repaired();
    houses[0].apply_topology(&parse_zone_group_state(&document(&lan, f.peer)).unwrap());
    assert_eq!(houses[0].coordinator_of(&f.target), Some(&f.peer_id));
    f.sim.reelect_coordinator("Peer").unwrap();
    let mut t = f.evidence();
    t.topology = set_member_attribute(
        &document(&lan, f.host),
        &f.target,
        "Location",
        &description_url(f.original_host),
    );
    (houses, t)
}

#[test]
fn coordinator_recovery_keeps_a_verified_address_when_the_readdressed_room_takes_over() {
    for generation in [1, 2] {
        for location_catches_up in [false, true] {
            let f = Fixture::new(generation);
            let (mut houses, mut t) = handed_over(&f);
            if location_catches_up {
                t.after_description = Some(document(&f.sim.lan(), f.host));
            }
            let marker = f.sim.soap_log().len();
            let attempts = Cell::new(0);
            let (level, recovery) =
                heal::on_coordinator(&t, &mut houses, &f.target, |current, coordinator| {
                    attempts.set(attempts.get() + 1);
                    control::set_group_volume(&t, current, coordinator, 19)
                })
                .unwrap();
            assert_eq!(level, 19);
            assert_eq!(attempts.get(), 2);
            assert_eq!(
                recovery,
                heal::Recovery::CoordinatorMoved {
                    from: f.peer_id.clone(),
                    to: f.target.clone(),
                }
            );
            assert_eq!(houses[0].coordinator_of(&f.target), Some(&f.target));
            assert_eq!(control::locate(&houses, &f.target).unwrap().ip, f.host);
            assert_eq!(
                writes(&f.sim, marker),
                [
                    ("Target".into(), "SnapshotGroupVolume".into()),
                    ("Target".into(), "SetGroupVolume".into()),
                ]
            );
            assert_eq!(soap::get_volume(&f.sim.lan(), f.host).unwrap(), 19);
            assert_eq!(soap::get_volume(&f.sim.lan(), f.peer).unwrap(), 19);
            assert!(!t.descriptions.borrow().is_empty());
            assert!(
                t.descriptions
                    .borrow()
                    .iter()
                    .all(|url| url == &description_url(f.host))
            );
        }
    }
}

#[test]
fn unproved_coordinator_recovery_preserves_the_original_failure_and_household() {
    for generation in [1, 2] {
        for fault in [
            DescriptionFault::Unavailable,
            DescriptionFault::DuplicateUdn,
            DescriptionFault::NotRenderer,
        ] {
            let f = Fixture::new(generation);
            let (mut houses, mut t) = handed_over(&f);
            t.fault = fault;
            f.sim.upnp_fault("Peer", "GetZoneGroupState", 701).unwrap();
            let before = houses.clone();
            let marker = f.sim.soap_log().len();
            let attempts = Cell::new(0);
            let error = heal::on_coordinator(&t, &mut houses, &f.target, |_, _| {
                attempts.set(attempts.get() + 1);
                Err::<(), _>(CoreError::TargetChanged(
                    "original coordinator changed".into(),
                ))
            })
            .unwrap_err();
            assert!(matches!(
                error,
                CoreError::TargetChanged(ref detail) if detail == "original coordinator changed"
            ));
            assert_eq!(attempts.get(), 1, "S{generation} {fault:?}");
            assert_eq!(houses, before, "S{generation} {fault:?}");
            assert!(writes(&f.sim, marker).is_empty());
            assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
        }
    }
}

struct PeerTopology<'a> {
    inner: &'a Evidence,
    topology: &'a str,
}

impl Transport for PeerTopology<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let reply = self.inner.soap_post(host, path, action, body)?;
        if host != self.inner.host && action.ends_with("#GetZoneGroupState\"") {
            return Ok(topology_reply(self.topology));
        }
        Ok(reply)
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }
}

#[test]
fn a_different_requested_member_keeps_the_new_coordinators_verified_address() {
    for generation in [1, 2] {
        for location_catches_up in [false, true] {
            let f = Fixture::new(generation);
            let (mut houses, mut t) = handed_over(&f);
            let witnessed = t.topology.clone();
            if location_catches_up {
                t.after_description = Some(document(&f.sim.lan(), f.host));
            }
            let replies = PeerTopology {
                inner: &t,
                topology: &witnessed,
            };
            let marker = f.sim.soap_log().len();
            let attempts = Cell::new(0);
            let (level, recovery) =
                heal::on_coordinator(&replies, &mut houses, &f.peer_id, |current, coordinator| {
                    attempts.set(attempts.get() + 1);
                    control::set_group_volume(&replies, current, coordinator, 19)
                })
                .unwrap();
            assert_eq!(level, 19);
            assert_eq!(attempts.get(), 2);
            assert_eq!(
                recovery,
                heal::Recovery::CoordinatorMoved {
                    from: f.peer_id.clone(),
                    to: f.target.clone(),
                }
            );
            assert_eq!(houses[0].coordinator_of(&f.peer_id), Some(&f.target));
            assert_eq!(control::locate(&houses, &f.target).unwrap().ip, f.host);
            assert_eq!(
                writes(&f.sim, marker),
                [
                    ("Target".into(), "SnapshotGroupVolume".into()),
                    ("Target".into(), "SetGroupVolume".into()),
                ]
            );
            assert_eq!(soap::get_volume(&f.sim.lan(), f.host).unwrap(), 19);
            assert_eq!(soap::get_volume(&f.sim.lan(), f.peer).unwrap(), 19);
            assert!(!t.descriptions.borrow().is_empty());
            assert!(
                t.descriptions
                    .borrow()
                    .iter()
                    .all(|url| url == &description_url(f.host))
            );
        }
    }
}

#[test]
fn independent_coordinator_proof_cannot_normalize_a_changed_household_view() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let (mut houses, mut t) = handed_over(&f);
        let witnessed = t.topology.clone();
        t.topology = set_member_attribute(&witnessed, &f.peer_id, "BootSeq", "999999");
        let replies = PeerTopology {
            inner: &t,
            topology: &witnessed,
        };
        let before = houses.clone();
        let marker = f.sim.soap_log().len();
        let attempts = Cell::new(0);
        let error =
            heal::on_coordinator(&replies, &mut houses, &f.peer_id, |current, coordinator| {
                attempts.set(attempts.get() + 1);
                control::set_group_volume(&replies, current, coordinator, 19)
            })
            .unwrap_err();
        assert!(matches!(error, CoreError::TargetChanged(_)));
        assert_eq!(attempts.get(), 1);
        assert_eq!(houses, before);
        assert!(writes(&f.sim, marker).is_empty());
        assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
    }
}

struct OlderCoordinatorView<'a> {
    inner: &'a PeerTopology<'a>,
    advertised: IpAddr,
    reads: Cell<usize>,
}

impl Transport for OlderCoordinatorView<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if host == self.advertised && action.ends_with("#GetZoneGroupState\"") {
            self.reads.set(self.reads.get() + 1);
            return Ok(topology_reply(self.inner.topology));
        }
        self.inner.soap_post(host, path, action, body)
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }
}

#[test]
fn a_changed_endpoint_proof_cannot_be_overridden_by_an_older_advertised_view() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let (mut houses, mut t) = handed_over(&f);
        let witnessed = t.topology.clone();
        t.after_description = Some(set_member_attribute(
            &witnessed, &f.peer_id, "BootSeq", "999999",
        ));
        let peer = PeerTopology {
            inner: &t,
            topology: &witnessed,
        };
        let replies = OlderCoordinatorView {
            inner: &peer,
            advertised: f.original_host,
            reads: Cell::new(0),
        };
        let before = houses.clone();
        let marker = f.sim.soap_log().len();
        let attempts = Cell::new(0);
        let error =
            heal::on_coordinator(&replies, &mut houses, &f.peer_id, |current, coordinator| {
                attempts.set(attempts.get() + 1);
                control::set_group_volume(&replies, current, coordinator, 19)
            })
            .unwrap_err();
        assert!(matches!(error, CoreError::TargetChanged(_)));
        assert_eq!(attempts.get(), 1);
        assert_eq!(houses, before);
        assert!(writes(&f.sim, marker).is_empty());
        assert_eq!(*t.descriptions.borrow(), [description_url(f.host)]);
        assert_eq!(replies.reads.get(), 0);
    }
}

#[test]
fn an_unreachable_or_reused_cached_address_does_not_hide_the_new_coordinator_endpoint() {
    for generation in [1, 2] {
        for reused in [false, true] {
            let model = if generation == 1 {
                SimModel::Play5Gen1
            } else {
                SimModel::One
            };
            let players = ["Member", "Target", "Other"].map(|room| SimPlayerSpec::new(room, model));
            let builder = SimHousehold::builder();
            let mut sim = if generation == 1 {
                builder.s1(players)
            } else {
                builder.s2(players)
            }
            .spawn()
            .unwrap();
            let member = PlayerId(sim.player("Member").unwrap().uuid.clone());
            let target = PlayerId(sim.player("Target").unwrap().uuid.clone());
            let member_host = sim.player("Member").unwrap().ip;
            let old_host = sim.player("Target").unwrap().ip;
            let lan = sim.lan();
            for player in sim.players() {
                soap::set_volume(&lan, player.ip, 31).unwrap();
            }
            soap::join_group(&lan, old_host, &member).unwrap();
            let mut house = HouseholdState::default();
            house.apply_topology(&parse_zone_group_state(&document(&lan, member_host)).unwrap());
            let mut houses = vec![house];
            let host = sim.change_address("Target").unwrap();
            if reused {
                let IpAddr::V4(address) = old_host else {
                    unreachable!();
                };
                sim.move_to("Other", address, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                    .unwrap();
            }
            sim.reelect_coordinator("Member").unwrap();
            let lan = sim.lan();
            let marker = sim.soap_log().len();
            let attempts = Cell::new(0);
            let (level, recovery) =
                heal::on_coordinator(&lan, &mut houses, &member, |current, coordinator| {
                    attempts.set(attempts.get() + 1);
                    control::set_group_volume(&lan, current, coordinator, 19)
                })
                .unwrap();
            assert_eq!(level, 19);
            assert_eq!(attempts.get(), 2);
            assert_eq!(
                recovery,
                heal::Recovery::CoordinatorMoved {
                    from: member.clone(),
                    to: target.clone(),
                }
            );
            assert_eq!(control::locate(&houses, &target).unwrap().ip, host);
            assert_eq!(
                writes(&sim, marker),
                [
                    ("Target".into(), "SnapshotGroupVolume".into()),
                    ("Target".into(), "SetGroupVolume".into()),
                ]
            );
            assert_eq!(soap::get_volume(&lan, host).unwrap(), 19);
            assert_eq!(soap::get_volume(&lan, member_host).unwrap(), 19);
            assert_eq!(
                soap::get_volume(&lan, sim.player("Other").unwrap().ip).unwrap(),
                31
            );
        }
    }
}
