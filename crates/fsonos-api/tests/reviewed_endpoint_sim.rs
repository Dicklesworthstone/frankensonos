//! Reviewed controls keep a repaired coordinator address while its topology
//! Location lags. Commands and descriptions use real S1/S2 simulator sockets.

use fsonos_api::surface::queue::{QueueAddOutcome, QueueTrackInput};
use fsonos_api::surface::source_control::{
    ReviewedSource, ReviewedSourceMode, ReviewedSourceOutcome, ReviewedSourceRequest,
};
use fsonos_api::{ErrorCode, Surface};
use fsonos_core::HouseholdState;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::MemStore;
use fsonos_proto::content::{QUEUE, browse_all};
use fsonos_proto::control as soap;
use fsonos_proto::didl::spotify_uri_from_renderer_uri;
use fsonos_proto::ssdp::description_url;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const LEAD: &str = "Lead";
const MEMBER: &str = "Member";
const OTHER: &str = "Other";
const ORIGINAL: [&str; 2] = [
    "x-file-cifs://example.invalid/first.flac",
    "x-file-cifs://example.invalid/second.flac",
];
const RADIO: &str = "x-rincon-mp3radio://example.invalid/original";
const WANTED: &str = "x-rincon-mp3radio://example.invalid/reviewed";
const TRACK: &str = "spotify:track:1000000000000000000001";
const EPISODE: &str = "spotify:episode:1000000000000000000002";

#[derive(Clone, Copy)]
enum Fault {
    None,
    DifferentIdentity,
    JoinAfterWrite,
}

type Calls = Arc<Mutex<Vec<(IpAddr, String)>>>;

struct LaggingLocation {
    lan: SimLan,
    leader: PlayerId,
    host: IpAddr,
    old_host: IpAddr,
    other: IpAddr,
    fault: Fault,
    joined: AtomicBool,
    calls: Calls,
    descriptions: Arc<AtomicUsize>,
}

impl Transport for LaggingLocation {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let verb = action.trim_matches('"').rsplit('#').next().unwrap_or("");
        self.calls.lock().unwrap().push((host, verb.into()));
        let reply = self.lan.soap_post(host, path, action, body)?;
        if verb == "GetZoneGroupState" {
            return Ok(reply.replace(&description_url(self.host), &description_url(self.old_host)));
        }
        if matches!(self.fault, Fault::JoinAfterWrite)
            && host == self.host
            && matches!(verb, "SetAVTransportURI" | "AddURIToQueue")
            && !self.joined.swap(true, Ordering::SeqCst)
        {
            // Another controller changes the real audience after the first
            // acknowledged write. Later reads must see this change.
            soap::join_group(&self.lan, self.other, &self.leader)?;
        }
        Ok(reply)
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        assert_eq!(url, description_url(self.host));
        self.descriptions.fetch_add(1, Ordering::SeqCst);
        let description = self.lan.http_get(url)?;
        Ok(if matches!(self.fault, Fault::DifferentIdentity) {
            description.replace(&self.leader.0, "DifferentPlayer")
        } else {
            description
        })
    }
}

struct Fixture {
    sim: SimHandle,
    surface: Surface,
    leader: PlayerId,
    host: IpAddr,
    old_host: IpAddr,
    other: IpAddr,
    calls: Calls,
    descriptions: Arc<AtomicUsize>,
}

impl Fixture {
    fn new(generation: u8, fault: Fault) -> Self {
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
        let old_host = sim.player(LEAD).unwrap().ip;
        let other = sim.player(OTHER).unwrap().ip;
        let leader = PlayerId(sim.player(LEAD).unwrap().uuid.clone());
        let lan = sim.lan();
        soap::join_group(&lan, sim.player(MEMBER).unwrap().ip, &leader).unwrap();
        for uri in ORIGINAL {
            soap::add_uri_to_queue(&lan, old_host, uri, "", false).unwrap();
        }
        soap::play_from_queue(&lan, old_host, &leader).unwrap();
        soap::seek_track(&lan, old_host, 1).unwrap();
        soap::seek_position(&lan, old_host, 17).unwrap();
        soap::play(&lan, old_host).unwrap();
        soap::pause(&lan, old_host).unwrap();
        soap::set_av_transport_uri(&lan, other, RADIO, "").unwrap();
        soap::play(&lan, other).unwrap();
        for player in sim.players() {
            soap::set_volume(&lan, player.ip, 19).unwrap();
        }
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, old_host).unwrap());
        let host = sim.change_address(LEAD).unwrap();
        // Discovery has repaired inventory. The review is for this exact new
        // address, not permission to discover a different player or group.
        house
            .players
            .iter_mut()
            .find(|player| player.id == leader)
            .unwrap()
            .ip = host;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let descriptions = Arc::new(AtomicUsize::new(0));
        let surface = Surface::new(
            Box::new(LaggingLocation {
                lan: sim.lan(),
                leader: leader.clone(),
                host,
                old_host,
                other,
                fault,
                joined: AtomicBool::new(false),
                calls: Arc::clone(&calls),
                descriptions: Arc::clone(&descriptions),
            }),
            Box::new(move |_| Ok(vec![house.clone()])),
            Policy::default(),
            Box::new(SystemClock),
        )
        .with_action_log(Box::new(MemStore::default()), "http");
        Self {
            sim,
            surface,
            leader,
            host,
            old_host,
            other,
            calls,
            descriptions,
        }
    }

    fn request(&self, mode: ReviewedSourceMode) -> ReviewedSourceRequest {
        ReviewedSourceRequest {
            zone: MEMBER.into(),
            expected_revision: self
                .surface
                .resolve_rooms(&Client::LoopbackHttp, MEMBER)
                .unwrap()
                .revision,
            mode,
            source: if mode == ReviewedSourceMode::Play {
                ReviewedSource::Uri {
                    source_uri: WANTED.into(),
                    title: None,
                }
            } else {
                ReviewedSource::Tracks {
                    tracks: [TRACK, EPISODE, TRACK]
                        .map(|source_uri| QueueTrackInput {
                            source_uri: source_uri.into(),
                            title: None,
                        })
                        .to_vec(),
                }
            },
        }
    }

    fn writes(&self) -> Vec<(IpAddr, String)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, action)| !action.starts_with("Get") && action != "Browse")
            .cloned()
            .collect()
    }

    fn queue(&self) -> Vec<String> {
        browse_all(&self.sim.lan(), self.host, QUEUE)
            .unwrap()
            .into_iter()
            .map(|item| item.res.unwrap().uri)
            .collect()
    }
}

#[test]
fn reviewed_play_and_ordered_adds_keep_the_repaired_address_and_original_audience() {
    for generation in [1, 2] {
        for mode in [
            ReviewedSourceMode::Play,
            ReviewedSourceMode::Next,
            ReviewedSourceMode::Append,
        ] {
            let f = Fixture::new(generation, Fault::None);
            let request = f.request(mode);
            let mut stale_review = request.clone();
            stale_review.expected_revision = "0".repeat(64);
            let failure = f
                .surface
                .control_reviewed_source(&Client::LoopbackHttp, &stale_review)
                .unwrap_err();
            assert_eq!(failure.code, ErrorCode::NotCoordinator);
            assert!(f.calls.lock().unwrap().is_empty());

            let result = f
                .surface
                .control_reviewed_source(&Client::LoopbackHttp, &request)
                .unwrap();
            let expected_writes = match result {
                ReviewedSourceOutcome::Play(outcome) => {
                    assert_eq!(mode, ReviewedSourceMode::Play);
                    assert!(outcome.changed && outcome.complete());
                    assert_eq!(
                        soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
                        WANTED
                    );
                    assert_eq!(
                        soap::get_transport_info(&f.sim.lan(), f.host)
                            .unwrap()
                            .state,
                        TransportState::Playing
                    );
                    assert_eq!(f.queue(), ORIGINAL);
                    vec!["SetAVTransportURI", "Play"]
                }
                ReviewedSourceOutcome::Queue(QueueAddOutcome::Groups(outcome)) => {
                    assert!(outcome.complete && outcome.logged && outcome.undoable);
                    assert!(outcome.failed.is_empty());
                    assert_eq!(outcome.added.len(), 1);
                    assert_eq!(outcome.added[0].coordinator, f.leader.0);
                    let first = if mode == ReviewedSourceMode::Next {
                        1
                    } else {
                        2
                    };
                    assert_eq!(outcome.added[0].queue.first, first + 1);
                    assert_eq!(outcome.added[0].queue.count, 3);
                    let mut queue = f.queue();
                    let selected: Vec<_> = queue
                        .drain(first as usize..first as usize + 3)
                        .map(|uri| spotify_uri_from_renderer_uri(&uri).unwrap())
                        .collect();
                    assert_eq!(selected, [TRACK, EPISODE, TRACK]);
                    assert_eq!(queue, ORIGINAL);
                    let position = soap::get_position_info(&f.sim.lan(), f.host).unwrap();
                    assert_eq!((position.track, position.position_secs), (1, Some(17)));
                    assert_eq!(position.uri, ORIGINAL[0]);
                    assert_eq!(
                        soap::get_transport_info(&f.sim.lan(), f.host)
                            .unwrap()
                            .state,
                        TransportState::Paused
                    );
                    vec!["AddURIToQueue"; 3]
                }
                other => panic!("reviewed queue keeps its group receipt: {other:?}"),
            };
            assert_eq!(
                f.writes(),
                expected_writes
                    .into_iter()
                    .map(|action| (f.host, action.into()))
                    .collect::<Vec<_>>()
            );
            assert!(f.descriptions.load(Ordering::SeqCst) > 1);
            assert!(
                f.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(host, _)| *host != f.old_host)
            );
            assert_eq!(
                soap::get_media_info(&f.sim.lan(), f.other).unwrap().uri,
                RADIO
            );
            assert_eq!(soap::get_volume(&f.sim.lan(), f.other).unwrap(), 19);
        }
    }
}

#[test]
fn a_repaired_review_never_borrows_another_players_identity() {
    for generation in [1, 2] {
        for mode in [ReviewedSourceMode::Play, ReviewedSourceMode::Append] {
            let f = Fixture::new(generation, Fault::DifferentIdentity);
            assert!(
                f.surface
                    .control_reviewed_source(&Client::LoopbackHttp, &f.request(mode))
                    .is_err()
            );
            assert!(f.descriptions.load(Ordering::SeqCst) > 0);
            assert!(f.writes().is_empty());
            assert_eq!(f.queue(), ORIGINAL);
        }
    }
}

#[test]
fn endpoint_identity_cannot_authorize_a_newly_expanded_reviewed_audience() {
    for generation in [1, 2] {
        for mode in [ReviewedSourceMode::Play, ReviewedSourceMode::Append] {
            let f = Fixture::new(generation, Fault::None);
            let request = f.request(mode);
            soap::join_group(&f.sim.lan(), f.other, &f.leader).unwrap();
            assert!(
                f.surface
                    .control_reviewed_source(&Client::LoopbackHttp, &request)
                    .is_err()
            );
            assert!(f.writes().is_empty());
            assert_eq!(f.queue(), ORIGINAL);
        }
    }
}

#[test]
fn audience_drift_after_a_verified_write_reports_uncertainty_without_replay() {
    for generation in [1, 2] {
        for mode in [ReviewedSourceMode::Play, ReviewedSourceMode::Append] {
            let f = Fixture::new(generation, Fault::JoinAfterWrite);
            let result = f
                .surface
                .control_reviewed_source(&Client::LoopbackHttp, &f.request(mode));
            let action = if mode == ReviewedSourceMode::Play {
                assert_eq!(result.unwrap_err().code, ErrorCode::OutcomeUncertain);
                "SetAVTransportURI"
            } else {
                let ReviewedSourceOutcome::Queue(QueueAddOutcome::Groups(outcome)) =
                    result.unwrap()
                else {
                    panic!("a partial reviewed add retains its per-group receipt");
                };
                assert!(!outcome.complete && !outcome.undoable);
                assert_eq!(outcome.failed.len(), 1);
                assert_eq!(outcome.failed[0].error.code, ErrorCode::OutcomeUncertain);
                assert_eq!(f.queue().len(), ORIGINAL.len() + 1);
                "AddURIToQueue"
            };
            assert_eq!(f.writes(), [(f.host, action.into())]);
        }
    }
}
