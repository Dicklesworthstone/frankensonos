//! A member's mute can change its coordinator's group mute without changing
//! that coordinator's own room controls. That delta must wake live consumers.

use fsonos_core::live::{Live, LiveConfig, LiveEvent};
use fsonos_core::playback::Changes;
use fsonos_proto::control::{join_group, set_mute};
use fsonos_proto::net::Lan;
use fsonos_sim::{SimHousehold, SimModel, SimPlayerSpec};
use fsonos_types::PlayerId;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "mute state did not converge");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn group_change(events: &Receiver<LiveEvent>, player: &PlayerId, mute: bool) -> Changes {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(LiveEvent::Playback {
                player: changed,
                changes,
            }) if changed == *player && changes.group_mute == Some(mute) => {
                return changes;
            }
            Ok(_) => assert!(Instant::now() < deadline, "group mute was not published"),
            Err(error) => panic!("group mute was not published: {error}"),
        }
    }
}

#[test]
fn group_mute_only_gena_changes_wake_live_subscribers_on_s1_and_s2() {
    for generation in [1, 2] {
        let hardware = if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        };
        let rooms = ["Leader", "Member"].map(|name| SimPlayerSpec::new(name, hardware));
        let builder = SimHousehold::builder();
        let sim = if generation == 1 {
            builder.s1(rooms)
        } else {
            builder.s2(rooms)
        }
        .spawn()
        .unwrap();
        let leader = sim.player("Leader").unwrap();
        let player = PlayerId(leader.uuid.clone());
        let leader_host = leader.ip;
        let member_host = sim.player("Member").unwrap().ip;
        let lan = Arc::new(
            Lan::start()
                .unwrap()
                .with_routes(sim.players().iter().map(|p| (p.ip, p.addr)).collect())
                .with_ssdp_target(sim.ssdp_addr()),
        );
        join_group(&*lan, member_host, &player).unwrap();
        let live = Live::start(Arc::clone(&lan), LiveConfig::new(vec![leader_host]));
        assert!(live.wait_ready(Duration::from_secs(10)));
        wait_for(|| {
            live.player(&player)
                .is_some_and(|state| state.group_mute == Some(false) && state.mute == Some(false))
        });
        set_mute(&*lan, leader_host, true).unwrap();
        wait_for(|| {
            live.player(&player)
                .is_some_and(|state| state.group_mute == Some(false) && state.mute == Some(true))
        });
        let before = live.player(&player).unwrap();
        let events = live.subscribe();
        for mute in [true, false] {
            set_mute(&*lan, member_host, mute).unwrap();
            let changes = group_change(&events, &player, mute);
            assert_eq!(
                changes,
                Changes {
                    group_mute: Some(mute),
                    ..Changes::default()
                }
            );
            let current = live.player(&player).unwrap();
            assert_eq!(current.group_mute, Some(mute));
            assert_eq!(current.mute, Some(true));
            assert_eq!(current.volume, before.volume);
            assert_eq!(current.group_volume, before.group_volume);
            assert_eq!(current.transport, before.transport);
            assert_eq!(current.track_uri, before.track_uri);
            assert_eq!(current.media_uri, before.media_uri);
        }
        live.stop();
        sim.shutdown();
    }
}
