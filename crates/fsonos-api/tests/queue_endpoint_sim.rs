//! Queue reads and controls retain verified endpoints through lagging topology.

use fsonos_api::surface::Surface;
use fsonos_api::surface::queue::{QueuePlayRequest, QueueRemoveRequest, QueueSearchRequest};
use fsonos_core::HouseholdState;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_proto::content::{QUEUE, browse_snapshot};
use fsonos_proto::control as soap;
use fsonos_proto::soap::{ZONE_GROUP_TOPOLOGY, args_xml, envelope};
use fsonos_proto::ssdp::description_url;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const LEAD: &str = "Queue leader";
const MEMBER: &str = "Queue member";
const OTHER: &str = "Other room";
const RADIO: &str = "x-rincon-mp3radio://example.invalid/station";
const UNREVIEWED_ADDRESS: &str = "192.0.2.249";
const TRACKS: [&str; 3] = [
    "x-file-cifs://example.invalid/first.flac",
    "x-file-cifs://example.invalid/second.flac",
    "x-file-cifs://example.invalid/third.flac",
];

#[derive(Clone, Copy)]
enum Fault {
    None,
    DifferentPlayer,
    Unavailable,
    BootDuringDescription,
    UnavailableAfterSelection,
    MemberMovedAfterSelection,
}

struct LaggingTopology {
    lan: SimLan,
    topology: String,
    leader: PlayerId,
    host: IpAddr,
    member_host: IpAddr,
    old_hosts: Vec<IpAddr>,
    calls: Arc<Mutex<Vec<IpAddr>>>,
    descriptions: Arc<AtomicUsize>,
    fault: Fault,
    described: AtomicBool,
    selected: AtomicBool,
}

impl Transport for LaggingTopology {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        self.calls.lock().unwrap().push(host);
        if self.old_hosts.contains(&host)
            || host.to_string() == UNREVIEWED_ADDRESS
            || (matches!(self.fault, Fault::MemberMovedAfterSelection)
                && self.selected.load(Ordering::SeqCst)
                && host == self.member_host)
        {
            return Err(ProtoError::Network {
                target: host.to_string(),
                detail: "the old simulated address no longer answers".into(),
            });
        }
        let response = self.lan.soap_post(host, path, action, body)?;
        if action.ends_with("#Browse\"") {
            self.selected.store(true, Ordering::SeqCst);
        }
        if !action.ends_with("#GetZoneGroupState\"") {
            return Ok(response);
        }
        let mut topology = self.topology.clone();
        if matches!(self.fault, Fault::MemberMovedAfterSelection)
            && self.selected.load(Ordering::SeqCst)
        {
            topology = topology.replace(
                &description_url(self.old_hosts[1]),
                &description_url(UNREVIEWED_ADDRESS.parse().unwrap()),
            );
        }
        if matches!(self.fault, Fault::BootDuringDescription)
            && self.described.load(Ordering::SeqCst)
        {
            // A different boot must not become a correction to an address.
            let prefix = "BootSeq=\"";
            let start = topology.find(prefix).unwrap() + prefix.len();
            let end = start + topology[start..].find('"').unwrap();
            let boot = topology[start..end].parse::<u32>().unwrap();
            topology.replace_range(start..end, &boot.wrapping_add(1).to_string());
        }
        Ok(envelope(
            &ZONE_GROUP_TOPOLOGY,
            "GetZoneGroupStateResponse",
            &args_xml(&[("ZoneGroupState", &topology)]),
        ))
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.descriptions.fetch_add(1, Ordering::SeqCst);
        if url == description_url(self.host) {
            self.described.store(true, Ordering::SeqCst);
            if matches!(self.fault, Fault::Unavailable)
                || (matches!(self.fault, Fault::UnavailableAfterSelection)
                    && self.selected.load(Ordering::SeqCst))
            {
                return Err(ProtoError::Network {
                    target: url.into(),
                    detail: "injected unavailable endpoint identity".into(),
                });
            }
            if matches!(self.fault, Fault::DifferentPlayer) {
                return self
                    .lan
                    .http_get(url)
                    .map(|description| description.replace(&self.leader.0, "DifferentPlayer"));
            }
        }
        self.lan.http_get(url)
    }
}

struct Fixture {
    sim: SimHandle,
    surface: Surface,
    host: IpAddr,
    old_hosts: Vec<IpAddr>,
    calls: Arc<Mutex<Vec<IpAddr>>>,
    descriptions: Arc<AtomicUsize>,
    grouped: bool,
}

impl Fixture {
    fn new(generation: u8, grouped: bool, fresh_coordinator: bool, fault: Fault) -> Self {
        let model = if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        };
        let players = [LEAD, MEMBER, OTHER].map(|room| SimPlayerSpec::new(room, model));
        let builder = SimHousehold::builder();
        let mut sim = if generation == 1 {
            builder.s1(players)
        } else {
            builder.s2(players)
        }
        .spawn()
        .unwrap();
        let leader = PlayerId(sim.player(LEAD).unwrap().uuid.clone());
        let old_host = sim.player(LEAD).unwrap().ip;
        let member = sim.player(MEMBER).unwrap().ip;
        let lan = sim.lan();
        if grouped {
            soap::join_group(&lan, member, &leader).unwrap();
        }
        for (uri, title) in TRACKS.into_iter().zip(["First", "Second", "Third"]) {
            let metadata = format!(
                "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
                 xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
                 xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
                 <item id=\"test:{title}\" parentID=\"Q:0\" restricted=\"1\">\
                 <dc:title>{title}</dc:title>\
                 <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
                 <res>{uri}</res></item></DIDL-Lite>"
            );
            soap::add_uri_to_queue(&lan, old_host, uri, &metadata, false).unwrap();
        }
        soap::set_av_transport_uri(&lan, old_host, RADIO, "").unwrap();
        soap::play(&lan, old_host).unwrap();
        for player in sim.players() {
            soap::set_volume(&lan, player.ip, 90).unwrap();
        }
        let state = get_zone_group_state(&lan, old_host).unwrap();
        let mut house = HouseholdState::default();
        house.apply_topology(&state);
        let response = fsonos_proto::soap::call(
            &lan,
            old_host,
            &ZONE_GROUP_TOPOLOGY,
            "GetZoneGroupState",
            "",
        )
        .unwrap();
        let mut topology = response.require("ZoneGroupState").unwrap().to_string();
        let host = sim.change_address(LEAD).unwrap();
        let mut old_hosts = vec![old_host];
        if grouped {
            sim.change_address(MEMBER).unwrap();
            old_hosts.push(member);
        }
        for player in &mut house.players {
            if let Some(current) = sim
                .players()
                .iter()
                .find(|current| current.uuid == player.id.0)
            {
                player.ip = current.ip;
            }
        }
        if fresh_coordinator {
            // The member was discovered first; topology, not that older
            // inventory, knows the coordinator's new address in this variant.
            house
                .players
                .iter_mut()
                .find(|p| p.id == leader)
                .unwrap()
                .ip = old_host;
            topology = topology.replace(&description_url(old_host), &description_url(host));
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let descriptions = Arc::new(AtomicUsize::new(0));
        let surface = Surface::new(
            Box::new(LaggingTopology {
                lan: sim.lan(),
                topology,
                leader,
                host,
                member_host: sim.player(MEMBER).unwrap().ip,
                old_hosts: old_hosts.clone(),
                calls: Arc::clone(&calls),
                descriptions: Arc::clone(&descriptions),
                fault,
                described: AtomicBool::new(false),
                selected: AtomicBool::new(false),
            }),
            Box::new(move |_| Ok(vec![house.clone()])),
            Policy::default(),
            Box::new(SystemClock),
        );
        Self {
            sim,
            surface,
            host,
            old_hosts,
            calls,
            descriptions,
            grouped,
        }
    }

    fn room(&self) -> &'static str {
        if self.grouped { MEMBER } else { LEAD }
    }

    fn writes_since(&self, marker: usize) -> Vec<String> {
        self.sim.soap_log()[marker..]
            .iter()
            .filter(|call| !call.action.starts_with("Get") && call.action != "Browse")
            .map(|call| call.action.clone())
            .collect()
    }
}

#[test]
fn queue_browse_play_and_removal_keep_the_verified_coordinator_and_group_addresses() {
    for generation in [1, 2] {
        for grouped in [false, true] {
            let f = Fixture::new(generation, grouped, false, Fault::None);
            let view = f.surface.queue(&Client::Cli, f.room(), 0, 10).unwrap();
            assert_eq!(view.total, 3);
            assert_eq!(view.zone, LEAD);
            let agent = Client::Tailnet("tag:queue-agent".into());
            let result = f
                .surface
                .queue_play(
                    &agent,
                    &QueuePlayRequest {
                        zone: f.room().into(),
                        position: 2,
                        expected_uri: view.items[1].uri.clone(),
                        expected_revision: view.revision.clone(),
                    },
                )
                .unwrap();
            assert!(result.changed);
            assert_eq!(
                soap::get_position_info(&f.sim.lan(), f.host).unwrap().track,
                2
            );
            assert_eq!(
                soap::get_transport_info(&f.sim.lan(), f.host)
                    .unwrap()
                    .state,
                TransportState::Playing
            );
            for room in [LEAD, MEMBER] {
                let volume =
                    soap::get_volume(&f.sim.lan(), f.sim.player(room).unwrap().ip).unwrap();
                assert_eq!(volume, if room == LEAD || grouped { 70 } else { 90 });
            }
            assert_eq!(
                soap::get_volume(&f.sim.lan(), f.sim.player(OTHER).unwrap().ip).unwrap(),
                90
            );
            let after = f.surface.queue(&Client::Cli, f.room(), 0, 10).unwrap();
            assert_eq!(after.items, view.items);
            assert_eq!(after.revision, view.revision);
            let removed = f
                .surface
                .queue_remove(
                    &Client::Cli,
                    &QueueRemoveRequest {
                        zone: f.room().into(),
                        position: 3,
                        expected_uris: vec![view.items[2].uri.clone().unwrap()],
                        expected_revision: view.revision,
                    },
                )
                .unwrap();
            assert_eq!((removed.count, removed.remaining), (1, 2));
            assert!(f.descriptions.load(Ordering::SeqCst) > 0);
            assert!(
                f.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|host| !f.old_hosts.contains(host)),
                "a proven live address must not be overwritten by a lagging Location"
            );
        }
    }
}

#[test]
fn a_member_can_resolve_a_coordinator_newer_than_the_discovery_snapshot() {
    for generation in [1, 2] {
        let f = Fixture::new(generation, true, true, Fault::None);
        let view = f.surface.queue(&Client::Cli, MEMBER, 0, 10).unwrap();
        let result = f
            .surface
            .queue_search(
                &Client::Cli,
                &QueueSearchRequest {
                    zone: MEMBER.into(),
                    query: "second".into(),
                    offset: 0,
                    limit: 10,
                    expected_revision: view.revision,
                },
            )
            .unwrap();
        assert_eq!(result.zone, LEAD);
        assert_eq!(result.total, 3);
        assert!(result.complete);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].position, 2);
        assert_eq!(result.items[0].title, "Second");
        assert!(f.descriptions.load(Ordering::SeqCst) > 0);
    }
}

#[test]
fn unavailable_or_conflicting_endpoint_proofs_never_start_or_lower_the_group() {
    for generation in [1, 2] {
        for fault in [
            Fault::DifferentPlayer,
            Fault::Unavailable,
            Fault::BootDuringDescription,
        ] {
            let f = Fixture::new(generation, true, false, fault);
            let marker = f.sim.soap_log().len();
            assert!(
                f.surface
                    .queue_play(
                        &Client::Tailnet("tag:queue-agent".into()),
                        &QueuePlayRequest {
                            zone: MEMBER.into(),
                            position: 2,
                            expected_uri: None,
                            expected_revision: None,
                        },
                    )
                    .is_err()
            );
            assert!(f.writes_since(marker).is_empty());
            assert_eq!(
                soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
                RADIO
            );
            assert_eq!(
                browse_snapshot(&f.sim.lan(), f.host, QUEUE)
                    .unwrap()
                    .objects
                    .len(),
                3
            );
        }
    }
}

#[test]
fn a_previously_verified_endpoint_must_be_proved_again_before_queue_playback() {
    for generation in [1, 2] {
        let f = Fixture::new(generation, true, false, Fault::UnavailableAfterSelection);
        let marker = f.sim.soap_log().len();
        assert!(
            f.surface
                .queue_play(
                    &Client::Tailnet("tag:queue-agent".into()),
                    &QueuePlayRequest {
                        zone: MEMBER.into(),
                        position: 2,
                        expected_uri: None,
                        expected_revision: None,
                    },
                )
                .is_err()
        );
        assert!(f.descriptions.load(Ordering::SeqCst) >= 2);
        assert!(f.writes_since(marker).is_empty());
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
            RADIO
        );
    }
}

#[test]
fn a_changed_member_address_after_admission_cannot_become_a_new_control_destination() {
    for generation in [1, 2] {
        let f = Fixture::new(generation, true, false, Fault::MemberMovedAfterSelection);
        let marker = f.sim.soap_log().len();
        assert!(
            f.surface
                .queue_play(
                    &Client::Tailnet("tag:queue-agent".into()),
                    &QueuePlayRequest {
                        zone: MEMBER.into(),
                        position: 2,
                        expected_uri: None,
                        expected_revision: None,
                    },
                )
                .is_err()
        );
        assert!(f.writes_since(marker).is_empty());
        assert!(
            f.calls
                .lock()
                .unwrap()
                .iter()
                .all(|host| host.to_string() != UNREVIEWED_ADDRESS)
        );
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
            RADIO
        );
    }
}
