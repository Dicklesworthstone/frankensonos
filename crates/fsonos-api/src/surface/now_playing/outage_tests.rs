//! A failed whole-house survey keeps the rooms addressable for direct reads.

use super::*;
use crate::surface::testing::surface;
use fsonos_core::live::{DiscoveryError, Live, LiveConfig};
use fsonos_proto::control as soap;
use fsonos_proto::net::Lan;
use fsonos_sim::{SimHousehold, SimModel, SimPlayerSpec};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn a_whole_house_outage_requires_new_answers_for_zones_tracks_and_levels() {
    for generation in [1, 2] {
        let builder = SimHousehold::builder();
        let room = "Radio Room";
        let sim = if generation == 1 {
            builder.s1([SimPlayerSpec::new(room, SimModel::Play5Gen1)])
        } else {
            builder.s2([SimPlayerSpec::new(room, SimModel::One)])
        }
        .spawn()
        .unwrap();
        let player = sim.player(room).unwrap();
        let host = player.ip;
        let id = fsonos_types::PlayerId(player.uuid.clone());
        let lan = Arc::new(
            Lan::start()
                .unwrap()
                .with_routes(sim.players().iter().map(|p| (p.ip, p.addr)).collect())
                .with_ssdp_target(sim.ssdp_addr()),
        );
        soap::set_av_transport_uri(&*lan, host, "http://example.invalid/old.mp3", "").unwrap();
        soap::play(&*lan, host).unwrap();
        let live = Arc::new(Live::start(lan, LiveConfig::new(vec![host])));
        assert!(live.wait_ready(Duration::from_secs(15)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !live.current_player(&id).is_some_and(|state| {
            state.transport == Some(TransportState::Playing)
                && state.track_uri.as_deref() == Some("http://example.invalid/old.mp3")
        }) {
            assert!(Instant::now() < deadline, "initial playback did not arrive");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (answering, calls) = surface(
            "<CurrentTransportState>PAUSED_PLAYBACK</CurrentTransportState>\
             <TrackURI>test:new-selection</TrackURI>\
             <CurrentVolume>7</CurrentVolume><CurrentMute>1</CurrentMute>",
            Vec::new(),
        );
        let answering = answering.with_live(&live);
        let before = answering.now_playing(&Client::Cli).unwrap();
        assert_eq!(before.groups[0].zone.transport_state, "playing");
        assert_eq!(
            before.groups[0].track.as_ref().unwrap().uri,
            "http://example.invalid/old.mp3"
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "healthy state stays push-driven"
        );

        sim.set_offline(room, true).unwrap();
        match live.discover(Duration::from_secs(20)) {
            Ok(scan) => assert!(scan.households.is_empty()),
            Err(DiscoveryError::Survey(_)) => {}
            Err(error) => panic!("scan did not complete: {error}"),
        }

        let state = answering.zone_state(&Client::Cli, room).unwrap();
        assert_eq!(state.transport_state, "paused");
        assert_eq!(state.track.unwrap().uri, "test:new-selection");
        assert_eq!((state.volume, state.mute), (Some(7), Some(true)));
        assert_eq!(
            answering.zones(&Client::Cli).unwrap()[0].transport_state,
            "paused"
        );
        let report = answering.now_playing(&Client::Cli).unwrap();
        assert_eq!(report.groups[0].zone.transport_state, "paused");
        assert_eq!(
            report.groups[0].track.as_ref().unwrap().uri,
            "test:new-selection"
        );

        let (unreachable, _) = surface("", Vec::new());
        let unreachable = unreachable.with_live(&live);
        assert!(unreachable.zone_state(&Client::Cli, room).is_err());
        assert_eq!(
            unreachable.zones(&Client::Cli).unwrap()[0].transport_state,
            "unknown"
        );
        let report = unreachable.now_playing(&Client::Cli).unwrap();
        let group = &report.groups[0];
        assert_eq!(group.zone.transport_state, "unknown");
        assert!(group.transport_error.is_some());
        assert!(group.track.is_none() && group.track_error.is_some());
    }
}
