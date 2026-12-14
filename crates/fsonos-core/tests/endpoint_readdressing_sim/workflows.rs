//! Captures and their dependent workflows keep a verified DHCP repair instead
//! of replacing it with the same player's lagging topology Location.

use super::*;
use fsonos_core::actions;
use fsonos_core::announce::{
    AnnouncementCallbacks, AnnouncementCheckpoint, AnnouncementControl, AnnouncementRecovery,
    Announcer, Clip, Ending, HouseholdAnnouncement,
};
use fsonos_core::policy::Client;
use fsonos_core::scenes::{self, ApplyOptions, SonosPlaylistReference};
use fsonos_core::snapshot::{self, SnapshotSource};
use fsonos_core::store::{Action, MemStore};
use fsonos_proto::content::{QUEUE, browse_snapshot};
use fsonos_proto::play_mode::{get_play_mode, set_play_mode};
use fsonos_types::{HouseholdId, PlayMode};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct LaggingLocation {
    lan: SimLan,
    player: PlayerId,
    host: IpAddr,
    old: IpAddr,
    bad_identity: bool,
    descriptions: AtomicUsize,
}

impl LaggingLocation {
    fn new(f: &Fixture) -> Self {
        Self {
            lan: f.sim.lan(),
            player: f.target.clone(),
            host: f.host,
            old: f.original_host,
            bad_identity: false,
            descriptions: AtomicUsize::new(0),
        }
    }
}

impl Transport for LaggingLocation {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let response = self.lan.soap_post(host, path, action, body)?;
        if host != self.host || !action.ends_with("#GetZoneGroupState\"") {
            return Ok(response);
        }
        let values = parse_response(&response, "GetZoneGroupState")?;
        let document = set_member_attribute(
            values.require("ZoneGroupState")?,
            &self.player,
            "Location",
            &description_url(self.old),
        );
        Ok(topology_reply(&document))
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        let mut response = self.lan.http_get(url)?;
        if url == description_url(self.host) {
            self.descriptions.fetch_add(1, Ordering::Relaxed);
            if self.bad_identity {
                response = response.replace(
                    &format!("uuid:{}", self.player.0),
                    "uuid:RINCON_DIFFERENT_SYNTHETIC_PLAYER",
                );
            }
        }
        Ok(response)
    }
}

fn houses(f: &Fixture) -> Vec<HouseholdState> {
    let mut houses = f.repaired();
    houses[0].id = Some(HouseholdId(
        f.sim.player("Target").unwrap().household.clone(),
    ));
    houses
}

#[test]
fn scene_and_snapshot_capture_keep_the_verified_address_and_restore_playback() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let t = LaggingLocation::new(&f);
        let houses = houses(&f);
        let marker = f.sim.soap_log().len();
        let before = snapshot::capture(&t, &houses, &f.target, 100).unwrap();
        assert_eq!(before.members, [f.target.clone()]);
        assert!(matches!(&before.source, SnapshotSource::Uri { uri, .. } if uri == ORIGINAL));
        let scene = scenes::capture(&t, &houses, "Before DHCP settled", &[], 100).unwrap();
        assert_eq!(scene.groups.len(), 2);
        assert_eq!(scene.volumes.get("Target"), Some(&31));
        assert!(writes(&f.sim, marker).is_empty(), "capture is read-only");

        control::play_uri(&t, &houses, &f.target, WANTED, "").unwrap();
        control::set_volume(&t, &houses, &f.target, 9).unwrap();
        let restored = snapshot::restore(&t, &houses, &before).unwrap();
        assert!(restored.skipped.is_empty(), "S{generation}: {restored:?}");
        let after = snapshot::capture(&t, &houses, &f.target, 101).unwrap();
        assert_eq!(before.source, after.source);
        assert_eq!(before.levels, after.levels);
        assert_eq!(before.transport_state, after.transport_state);
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.peer).unwrap().uri,
            ORIGINAL
        );
        assert!(t.descriptions.load(Ordering::Relaxed) > 0);
    }
}

#[test]
fn scene_grouping_and_native_playlist_readiness_use_the_repaired_endpoint() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let t = LaggingLocation::new(&f);
        let houses = houses(&f);
        let playlist = SonosPlaylistReference::capture(&t, &houses, &f.target, "SQ:7").unwrap();
        assert_eq!(playlist.id, "SQ:7");
        let mut scene = scenes::capture(&t, &houses, "Join the music", &[], 100).unwrap();
        scene.groups.retain(|group| group.coordinator == "Target");
        scene.groups[0].members = vec!["Peer".into()];
        scene.volumes.insert("Target".into(), 18);
        scene.volumes.insert("Peer".into(), 22);
        let snapshots = scenes::zones(&scene, &houses)
            .iter()
            .map(|coordinator| snapshot::capture(&t, &houses, coordinator, 100).unwrap())
            .collect::<Vec<_>>();
        let plan = scenes::plan_apply(&scene, &houses, &snapshots).unwrap();
        let report = scenes::apply(&t, &houses, &plan, &ApplyOptions::default());
        assert!(report.is_complete(), "S{generation}: {report:?}");
        let mut current = HouseholdState::default();
        current.apply_topology(&parse_zone_group_state(&document(&f.sim.lan(), f.host)).unwrap());
        assert_eq!(current.coordinator_of(&f.peer_id), Some(&f.target));
        assert_eq!(soap::get_volume(&f.sim.lan(), f.host).unwrap(), 18);
        assert_eq!(soap::get_volume(&f.sim.lan(), f.peer).unwrap(), 22);
    }
}

#[test]
fn queue_replacement_keeps_a_complete_undo_across_lagging_location_reads() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let t = LaggingLocation::new(&f);
        let houses = houses(&f);
        let lan = f.sim.lan();
        soap::play_from_queue(&lan, f.host, &f.target).unwrap();
        soap::seek_track(&lan, f.host, 2).unwrap();
        soap::seek_position(&lan, f.host, 17).unwrap();
        set_play_mode(&lan, f.host, PlayMode::RepeatAll).unwrap();
        soap::play(&lan, f.host).unwrap();
        soap::pause(&lan, f.host).unwrap();
        let pending = actions::capture_queue_undo(&t, &houses, &f.target, 100).unwrap();
        let receipt = control::play_spotify_tracks_with_receipt(
            &t,
            &houses,
            &f.target,
            &[("spotify:track:0000000000000000000001", "Replacement")],
        )
        .unwrap();
        let undo = actions::finish_queue_replacement(&t, &houses, pending, &receipt, 101).unwrap();
        let mut store = MemStore::default();
        actions::record(
            &mut store,
            &Action {
                at: 101,
                client: Client::Cli.key().into(),
                surface: "test".into(),
                intent: "replace queue after DHCP repair".into(),
                decision: "allow".into(),
                result: "confirmed replacement".into(),
                before_state: actions::with_queue_undo(None, &[undo]),
                undo_of: None,
            },
        )
        .unwrap();
        let restored = actions::undo_last_vetted(
            &t,
            &houses,
            &mut store,
            None,
            &Client::Cli,
            "test",
            102,
            false,
            &|operation| Ok(operation.clone()),
        )
        .unwrap()
        .unwrap();
        assert!(restored.failures.is_empty(), "S{generation}: {restored:?}");
        assert!(
            restored
                .zones
                .iter()
                .all(|(_, report)| report.skipped.is_empty())
        );
        let actual = browse_snapshot(&lan, f.host, QUEUE).unwrap();
        let uris = actual
            .objects
            .iter()
            .map(|item| item.res.as_ref().unwrap().uri.as_str())
            .collect::<Vec<_>>();
        assert_eq!(uris, TRACKS);
        let position = soap::get_position_info(&lan, f.host).unwrap();
        assert_eq!((position.track, position.position_secs), (2, Some(17)));
        assert_eq!(get_play_mode(&lan, f.host).unwrap(), PlayMode::RepeatAll);
        assert_eq!(
            soap::get_transport_info(&lan, f.host).unwrap().state,
            TransportState::Paused
        );
    }
}

#[derive(Default)]
struct Journal(Mutex<Option<(AnnouncementRecovery, bool, bool)>>);

impl AnnouncementCheckpoint for Journal {
    fn save(&self, record: &AnnouncementRecovery) -> Result<(), CoreError> {
        assert!(record.valid());
        let mut saved = self.0.lock().unwrap();
        assert!(
            saved
                .as_ref()
                .is_none_or(|(_, claimed, completed)| !claimed && !completed)
        );
        // Exercise the durable wire representation at every checkpoint.
        let bytes = serde_json::to_vec(record).unwrap();
        *saved = Some((serde_json::from_slice(&bytes).unwrap(), false, false));
        Ok(())
    }

    fn claim(&self, record: &AnnouncementRecovery) -> Result<bool, CoreError> {
        let mut saved = self.0.lock().unwrap();
        let Some((current, claimed, completed)) = saved.as_mut() else {
            return Ok(false);
        };
        if current != record || *claimed || *completed {
            return Ok(false);
        }
        *claimed = true;
        Ok(true)
    }

    fn complete(
        &self,
        record: &AnnouncementRecovery,
        _: &HouseholdAnnouncement,
    ) -> Result<(), CoreError> {
        let mut saved = self.0.lock().unwrap();
        let (current, claimed, completed) = saved.as_mut().unwrap();
        assert_eq!(current, record);
        assert!(*claimed && !*completed);
        *completed = true;
        Ok(())
    }

    fn current(&self, record: &AnnouncementRecovery) -> bool {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(current, _, completed)| current == record && !completed)
    }
}

fn with_clock<R>(f: &Fixture, work: impl FnOnce() -> R) -> R {
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let finished = AtomicBool::new(false);
    let clock = f.sim.clock();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                clock.advance(Duration::from_millis(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let _stop = Stop(&finished);
        work()
    })
}

#[test]
fn durable_announcement_restores_its_source_and_levels_after_dhcp_repair() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let t = LaggingLocation::new(&f);
        let houses = houses(&f);
        let targets = [fsonos_core::resolve_room(&houses, "Target").unwrap()];
        let journal = Journal::default();
        let clip = Clip {
            url: "http://192.0.2.250:3400/media/verified.wav".into(),
            title: "Verified announcement".into(),
            duration: Duration::from_secs(1),
        };
        let callbacks = AnnouncementCallbacks {
            clip_url: None,
            authorize: &|| Ok(()),
            cap: &|_| 100,
            restore_cap: None,
            completed: &|_, _| {},
        };
        let control = AnnouncementControl::default();
        let report = with_clock(&f, || {
            Announcer::with_timing(Duration::from_millis(5), Duration::from_secs(2))
                .announce_controlled_with_checkpoint(
                    &t, &targets, &clip, 12, None, &callbacks, &control, &journal,
                )
        })
        .unwrap();
        assert_eq!(report.households.len(), 1);
        let household = &report.households[0];
        assert_eq!(
            household.outcome,
            Ok(Ending::Finished),
            "S{generation}: {report:?}"
        );
        assert!(
            household.restore_failed.is_empty(),
            "S{generation}: {report:?}"
        );
        assert!(journal.0.lock().unwrap().as_ref().unwrap().2);
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
            ORIGINAL
        );
        assert_eq!(soap::get_volume(&f.sim.lan(), f.host).unwrap(), 31);
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.peer).unwrap().uri,
            ORIGINAL
        );
    }
}

#[test]
fn a_different_endpoint_identity_cannot_supply_a_snapshot_or_scene_source() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let mut t = LaggingLocation::new(&f);
        t.bad_identity = true;
        let houses = houses(&f);
        let marker = f.sim.soap_log().len();
        assert!(snapshot::capture(&t, &houses, &f.target, 100).is_err());
        assert!(SonosPlaylistReference::capture(&t, &houses, &f.target, "SQ:7").is_err());
        assert!(actions::capture_queue_undo(&t, &houses, &f.target, 100).is_err());
        assert!(writes(&f.sim, marker).is_empty());
        assert_eq!(
            soap::get_media_info(&f.sim.lan(), f.host).unwrap().uri,
            ORIGINAL
        );
    }
}
