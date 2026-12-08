use super::*;
use crate::surface::announce::{Announcements, TOOL};
use crate::surface::{Surface, room_view};
use crate::{ErrorCode, zones::zone_views};
use fsonos_core::announce::clip::MediaStore;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::{HouseholdState, Room};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{Generation, HouseholdId, Player, PlayerId, TransportState, ZoneGroup};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct NoIo;

impl Transport for NoIo {
    fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
        panic!("reviewed announcement admission must not contact a speaker")
    }
}

fn household(s2: bool) -> HouseholdState {
    let generation = if s2 { Generation::S2 } else { Generation::S1 };
    let players: Vec<_> = ["Main", "Kitchen", "Office", "Other"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| Player {
            id: PlayerId(format!("RINCON_TEST_ANNOUNCE_{name}")),
            room_name: name.into(),
            ip: format!("192.0.2.{}", 10 + index).parse().unwrap(),
            model: String::new(),
            generation,
        })
        .collect();
    HouseholdState {
        id: Some(HouseholdId("TEST_ANNOUNCEMENT_HOUSEHOLD".into())),
        groups: vec![
            ZoneGroup {
                coordinator: players[0].id.clone(),
                members: players[..3]
                    .iter()
                    .map(|player| player.id.clone())
                    .collect(),
            },
            ZoneGroup {
                coordinator: players[3].id.clone(),
                members: vec![players[3].id.clone()],
            },
        ],
        rooms: players
            .iter()
            .enumerate()
            .map(|(index, player)| Room {
                name: player.room_name.clone(),
                primary: player.id.clone(),
                players: vec![player.id.clone()],
                missing: Vec::new(),
                coordinator: players[if index < 3 { 0 } else { 3 }].id.clone(),
            })
            .collect(),
        players,
    }
}

struct Rig {
    surface: Arc<Surface>,
    houses: Arc<Mutex<Vec<HouseholdState>>>,
    surveys: Arc<AtomicUsize>,
}

impl Rig {
    fn new(s2: bool) -> Self {
        let houses = Arc::new(Mutex::new(vec![household(s2)]));
        let surveys = Arc::new(AtomicUsize::new(0));
        let current = Arc::clone(&houses);
        let count = Arc::clone(&surveys);
        let surface = Surface::new(
            Box::new(NoIo),
            Box::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(current.lock().unwrap().clone())
            }),
            Policy::default(),
            Box::new(SystemClock),
        )
        .with_announcements(Announcements::new(
            MediaStore::new(std::path::Path::new("/unused-reviewed-announcement-test")),
            Box::new(|| Some("http://192.0.2.1:3400".into())),
        ));
        Self {
            surface: Arc::new(surface),
            houses,
            surveys,
        }
    }

    fn request(&self, names: &[&str]) -> AnnounceRequest {
        AnnounceRequest {
            text: Some("Only the reviewed rooms should hear this".into()),
            rooms: names.iter().map(|name| (*name).into()).collect(),
            expected_revisions: Some(
                names
                    .iter()
                    .map(|name| {
                        let view = self.surface.resolve_rooms(&Client::Cli, name).unwrap();
                        (view.target, view.revision)
                    })
                    .collect(),
            ),
            ..AnnounceRequest::default()
        }
    }

    fn assert_refused(&self, request: &AnnounceRequest, code: ErrorCode) {
        for result in [
            self.surface.announce(&Client::Cli, request).map(|_| ()),
            self.surface
                .start_announcement(&Client::Cli, request)
                .map(|_| ()),
        ] {
            assert_eq!(result.unwrap_err().code, code);
            assert_eq!(self.surface.announcements_pending(), 0);
            assert!(
                self.surface
                    .list_announcements(&Client::Cli)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn identical_display_names_cannot_substitute_different_physical_recipients() {
    for s2 in [false, true] {
        let rig = Rig::new(s2);
        let request = rig.request(&["Kitchen"]);
        let mut houses = rig.houses.lock().unwrap();
        let before = zone_views(&houses, |_| TransportState::Unknown);
        houses[0].players[1].room_name = "Office".into();
        houses[0].rooms[1].name = "Office".into();
        houses[0].players[2].room_name = "Kitchen".into();
        houses[0].rooms[2].name = "Kitchen".into();
        let after = zone_views(&houses, |_| TransportState::Unknown);
        assert_eq!(
            before, after,
            "the old name-only review cannot see the swap"
        );
        drop(houses);
        // This survey-backed fixture models a newly received live inventory.
        rig.surface.invalidate();
        rig.assert_refused(&request, ErrorCode::NotCoordinator);
    }
}

#[test]
fn affected_bonded_players_and_addresses_are_part_of_announcement_review() {
    for s2 in [false, true] {
        for bonded in [false, true] {
            let rig = Rig::new(s2);
            let request = rig.request(&["Kitchen"]);
            let mut houses = rig.houses.lock().unwrap();
            if bonded {
                let mut partner = houses[0].players[1].clone();
                partner.id = PlayerId("RINCON_TEST_ANNOUNCE_PARTNER".into());
                partner.ip = "192.0.2.40".parse().unwrap();
                houses[0].groups[0].members.push(partner.id.clone());
                houses[0].rooms[1].players.push(partner.id.clone());
                houses[0].players.push(partner);
            } else {
                houses[0].players[1].ip = "192.0.2.41".parse().unwrap();
            }
            drop(houses);
            rig.surface.invalidate();
            rig.assert_refused(&request, ErrorCode::NotCoordinator);
        }
    }
}

#[test]
fn changed_aliases_cannot_redirect_reviewed_announcement_admission() {
    let mut rig = Rig::new(true);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("aliases.toml");
    std::fs::write(&path, "[aliases]\nnotice = ['Kitchen']\n").unwrap();
    let surface = Arc::into_inner(rig.surface).expect("the new test rig owns its surface");
    rig.surface = Arc::new(surface.with_aliases_file(path.clone()));
    let request = rig.request(&["notice"]);
    std::fs::write(&path, "[aliases]\nnotice = ['Office']\n").unwrap();
    rig.assert_refused(&request, ErrorCode::NotCoordinator);
}

#[test]
fn every_target_needs_one_valid_proof_before_discovery_or_publication() {
    let rig = Rig::new(true);
    let valid = rig.request(&["Kitchen", "Office"]);
    let proof = valid.expected_revisions.as_ref().unwrap()["Kitchen"].clone();
    for (rooms, revisions) in [
        (vec![], BTreeMap::new()),
        (vec!["Kitchen"], BTreeMap::new()),
        (
            vec!["Kitchen", "Office"],
            BTreeMap::from([("Kitchen", proof.as_str())]),
        ),
        (
            vec!["Kitchen"],
            BTreeMap::from([("Office", proof.as_str())]),
        ),
        (
            vec!["Kitchen", "Kitchen"],
            BTreeMap::from([("Kitchen", proof.as_str()), ("Other", proof.as_str())]),
        ),
        (
            vec!["Kitchen"],
            BTreeMap::from([("Kitchen", "not-a-revision")]),
        ),
    ] {
        let request = AnnounceRequest {
            rooms: rooms.into_iter().map(str::to_string).collect(),
            expected_revisions: Some(
                revisions
                    .into_iter()
                    .map(|(key, value)| (key.into(), value.into()))
                    .collect(),
            ),
            ..valid.clone()
        };
        let reads = rig.surveys.load(Ordering::SeqCst);
        rig.assert_refused(&request, ErrorCode::InvalidArgument);
        assert_eq!(rig.surveys.load(Ordering::SeqCst), reads);
    }
}

#[test]
fn admission_uses_one_snapshot_and_keeps_its_exact_players_while_a_job_waits() {
    let rig = Rig::new(true);
    let request = rig.request(&["Kitchen", "Office"]);
    // A different group is not a dependency of this review.
    rig.houses.lock().unwrap()[0].players[3].ip = "192.0.2.50".parse().unwrap();
    rig.surface.invalidate();
    let reads = rig.surveys.load(Ordering::SeqCst);
    let (prepared, turn, job) = rig
        .surface
        .prepare_announcement(&Client::Cli, &request, None, TOOL)
        .unwrap();
    assert_eq!(rig.surveys.load(Ordering::SeqCst), reads + 1);
    assert_eq!(
        prepared.players,
        [
            (0, PlayerId("RINCON_TEST_ANNOUNCE_Kitchen".into())),
            (0, PlayerId("RINCON_TEST_ANNOUNCE_Office".into()))
        ]
    );
    assert_eq!(prepared.context.rooms, ["Kitchen@S2", "Office@S2"]);
    rig.houses.lock().unwrap()[0].rooms[1].name = "Renamed after admission".into();
    rig.surface.invalidate();
    rig.surface.stop_announcements();
    let result = rig
        .surface
        .deliver_announcement(&Client::Cli, prepared, &job.control);
    assert!(
        result
            .as_ref()
            .unwrap()
            .households
            .iter()
            .all(|house| house.outcome == "cancelled")
    );
    job.finish(&result, 20);
    drop(turn);
    assert_eq!(rig.surface.announcements_pending(), 0);
    assert_eq!(
        rig.surface.list_announcements(&Client::Cli).unwrap()[0].rooms,
        ["Kitchen@S2", "Office@S2"]
    );
}

#[test]
fn legacy_announcement_requests_keep_their_omitted_room_default() {
    let request: AnnounceRequest =
        serde_json::from_value(serde_json::json!({ "chime": "bell" })).unwrap();
    assert!(request.expected_revisions.is_none());
    assert!(
        serde_json::to_value(&request)
            .unwrap()
            .get("expected_revisions")
            .is_none()
    );
    request.validate_audience().unwrap();
    let houses = vec![household(true)];
    let rooms = room_view(&houses, None, &Client::Cli);
    assert_eq!(
        super::super::targets(&rooms, &request.rooms).unwrap().len(),
        4
    );
}
