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
