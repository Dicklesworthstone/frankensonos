//! Group mute recovers independently, at the existing survey cadence.

use super::*;
use std::sync::mpsc::sync_channel;

#[test]
fn eventless_sweeps_recover_group_mute_and_unmute_on_both_generations() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, 0, false);
        f.model.sink = None;
        let (player, host) = f.players[0].clone();
        f.only_first();
        f.drive();
        assert_eq!(f.state(0).unwrap().group_mute, Some(true));
        let (send, receive) = sync_channel(16);
        f.engine
            .subscribers
            .lock()
            .unwrap()
            .push(crate::live::delivery::Pending::new(send));
        for mute in [false, true] {
            set_mute(&f.sim.lan(), host, mute).unwrap();
            let before = f.sim.soap_log().len();
            f.only_first();
            f.drive();
            let state = f.state(0).unwrap();
            assert_eq!(state.group_mute, Some(mute));
            assert_eq!(state.group_volume, Some(37));
            assert_eq!(state.position_at(Instant::now()), Some(41));
            assert!(receive.try_iter().any(|event| {
                matches!(event, LiveEvent::Playback { player: changed, changes }
                if changed == player && changes == Changes {
                    group_mute: Some(mute),
                    ..Changes::default()
                })
            }));
            let log = f.sim.soap_log();
            assert_eq!(log.len() - before, 11);
            assert!(
                log[before..]
                    .iter()
                    .all(|call| call.action.starts_with("Get"))
            );
            let calls = f.transport.calls.load(Ordering::Relaxed);
            for _ in 0..20 {
                super::super::super::recover(&f.engine, &mut f.model);
            }
            assert_eq!(f.transport.calls.load(Ordering::Relaxed), calls);
        }
        assert!(f.sim.gena_log().is_empty());
        f.finish();
    }
}

#[test]
fn eventless_crossfade_recovery_uses_the_existing_coordinator_survey() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, 0, false);
        f.model.sink = None;
        let (player, host) = f.players[0].clone();
        f.only_first();
        f.drive();
        assert_eq!(f.state(0).unwrap().crossfade, Some(false));
        let (send, receive) = sync_channel(16);
        f.engine
            .subscribers
            .lock()
            .unwrap()
            .push(crate::live::delivery::Pending::new(send));
        for enabled in [true, false] {
            fsonos_proto::control::set_crossfade_mode(&f.sim.lan(), host, enabled).unwrap();
            let before = f.sim.soap_log().len();
            f.only_first();
            f.drive();
            let state = f.state(0).unwrap();
            assert_eq!(state.crossfade, Some(enabled));
            assert_eq!(state.play_mode.as_deref(), Some("NORMAL"));
            assert_eq!(state.position_at(Instant::now()), Some(41));
            assert!(receive.try_iter().any(|event| {
                matches!(event, LiveEvent::Playback { player: changed, changes }
                if changed == player && changes == Changes {
                    crossfade: Some(enabled), ..Changes::default()
                })
            }));
            let log = f.sim.soap_log();
            assert_eq!(
                log[before..]
                    .iter()
                    .filter(|call| call.action == "GetCrossfadeMode")
                    .count(),
                1
            );
            assert!(
                log[before..]
                    .iter()
                    .all(|call| call.action.starts_with("Get"))
            );
            let calls = f.transport.calls.load(Ordering::Relaxed);
            for _ in 0..20 {
                super::super::super::recover(&f.engine, &mut f.model);
            }
            assert_eq!(f.transport.calls.load(Ordering::Relaxed), calls);
        }
        assert!(f.sim.gena_log().is_empty());
        f.finish();
    }
}

struct FailedGroupRead {
    inner: Arc<dyn Transport + Send + Sync>,
    action: &'static str,
}

impl Transport for FailedGroupRead {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if action.trim_matches('"').rsplit('#').next() == Some(self.action) {
            return Err(ProtoError::SoapFault {
                code: 401,
                reason: "test optional group read unavailable".into(),
            });
        }
        self.inner.soap_post(host, path, action, body)
    }
}

#[test]
fn optional_group_controls_fail_independently_and_recover_on_the_next_survey() {
    for failed in ["GetGroupVolume", "GetGroupMute", "GetCrossfadeMode"] {
        let mut f = Fixture::new(2, 0, false);
        let player = f.players[0].0.clone();
        f.model.playback.apply_group_volume(&player, 11);
        f.model.playback.apply_group_mute(&player, false);
        f.model.playback.apply_crossfade(&player, true);
        let healthy = Arc::clone(&f.engine.transport);
        f.engine.transport = Arc::new(FailedGroupRead {
            inner: Arc::clone(&healthy),
            action: failed,
        });
        f.only_first();
        f.drive();
        let state = f.state(0).unwrap();
        assert_eq!(
            state.group_volume,
            Some(if failed == "GetGroupVolume" { 11 } else { 37 })
        );
        assert_eq!(state.group_mute, Some(failed != "GetGroupMute"));
        assert_eq!(state.crossfade, Some(failed == "GetCrossfadeMode"));
        assert_eq!(state.volume, Some(37));
        assert_eq!(state.mute, Some(true));
        assert_eq!(state.position_at(Instant::now()), Some(41));
        assert_eq!(state.play_mode.as_deref(), Some("NORMAL"));
        f.engine.transport = healthy;
        f.only_first();
        f.drive();
        let state = f.state(0).unwrap();
        assert_eq!(state.group_volume, Some(37));
        assert_eq!(state.group_mute, Some(true));
        assert_eq!(state.crossfade, Some(false));
        f.finish();
    }
}
