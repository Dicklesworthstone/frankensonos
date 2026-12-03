//! Group edits use the speakers' current membership, including no-op checks.

use fsonos_api::surface::{Surface, Survey};
use fsonos_api::{GroupRequest, ZoneRequest};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::MemStore;
use fsonos_core::{HouseholdState, control, resolve_room};
use fsonos_proto::control as soap;
use fsonos_proto::ssdp::description_url;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

const MUSIC: &str = "x-rincon-mp3radio://example.invalid/grouping";

struct House {
    sim: SimHandle,
    initial: Vec<HouseholdState>,
}

impl House {
    fn new(generation: u8) -> Self {
        let model = if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        };
        let players = [
            SimPlayerSpec::pair("Leader", model),
            SimPlayerSpec::new("Member", model),
            SimPlayerSpec::new("Guest", model),
            SimPlayerSpec::new("Unrelated", model),
        ];
        let builder = SimHousehold::builder();
        let sim = if generation == 1 {
            builder.s1(players)
        } else {
            builder.s2(players)
        }
        .spawn()
        .unwrap();
        let mut house = HouseholdState::default();
        house.apply_topology(
            &get_zone_group_state(&sim.lan(), sim.player("Leader").unwrap().ip).unwrap(),
        );
        Self {
            sim,
            initial: vec![house],
        }
    }

    fn id(&self, name: &str) -> PlayerId {
        PlayerId(self.sim.player(name).unwrap().uuid.clone())
    }

    fn host(&self, name: &str) -> IpAddr {
        self.sim.player(name).unwrap().ip
    }

    fn current(&self) -> Vec<HouseholdState> {
        let mut house = self.initial[0].clone();
        house.apply_topology(&get_zone_group_state(&self.sim.lan(), self.host("Leader")).unwrap());
        vec![house]
    }

    fn surface(&self, cached: Vec<HouseholdState>) -> Surface {
        let survey: Survey = Box::new(move |_| Ok(cached.clone()));
        Surface::new(
            Box::new(self.sim.lan()),
            survey,
            Policy::default(),
            Box::new(SystemClock),
        )
        .with_action_log(Box::new(MemStore::default()), "test")
    }

    fn join(&self, room: &str, coordinator: &str) {
        soap::join_group(&self.sim.lan(), self.host(room), &self.id(coordinator)).unwrap();
    }

    fn play(&self, room: &str) {
        control::play_uri(&self.sim.lan(), &self.current(), &self.id(room), MUSIC, "").unwrap();
    }

    fn plays(&self, room: &str) {
        assert_eq!(
            soap::get_media_info(&self.sim.lan(), self.host(room))
                .unwrap()
                .uri,
            MUSIC
        );
        assert_eq!(
            soap::get_transport_info(&self.sim.lan(), self.host(room))
                .unwrap()
                .state,
            TransportState::Playing
        );
    }

    fn alone(&self, room: &str) {
        let current = self.current();
        let target = resolve_room(&current, room).unwrap();
        assert_eq!(target.room.primary, target.room.coordinator);
        let group = current[0]
            .groups
            .iter()
            .find(|group| group.coordinator == target.room.primary)
            .unwrap();
        assert_eq!(group.members.len(), target.room.players.len());
        if room == "Leader" {
            assert_eq!(target.room.players.len(), 2, "the stereo pair stays bonded");
        }
    }
}

fn group(zone: &str, to: &str) -> GroupRequest {
    GroupRequest {
        zone: zone.into(),
        to: to.into(),
    }
}

fn zone(name: &str) -> ZoneRequest {
    ZoneRequest { zone: name.into() }
}

#[test]
fn cached_already_grouped_rooms_are_rejoined_and_undo_uses_the_actual_before_state() {
    for generation in [1, 2] {
        let house = House::new(generation);
        house.play("Leader");
        house.join("Member", "Leader");
        let cached = house.current();
        control::leave(&house.sim.lan(), &cached, &house.id("Member")).unwrap();
        let surface = house.surface(cached);
        let from = house.sim.soap_log().len();
        let result = surface
            .group(&Client::Cli, &group("Member", "Leader"))
            .unwrap();
        assert!(result.changed, "S{generation}: {result:?}");
        assert_eq!(
            resolve_room(&house.current(), "Member")
                .unwrap()
                .room
                .coordinator,
            house.id("Leader")
        );
        assert!(
            house.sim.soap_log()[from..]
                .iter()
                .all(|call| call.room != "Unrelated")
        );
        let undo = surface.undo(&Client::Cli, false).unwrap().unwrap();
        assert!(undo.failures.is_empty(), "S{generation}: {undo:?}");
        house.alone("Member");
        house.alone("Leader");
        house.plays("Leader");
    }
}

#[test]
fn grouping_follows_the_named_destinations_current_coordinator() {
    for generation in [1, 2] {
        let house = House::new(generation);
        house.play("Guest");
        house.join("Leader", "Guest");
        let surface = house.surface(house.initial.clone());
        assert!(
            surface
                .group(&Client::Cli, &group("Member", "Leader"))
                .unwrap()
                .changed
        );
        let current = house.current();
        for room in ["Leader", "Member"] {
            assert_eq!(
                resolve_room(&current, room).unwrap().room.coordinator,
                house.id("Guest")
            );
        }
        assert_eq!(
            resolve_room(&current, "Leader").unwrap().room.players.len(),
            2
        );
        house.plays("Guest");
    }
}

#[test]
fn cached_alone_rooms_leave_their_actual_group_including_a_stereo_pair() {
    for generation in [1, 2] {
        for selected in ["Member", "Leader"] {
            let house = House::new(generation);
            house.play("Guest");
            house.join(selected, "Guest");
            let surface = house.surface(house.initial.clone());
            let result = surface.ungroup(&Client::Cli, &zone(selected)).unwrap();
            assert!(result.changed, "S{generation} {selected}: {result:?}");
            house.alone(selected);
            house.plays("Guest");
        }
    }
}

#[test]
fn ungroup_all_uses_current_member_order_and_leaves_the_original_leader_playing() {
    for generation in [1, 2] {
        let house = House::new(generation);
        house.play("Leader");
        house.join("Member", "Leader");
        house.join("Guest", "Leader");
        let surface = house.surface(house.initial.clone());
        let from = house.sim.soap_log().len();
        assert!(surface.ungroup(&Client::Cli, &zone("all")).unwrap().changed);
        for room in ["Leader", "Member", "Guest", "Unrelated"] {
            house.alone(room);
        }
        house.plays("Leader");
        assert!(!house.sim.soap_log()[from..].iter().any(|call| {
            call.action == "DelegateGroupCoordinationTo"
                || (call.room == "Leader" && call.action == "SetAVTransportURI")
        }));
    }
}

#[test]
fn ungroup_all_does_not_expand_to_rooms_first_discovered_during_admission() {
    for generation in [1, 2] {
        let house = House::new(generation);
        let mut cached = house.initial.clone();
        let guest = house.id("Guest");
        cached[0].players.retain(|player| player.id != guest);
        cached[0].rooms.retain(|room| room.primary != guest);
        cached[0].groups.retain(|group| group.coordinator != guest);
        house.play("Leader");
        house.join("Member", "Leader");
        house.join("Guest", "Leader");
        let surface = house.surface(cached);
        let from = house.sim.soap_log().len();
        assert!(surface.ungroup(&Client::Cli, &zone("all")).unwrap().changed);
        house.alone("Leader");
        house.alone("Member");
        house.plays("Guest");
        assert!(!house.sim.soap_log()[from..].iter().any(|call| {
            call.room == "Guest" && !call.action.starts_with("Get") && call.action != "Browse"
        }));
    }
}

#[test]
fn actual_grouping_noops_stay_read_only_even_when_the_cache_disagrees() {
    for generation in [1, 2] {
        let house = House::new(generation);
        house.join("Member", "Leader");
        let grouped = house.current();
        let surface = house.surface(house.initial.clone());
        let from = house.sim.soap_log().len();
        assert!(
            !surface
                .group(&Client::Cli, &group("Member", "Leader"))
                .unwrap()
                .changed
        );
        assert!(
            house.sim.soap_log()[from..]
                .iter()
                .all(|call| call.action == "GetZoneGroupState")
        );

        control::leave(&house.sim.lan(), &grouped, &house.id("Member")).unwrap();
        let surface = house.surface(grouped);
        let from = house.sim.soap_log().len();
        assert!(
            !surface
                .ungroup(&Client::Cli, &zone("Member"))
                .unwrap()
                .changed
        );
        assert!(
            house.sim.soap_log()[from..]
                .iter()
                .all(|call| call.action == "GetZoneGroupState")
        );
    }
}

struct LaggingMemberLocation {
    lan: SimLan,
    host: IpAddr,
    old: IpAddr,
    calls: Arc<Mutex<Vec<IpAddr>>>,
}

impl Transport for LaggingMemberLocation {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        self.calls.lock().unwrap().push(host);
        let response = self.lan.soap_post(host, path, action, body)?;
        if action.ends_with("#GetZoneGroupState\"") {
            Ok(response.replace(&description_url(self.host), &description_url(self.old)))
        } else {
            Ok(response)
        }
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.lan.http_get(url)
    }
}

#[test]
fn later_grouping_reads_keep_an_earlier_rooms_independently_verified_address() {
    for generation in [1, 2] {
        let mut house = House::new(generation);
        house.play("Leader");
        house.join("Member", "Leader");
        let mut cached = house.initial.clone();
        let member = house.id("Member");
        let old = house.host("Member");
        let host = house.sim.change_address("Member").unwrap();
        cached[0]
            .players
            .iter_mut()
            .find(|player| player.id == member)
            .unwrap()
            .ip = host;
        // Member is admitted first; every later selected endpoint still
        // advertises its old Location. Only Member's own read proves `host`.
        cached[0].rooms.sort_by_key(|room| room.primary != member);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let surface = Surface::new(
            Box::new(LaggingMemberLocation {
                lan: house.sim.lan(),
                host,
                old,
                calls: Arc::clone(&calls),
            }),
            Box::new(move |_| Ok(cached.clone())),
            Policy::default(),
            Box::new(SystemClock),
        );
        assert!(surface.ungroup(&Client::Cli, &zone("all")).unwrap().changed);
        assert!(
            !calls.lock().unwrap().contains(&old),
            "S{generation}: a stale peer Location replaced verified identity"
        );
        house.alone("Member");
        house.plays("Leader");
    }
}
