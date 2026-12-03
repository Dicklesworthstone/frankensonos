//! Queue selection with a caller's revision over real localhost SOAP.
//! Check positive playback/caps/undo as well as rejecting stale selections.

use fsonos_api::ErrorCode;
use fsonos_api::surface::queue::{QueueDto, QueuePlayRequest};
use fsonos_api::surface::{Surface, Survey};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::{ActionFilter, MemStore};
use fsonos_core::{HouseholdState, control, resolve_room};
use fsonos_proto::content::{self, BrowseFlag, QUEUE};
use fsonos_proto::control as soap;
use fsonos_proto::play_mode::{get_play_mode, set_play_mode};
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayMode, PlayerId};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[path = "support/topology.rs"]
mod topology;

const ROOM: &str = "Queue Room";
const OTHER: &str = "Other Room";
const RADIO: &str = "x-rincon-mp3radio://example.invalid/radio";
const A: &str = "spotify:track:SelectionA";

fn setup(generation: u8) -> (SimHandle, Vec<HouseholdState>) {
    let builder = SimHousehold::builder();
    let sim = if generation == 1 {
        builder.s1([
            SimPlayerSpec::new(ROOM, SimModel::Play5Gen1),
            SimPlayerSpec::new(OTHER, SimModel::Play5Gen1),
        ])
    } else {
        builder.s2([
            SimPlayerSpec::new(ROOM, SimModel::One),
            SimPlayerSpec::new(OTHER, SimModel::One),
        ])
    }
    .spawn()
    .unwrap();
    let seeds: Vec<_> = sim.players().iter().map(|p| p.ip).collect();
    let houses = fsonos_core::inventory::survey(&sim.lan(), &seeds, Duration::ZERO)
        .unwrap()
        .households;
    for room in [ROOM, OTHER] {
        let id = resolve_room(&houses, room).unwrap().coordinator.id.clone();
        control::queue_spotify_tracks(
            &sim.lan(),
            &houses,
            &id,
            &[
                (A, "First A"),
                ("spotify:track:SelectionB", "B"),
                (A, "Second A"),
            ],
        )
        .unwrap()
        .expect("synthetic render parameters");
    }
    (sim, houses)
}

fn surface(
    houses: Vec<HouseholdState>,
    transport: impl Transport + Send + Sync + 'static,
) -> Surface {
    let survey: Survey = Box::new(move |_| Ok(houses.clone()));
    Surface::new(
        Box::new(transport),
        survey,
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(MemStore::default()), "test")
}

fn request(view: &QueueDto, position: u32) -> QueuePlayRequest {
    QueuePlayRequest {
        zone: view.zone.clone(),
        position,
        expected_uri: view
            .items
            .iter()
            .find(|i| i.position == position)
            .unwrap()
            .uri
            .clone(),
        expected_revision: view.revision.clone(),
    }
}

fn reads_only(sim: &SimHandle, from: usize) {
    for entry in &sim.soap_log()[from..] {
        assert!(
            entry.action.starts_with("Get") || entry.action == "Browse",
            "{entry:?}"
        );
    }
}

fn agent() -> Client {
    Client::Tailnet("tag:queue-agent".into())
}

#[test]
fn fresh_revision_plays_with_caps_and_undo_without_replacing_the_queue() {
    for generation in [1, 2] {
        let (sim, houses) = setup(generation);
        let target = resolve_room(&houses, ROOM).unwrap();
        let id = target.coordinator.id.clone();
        let host = target.coordinator.ip;
        set_play_mode(&sim.lan(), host, PlayMode::ShuffleRepeatOne).unwrap();
        control::play_uri(&sim.lan(), &houses, &id, RADIO, "").unwrap();
        control::set_volume(&sim.lan(), &houses, &id, 90).unwrap();
        let s = surface(houses.clone(), sim.lan());
        let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
        let result = s.queue_play(&agent(), &request(&view, 2)).unwrap();
        assert!(result.changed);
        assert!(!result.notes.is_empty(), "volume cap should be reported");
        assert_eq!(soap::get_position_info(&sim.lan(), host).unwrap().track, 2);
        assert_eq!(
            get_play_mode(&sim.lan(), host).unwrap(),
            PlayMode::ShuffleRepeatOne
        );
        assert_eq!(control::volume(&sim.lan(), &houses, &id).unwrap(), 70);
        let after = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
        assert_eq!(after.revision, view.revision);
        assert_eq!(after.items, view.items);
        let undo = s
            .undo(&agent(), false)
            .unwrap()
            .expect("queue start is undoable");
        assert!(undo.failures.is_empty(), "{undo:?}");
        assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, RADIO);
        assert_eq!(
            s.queue(&Client::Cli, ROOM, 0, 100).unwrap().revision,
            view.revision
        );
    }
}

#[test]
fn queue_play_waits_for_coherent_topology_then_uses_the_original_selection() {
    for generation in [1, 2] {
        let (sim, houses) = setup(generation);
        let target = resolve_room(&houses, ROOM).unwrap();
        let id = target.coordinator.id.clone();
        let host = target.coordinator.ip;
        control::play_uri(&sim.lan(), &houses, &id, RADIO, "").unwrap();
        control::set_volume(&sim.lan(), &houses, &id, 90).unwrap();
        let enabled = Arc::new(AtomicBool::new(false));
        let s = surface(
            houses,
            topology::IncoherentTopology {
                inner: sim.lan(),
                enabled: Arc::clone(&enabled),
            },
        );
        let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
        let request = request(&view, 2);
        enabled.store(true, Ordering::SeqCst);
        let calls = sim.soap_log().len();
        let failure = s.queue_play(&agent(), &request).unwrap_err();
        assert_eq!(failure.code, ErrorCode::UpnpFault);
        assert!(failure.detail.contains("incoherent topology"));
        reads_only(&sim, calls);
        assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, RADIO);
        assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 90);

        enabled.store(false, Ordering::SeqCst);
        assert!(s.queue_play(&agent(), &request).unwrap().changed);
        assert_eq!(soap::get_position_info(&sim.lan(), host).unwrap().track, 2);
        assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 70);
        assert_eq!(
            s.queue(&Client::Cli, ROOM, 0, 100).unwrap().items,
            view.items
        );
    }
}

#[test]
fn duplicate_uri_at_the_same_position_does_not_make_an_old_revision_valid() {
    let (sim, houses) = setup(2);
    let target = resolve_room(&houses, ROOM).unwrap();
    let id = target.coordinator.id.clone();
    let host = target.coordinator.ip;
    let s = surface(houses.clone(), sim.lan());
    let before = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
    let req = request(&before, 3);
    let page = content::browse(&sim.lan(), host, QUEUE, BrowseFlag::DirectChildren, 0, 1).unwrap();
    soap::remove_track_range_from_queue(&sim.lan(), host, page.update_id, 1, 1).unwrap();
    control::queue_spotify_tracks(&sim.lan(), &houses, &id, &[(A, "Third A")])
        .unwrap()
        .expect("synthetic render parameters");
    let now = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
    assert_eq!(now.total, before.total);
    assert_eq!(
        now.items[2].uri, req.expected_uri,
        "URI alone still matches"
    );
    assert_ne!(now.revision, before.revision);
    control::set_volume(&sim.lan(), &houses, &id, 90).unwrap();
    let calls = sim.soap_log().len();
    let failure = s.queue_play(&agent(), &req).unwrap_err();
    assert_eq!(failure.code, ErrorCode::QueueChanged);
    reads_only(&sim, calls);
    assert_eq!(control::volume(&sim.lan(), &houses, &id).unwrap(), 90);
    let log = s
        .recent_actions(&agent(), &ActionFilter::default())
        .unwrap();
    assert_eq!(log.len(), 1);
    assert!(log[0].action.decision.starts_with("deny:"));
    assert!(log[0].action.before_state.is_none());
}

#[test]
fn another_coordinators_token_is_rejected_even_with_identical_tracks() {
    let (sim, houses) = setup(2);
    let s = surface(houses, sim.lan());
    let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
    let mut req = request(&view, 1);
    req.zone = OTHER.into();
    let other = s.queue(&Client::Cli, OTHER, 0, 100).unwrap();
    assert_eq!(view.items[0].uri, other.items[0].uri);
    let calls = sim.soap_log().len();
    assert_eq!(
        s.queue_play(&Client::Cli, &req).unwrap_err().code,
        ErrorCode::QueueChanged
    );
    reads_only(&sim, calls);
}

struct EditDuringPreparation {
    inner: SimLan,
    topologies: Arc<AtomicUsize>,
}

impl Transport for EditDuringPreparation {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let response = self.inner.soap_post(host, path, action, body)?;
        if action.ends_with("#GetZoneGroupState\"")
            && self.topologies.fetch_add(1, Ordering::SeqCst) == 1
        {
            soap::enqueue_uri(&self.inner, host, "test:concurrent-edit", "", 0, false)?;
        }
        Ok(response)
    }
}

#[test]
fn a_valid_token_does_not_skip_the_final_preparation_recheck() {
    let (sim, houses) = setup(2);
    let topologies = Arc::new(AtomicUsize::new(0));
    let s = surface(
        houses,
        EditDuringPreparation {
            inner: sim.lan(),
            topologies: Arc::clone(&topologies),
        },
    );
    let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
    topologies.store(0, Ordering::SeqCst);
    let calls = sim.soap_log().len();
    assert_eq!(
        s.queue_play(&Client::Cli, &request(&view, 1))
            .unwrap_err()
            .code,
        ErrorCode::QueueChanged
    );
    assert!(topologies.load(Ordering::SeqCst) >= 2);
    assert!(!sim.soap_log()[calls..].iter().any(|e| matches!(
        e.action.as_str(),
        "SetAVTransportURI" | "Seek" | "Play" | "SetVolume"
    )));
}

#[derive(Debug, Clone, Copy)]
enum StartChange {
    Queue,
    TotalMatches,
    Group,
    Source,
}

#[derive(Debug, Clone, Copy)]
enum StartBoundary {
    Dispatch,
    AfterSource,
    AfterSeek,
}

struct ChangeDuringStart {
    inner: SimLan,
    host: IpAddr,
    other: IpAddr,
    coordinator: PlayerId,
    enabled: Arc<AtomicBool>,
    changed: Arc<AtomicBool>,
    browses: AtomicUsize,
    boundary: StartBoundary,
    change: StartChange,
}

impl Transport for ChangeDuringStart {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let mut response = self.inner.soap_post(host, path, action, body)?;
        if host != self.host || !self.enabled.load(Ordering::SeqCst) {
            return Ok(response);
        }
        if action.ends_with("#Browse\"") {
            self.browses.fetch_add(1, Ordering::SeqCst);
            if matches!(self.change, StartChange::TotalMatches)
                && self.changed.load(Ordering::SeqCst)
            {
                // Preserve the item, URI and UpdateID, changing only the
                // queue size that contributes to the admitted revision.
                let page = content::parse_browse_response(&response)?;
                response = response.replace(
                    &format!("<TotalMatches>{}</TotalMatches>", page.total_matches),
                    &format!("<TotalMatches>{}</TotalMatches>", page.total_matches + 1),
                );
            }
        }
        let boundary = match self.boundary {
            // This surface has no action log or sleep service. Its initial
            // selection, pre-cap and post-cap checks are three queue reads;
            // the next topology read belongs to core's staged queue start.
            StartBoundary::Dispatch => {
                action.ends_with("#GetZoneGroupState\"") && self.browses.load(Ordering::SeqCst) == 3
            }
            StartBoundary::AfterSource => action.ends_with("#SetAVTransportURI\""),
            StartBoundary::AfterSeek => action.ends_with("#Seek\""),
        };
        if boundary && !self.changed.swap(true, Ordering::SeqCst) {
            match self.change {
                StartChange::Queue => {
                    let page = content::browse(
                        &self.inner,
                        host,
                        QUEUE,
                        BrowseFlag::DirectChildren,
                        0,
                        1,
                    )?;
                    // Position two now names the repeated A instead of B.
                    soap::remove_track_range_from_queue(&self.inner, host, page.update_id, 1, 1)?;
                }
                StartChange::TotalMatches => {}
                StartChange::Group => {
                    soap::join_group(&self.inner, self.other, &self.coordinator)?;
                }
                StartChange::Source => {
                    soap::set_av_transport_uri(
                        &self.inner,
                        host,
                        "test:owner-selected-source",
                        "",
                    )?;
                }
            }
        }
        Ok(response)
    }
}

fn racing_surface(
    houses: Vec<HouseholdState>,
    sim: &SimHandle,
    boundary: StartBoundary,
    change: StartChange,
) -> (Surface, Arc<AtomicBool>, Arc<AtomicBool>) {
    let target = resolve_room(&houses, ROOM).unwrap();
    let other = resolve_room(&houses, OTHER).unwrap();
    let enabled = Arc::new(AtomicBool::new(false));
    let changed = Arc::new(AtomicBool::new(false));
    let transport = ChangeDuringStart {
        inner: sim.lan(),
        host: target.coordinator.ip,
        other: other.player.ip,
        coordinator: target.coordinator.id.clone(),
        enabled: Arc::clone(&enabled),
        changed: Arc::clone(&changed),
        browses: AtomicUsize::new(0),
        boundary,
        change,
    };
    let survey: Survey = Box::new(move |_| Ok(houses.clone()));
    (
        Surface::new(
            Box::new(transport),
            survey,
            Policy::default(),
            Box::new(SystemClock),
        ),
        enabled,
        changed,
    )
}

fn playback_writes(sim: &SimHandle, from: usize) -> Vec<String> {
    sim.soap_log()[from..]
        .iter()
        .filter(|entry| {
            entry.room == ROOM
                && matches!(entry.action.as_str(), "SetAVTransportURI" | "Seek" | "Play")
        })
        .map(|entry| entry.action.clone())
        .collect()
}

#[test]
fn queue_play_retains_its_selection_and_audience_across_core_dispatch() {
    for generation in [1, 2] {
        for change in [
            StartChange::Queue,
            StartChange::TotalMatches,
            StartChange::Group,
            StartChange::Source,
        ] {
            let (sim, houses) = setup(generation);
            let target = resolve_room(&houses, ROOM).unwrap();
            let host = target.coordinator.ip;
            control::play_uri(&sim.lan(), &houses, &target.coordinator.id, RADIO, "").unwrap();
            let other = sim.player(OTHER).unwrap().ip;
            soap::set_volume(&sim.lan(), other, 90).unwrap();
            let (s, enabled, changed) =
                racing_surface(houses, &sim, StartBoundary::Dispatch, change);
            let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
            enabled.store(true, Ordering::SeqCst);
            let calls = sim.soap_log().len();
            let failure = s.queue_play(&agent(), &request(&view, 2)).unwrap_err();
            assert!(changed.load(Ordering::SeqCst), "S{generation} {change:?}");
            let (code, writes, source) = match change {
                StartChange::Queue | StartChange::TotalMatches => {
                    (ErrorCode::QueueChanged, vec![], RADIO)
                }
                StartChange::Group => (ErrorCode::NotCoordinator, vec![], RADIO),
                // The one source write belongs to the other controller; our
                // request must preserve it without its own source/seek/play.
                StartChange::Source => (
                    ErrorCode::NotCoordinator,
                    vec!["SetAVTransportURI"],
                    "test:owner-selected-source",
                ),
            };
            assert_eq!(failure.code, code, "S{generation} {change:?}: {failure:?}");
            assert_eq!(
                playback_writes(&sim, calls),
                writes,
                "S{generation} {change:?}"
            );
            assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, source);
            assert_eq!(soap::get_volume(&sim.lan(), other).unwrap(), 90);
        }
    }
}

#[test]
fn queue_play_stops_dependent_writes_when_its_retained_selection_or_audience_changes() {
    for generation in [1, 2] {
        for boundary in [StartBoundary::AfterSource, StartBoundary::AfterSeek] {
            for change in [
                StartChange::Queue,
                StartChange::TotalMatches,
                StartChange::Group,
            ] {
                let (sim, houses) = setup(generation);
                let (s, enabled, changed) = racing_surface(houses, &sim, boundary, change);
                let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
                enabled.store(true, Ordering::SeqCst);
                let calls = sim.soap_log().len();
                let failure = s.queue_play(&agent(), &request(&view, 2)).unwrap_err();
                assert!(changed.load(Ordering::SeqCst));
                assert_eq!(
                    failure.code,
                    ErrorCode::OutcomeUncertain,
                    "S{generation} {boundary:?} {change:?}: {failure:?}"
                );
                let expected = match boundary {
                    StartBoundary::AfterSource => vec!["SetAVTransportURI"],
                    StartBoundary::AfterSeek => vec!["SetAVTransportURI", "Seek"],
                    StartBoundary::Dispatch => unreachable!(),
                };
                assert_eq!(
                    playback_writes(&sim, calls),
                    expected,
                    "S{generation} {boundary:?} {change:?}"
                );
            }
        }
    }
}

#[test]
fn an_unpinned_position_does_not_adopt_a_different_occurrence_during_dispatch() {
    let (sim, houses) = setup(2);
    let (s, enabled, changed) =
        racing_surface(houses, &sim, StartBoundary::Dispatch, StartChange::Queue);
    enabled.store(true, Ordering::SeqCst);
    let calls = sim.soap_log().len();
    let failure = s
        .queue_play(
            &Client::Cli,
            &QueuePlayRequest {
                zone: ROOM.into(),
                position: 2,
                expected_uri: None,
                expected_revision: None,
            },
        )
        .unwrap_err();
    assert!(changed.load(Ordering::SeqCst));
    assert_eq!(failure.code, ErrorCode::NotReady);
    assert!(playback_writes(&sim, calls).is_empty());
}

#[test]
fn old_requests_can_still_select_without_either_optional_precondition() {
    let (sim, houses) = setup(1);
    let host = sim.player(ROOM).unwrap().ip;
    let s = surface(houses, sim.lan());
    let req: QueuePlayRequest = serde_json::from_value(serde_json::json!({
        "zone": ROOM, "position": 1,
    }))
    .unwrap();
    assert!(s.queue_play(&Client::Cli, &req).unwrap().changed);
    assert_eq!(soap::get_position_info(&sim.lan(), host).unwrap().track, 1);
}

#[test]
fn blank_revision_fails_before_any_speaker_read_or_write() {
    let (sim, houses) = setup(2);
    let s = surface(houses, sim.lan());
    let req = QueuePlayRequest {
        zone: ROOM.into(),
        position: 1,
        expected_uri: None,
        expected_revision: Some(" ".into()),
    };
    let calls = sim.soap_log().len();
    assert_eq!(
        s.queue_play(&Client::Cli, &req).unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(sim.soap_log().len(), calls);
}

#[test]
fn a_valid_revision_does_not_override_a_wrong_expected_uri() {
    let (sim, houses) = setup(2);
    let s = surface(houses, sim.lan());
    let view = s.queue(&Client::Cli, ROOM, 0, 100).unwrap();
    let mut req = request(&view, 1);
    req.expected_uri = Some("test:wrong-selection".into());
    let calls = sim.soap_log().len();
    assert_eq!(
        s.queue_play(&Client::Cli, &req).unwrap_err().code,
        ErrorCode::QueueChanged
    );
    reads_only(&sim, calls);
}
