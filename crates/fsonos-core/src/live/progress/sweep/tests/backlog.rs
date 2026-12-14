use super::*;
use crate::live::test_callbacks::queue_unrouted_event;

#[test]
fn a_completed_sweep_preserves_a_rendering_event_behind_the_callback_burst() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, 0, false);
        let (player, host) = f.players[0].clone();
        let sink = f.model.sink.as_ref().unwrap();
        let report = f.model.rec.subscriptions.sync(
            &*f.engine.lan,
            &[Want {
                player: player.clone(),
                host,
                service: Service::RenderingControl,
            }],
            |service| sink.callback_url(service.tag()),
            Instant::now(),
        );
        assert_eq!(report.subscribed, 1);
        let events = f.engine.next_event(&mut f.model, WAIT).unwrap();
        f.engine.publish(&f.model, events);
        assert_eq!(f.state(0).unwrap().volume, Some(37));
        f.only_first();
        assert!(start_next(&f.engine, &mut f.model));
        wait_for(|| f.model.progress.sweep.pending[0].thread.is_finished());
        let address = f.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        set_volume(&*f.engine.lan, host, 59).unwrap();
        wait_for(|| {
            f.sim.gena_log().iter().any(|entry| {
                matches!(
                    entry.event,
                    GenaEvent::Delivered {
                        seq: 1,
                        status: 200,
                        ..
                    }
                )
            })
        });
        pump::turn(&f.engine, &mut f.model);
        assert!(f.model.progress.sweep.contains(&player));
        assert_eq!(f.state(0).unwrap().volume, Some(37));
        assert!(f.state(0).unwrap().position_at(Instant::now()).is_none());
        wait_for(|| {
            pump::turn(&f.engine, &mut f.model);
            f.idle()
        });
        let state = f.state(0).unwrap();
        assert_eq!(state.volume, Some(59));
        assert_eq!(state.position_at(Instant::now()), Some(41));
        assert_eq!(state.group_volume, Some(37));
        assert_eq!(state.play_mode.as_deref(), Some("NORMAL"));
        f.finish();
    }
}

#[test]
fn continuous_callback_backlog_finishes_every_rooms_survey() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, 4, false);
        let before = f.sim.soap_log().len();
        f.begin();
        for _ in 0..4 {
            assert!(start_next(&f.engine, &mut f.model));
        }
        wait_for(|| f.transport.gate.entered.load(Ordering::Acquire) == 4);
        f.release();
        wait_for(|| {
            f.model
                .progress
                .sweep
                .pending
                .iter()
                .all(|read| read.thread.is_finished())
        });
        let address = f.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        let deadline = Instant::now() + WAIT;
        let mut sequence = 320;
        loop {
            pump::turn(&f.engine, &mut f.model);
            if f.idle() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "completed survey workers did not progress"
            );
            for _ in 0..258 {
                queue_unrouted_event(address, sequence);
                sequence += 1;
            }
        }
        for index in 0..5 {
            let state = f.state(index).unwrap();
            assert_eq!(state.volume, Some(37));
            assert_eq!(state.mute, Some(true));
            assert_eq!(state.position_at(Instant::now()), Some(41));
            assert_eq!(state.group_volume, Some(37));
            assert_eq!(state.play_mode.as_deref(), Some("NORMAL"));
        }
        assert!(
            f.model
                .sink
                .as_ref()
                .unwrap()
                .recv_event(Duration::ZERO)
                .unwrap()
                .is_some()
        );
        assert!(
            f.sim.soap_log()[before..]
                .iter()
                .all(|call| call.action.starts_with("Get"))
        );
        f.finish();
    }
}
