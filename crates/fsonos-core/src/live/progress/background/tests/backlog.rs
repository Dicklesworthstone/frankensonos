//! Exercise the actual callback listener and event pump, not only read-worker
//! scheduling. Unknown SIDs below are synthetic traffic on localhost only.

use super::super::{MAX_READS, complete};
use super::{Fixture, WAIT, wait_for};
use crate::events::{Service, Want};
use crate::live::pump;
use crate::live::test_callbacks::queue_unrouted_event;
use fsonos_proto::control::{seek_position, set_volume};
use fsonos_proto::net::{CallbackEvent, EventSink};
use fsonos_sim::GenaEvent;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn listen(fixture: &mut Fixture, services: &[(usize, Service)], now: Instant) {
    let host = fixture.players[0].1;
    let local = fixture.engine.lan.local_address_toward(host).unwrap();
    let sink = EventSink::start(SocketAddr::new(local, 0)).unwrap();
    let wants: Vec<_> = services
        .iter()
        .map(|(index, service)| Want {
            player: fixture.players[*index].0.clone(),
            host: fixture.players[*index].1,
            service: *service,
        })
        .collect();
    let report = fixture.model.rec.subscriptions.sync(
        &*fixture.engine.lan,
        &wants,
        |service| sink.callback_url(service.tag()),
        now,
    );
    assert_eq!(report.subscribed, wants.len());
    assert!(report.failed.is_empty());
    fixture.model.sink = Some(crate::live::routes::Listeners::for_hosts(
        sink,
        fixture.players.iter().map(|(_, host)| *host),
    ));
    wait_for(|| {
        fixture
            .sim
            .gena_log()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.event,
                    GenaEvent::Delivered {
                        seq: 0,
                        status: 200,
                        ..
                    }
                )
            })
            .count()
            == wants.len()
    });
    while let Some(pushed) = fixture
        .engine
        .next_event(&mut fixture.model, Duration::ZERO)
    {
        fixture.engine.publish(&fixture.model, pushed);
    }
}

#[test]
fn continuous_callback_backlog_releases_finished_reads_for_the_fifth_room() {
    for generation in [1, 2] {
        let mut fixture = Fixture::new(generation, true);
        let services: Vec<_> = (0..5)
            .map(|index| (index, Service::RenderingControl))
            .collect();
        listen(&mut fixture, &services, Instant::now());
        let calls = fixture.sim.soap_log().len();
        for index in 0..MAX_READS {
            fixture.launch(index);
        }
        wait_for(|| fixture.transport.gate.entered.load(Ordering::Acquire) == MAX_READS);
        fixture.release();
        wait_for(|| {
            fixture
                .model
                .progress
                .reads
                .pending
                .iter()
                .all(|read| read.thread.is_finished())
        });
        let address = fixture.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        let deadline = Instant::now() + WAIT;
        let mut sequence = 320;
        loop {
            pump::turn(&fixture.engine, &mut fixture.model);
            if fixture.players.iter().all(|(player, _)| {
                fixture
                    .model
                    .playback
                    .of(player)
                    .and_then(|state| state.position_at(Instant::now()))
                    == Some(41)
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "finished reads retained all worker slots"
            );
            // Replace the pump's 256-event burst and two final receives.
            // The original empty-inbox gate can never recover in this stream.
            for _ in 0..258 {
                queue_unrouted_event(address, sequence);
                sequence += 1;
            }
        }
        assert!(
            fixture
                .model
                .sink
                .as_ref()
                .unwrap()
                .recv_event(Duration::ZERO)
                .unwrap()
                .is_some(),
            "recovery must finish before the continuously replenished inbox empties"
        );
        assert!(
            fixture.sim.soap_log()[calls..]
                .iter()
                .all(|call| call.action.starts_with("Get"))
        );
        fixture.engine.stop.store(true, Ordering::Release);
        fixture.engine.release(&mut fixture.model);
        fixture.finish();
    }
}

#[test]
fn a_finished_read_waits_for_an_adopted_prefix_after_the_raw_callbacks_drain() {
    fn retain_next(fixture: &mut Fixture) {
        let Some(CallbackEvent::Notify(notify)) = fixture
            .model
            .sink
            .as_ref()
            .unwrap()
            .recv_event(WAIT)
            .unwrap()
        else {
            panic!("expected a real simulator callback");
        };
        fixture
            .model
            .rec
            .subscriptions
            .enqueue_early_for_test(notify);
    }

    for generation in [1, 2] {
        let mut fixture = Fixture::new(generation, false);
        listen(
            &mut fixture,
            &[(0, Service::AvTransport), (1, Service::RenderingControl)],
            Instant::now(),
        );
        let player = fixture.players[0].0.clone();
        fixture.launch(0);
        fixture.release();
        wait_for(|| fixture.model.progress.reads.pending[0].thread.is_finished());
        let before = fixture.model.playback.of(&player).unwrap().clone();
        let address = fixture.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..4 {
            queue_unrouted_event(address, sequence);
        }
        complete(&fixture.engine, &mut fixture.model);
        assert!(fixture.model.progress.reads.contains(&player));
        for _ in 0..4 {
            let events = fixture
                .engine
                .next_event(&mut fixture.model, Duration::ZERO)
                .unwrap();
            fixture.engine.publish(&fixture.model, events);
        }
        // Model callbacks retained before SUBSCRIBE acknowledged its SID,
        // then made eligible during the final raw-prefix drain. The seek is
        // behind unrelated rendering callbacks in the adopted prefix.
        for volume in [29, 30] {
            set_volume(&*fixture.engine.lan, fixture.players[1].1, volume).unwrap();
            retain_next(&mut fixture);
        }
        seek_position(&*fixture.engine.lan, fixture.players[0].1, 17).unwrap();
        retain_next(&mut fixture);
        let calls = fixture.sim.soap_log().len();
        for _ in 0..2 {
            complete(&fixture.engine, &mut fixture.model);
            assert_eq!(fixture.model.playback.of(&player), Some(&before));
            assert!(fixture.model.progress.reads.contains(&player));
            let events = fixture
                .engine
                .next_event(&mut fixture.model, Duration::ZERO)
                .unwrap();
            fixture.engine.publish(&fixture.model, events);
        }
        complete(&fixture.engine, &mut fixture.model);
        assert_eq!(fixture.model.playback.of(&player), Some(&before));
        assert!(fixture.model.progress.reads.contains(&player));
        wait_for(|| {
            pump::turn(&fixture.engine, &mut fixture.model);
            fixture
                .model
                .playback
                .of(&player)
                .unwrap()
                .position_at(Instant::now())
                == Some(17)
        });
        assert!(
            fixture.sim.soap_log()[calls..]
                .iter()
                .all(|call| call.action.starts_with("Get"))
        );
        fixture.engine.stop.store(true, Ordering::Release);
        fixture.engine.release(&mut fixture.model);
        fixture.finish();
    }
}

#[test]
fn a_finished_sample_cannot_overtake_a_seek_behind_the_callback_burst() {
    for generation in [1, 2] {
        let mut fixture = Fixture::new(generation, false);
        listen(&mut fixture, &[(0, Service::AvTransport)], Instant::now());
        let player = fixture.players[0].0.clone();
        fixture.launch(0);
        fixture.release();
        wait_for(|| fixture.model.progress.reads.pending[0].thread.is_finished());
        let before = fixture.model.playback.of(&player).unwrap().clone();
        let address = fixture.model.sink.as_ref().unwrap().local_addr();
        // Exceed the pump's initial 256-event budget and its blocking receive.
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        seek_position(&*fixture.engine.lan, fixture.players[0].1, 17).unwrap();
        wait_for(|| {
            fixture.sim.gena_log().iter().any(|entry| {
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
        pump::turn(&fixture.engine, &mut fixture.model);
        assert_eq!(fixture.model.playback.of(&player), Some(&before));
        assert!(fixture.model.progress.reads.contains(&player));
        let calls = fixture.sim.soap_log().len();
        wait_for(|| {
            pump::turn(&fixture.engine, &mut fixture.model);
            fixture
                .model
                .playback
                .of(&player)
                .unwrap()
                .position_at(Instant::now())
                == Some(17)
        });
        assert!(
            fixture.sim.soap_log()[calls..]
                .iter()
                .all(|call| call.action.starts_with("Get")),
            "catching up with events must not replay a seek or change playback"
        );
        fixture.finish();
    }
}

#[test]
fn live_notifications_and_due_renewals_continue_beside_a_blocked_read() {
    for generation in [1, 2] {
        let mut fixture = Fixture::new(generation, false);
        // Only the client's renewal deadline is old; the simulator's actual
        // lease remains live. No wall-clock sleep through a lease is needed.
        let due = Instant::now()
            .checked_sub(Duration::from_secs(1000))
            .unwrap();
        listen(
            &mut fixture,
            &[(0, Service::AvTransport), (1, Service::RenderingControl)],
            due,
        );
        fixture.launch(0);
        wait_for(|| fixture.transport.gate.entered.load(Ordering::Acquire) == 1);
        set_volume(&*fixture.engine.lan, fixture.players[1].1, 29).unwrap();
        wait_for(|| {
            fixture.sim.gena_log().iter().any(|entry| {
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
        let started = Instant::now();
        pump::turn(&fixture.engine, &mut fixture.model);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            fixture
                .model
                .playback
                .of(&fixture.players[1].0)
                .unwrap()
                .volume,
            Some(29)
        );
        assert!(fixture.model.progress.reads.contains(&fixture.players[0].0));
        assert!(!fixture.transport.gate.released.load(Ordering::Acquire));
        // Lease I/O now completes outside the turn; wait for both renewals
        // while proving that the unrelated slow read remains outstanding.
        wait_for(|| {
            pump::turn(&fixture.engine, &mut fixture.model);
            fixture
                .sim
                .gena_log()
                .iter()
                .filter(|entry| matches!(entry.event, GenaEvent::Renewed { .. }))
                .count()
                == 2
        });
        assert!(fixture.model.progress.reads.contains(&fixture.players[0].0));
        assert!(!fixture.transport.gate.released.load(Ordering::Acquire));
        fixture.finish();
    }
}

#[test]
fn continuous_callback_backlog_releases_renewal_slots_for_the_fifth_room() {
    for generation in [1, 2] {
        let mut fixture = Fixture::new(generation, false);
        let due = Instant::now()
            .checked_sub(Duration::from_secs(1000))
            .unwrap();
        let services: Vec<_> = (0..5)
            .map(|index| (index, Service::RenderingControl))
            .collect();
        listen(&mut fixture, &services, due);
        fixture.engine.renew(&mut fixture.model, Instant::now());
        wait_for(|| {
            fixture
                .sim
                .gena_log()
                .iter()
                .filter(|entry| matches!(entry.event, GenaEvent::Renewed { .. }))
                .count()
                == 4
        });
        let address = fixture.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        let deadline = Instant::now() + WAIT;
        let mut sequence = 320;
        loop {
            pump::turn(&fixture.engine, &mut fixture.model);
            if fixture
                .model
                .rec
                .subscriptions
                .next_due()
                .is_some_and(|next| next > Instant::now())
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "callback backlog stalled lease completion"
            );
            // Every turn consumes 256 burst events plus two final receives.
            // Replenish exactly that amount so intake stays nonempty without
            // overflowing the callback queue or depending on producer timing.
            for _ in 0..258 {
                queue_unrouted_event(address, sequence);
                sequence += 1;
            }
        }
        assert_eq!(
            fixture
                .sim
                .gena_log()
                .iter()
                .filter(|entry| matches!(entry.event, GenaEvent::Renewed { .. }))
                .count(),
            5
        );
        assert!(
            fixture
                .model
                .sink
                .as_ref()
                .unwrap()
                .recv_event(Duration::ZERO)
                .unwrap()
                .is_some(),
            "renewals completed without ever draining callback intake"
        );
        fixture.engine.release(&mut fixture.model);
        fixture.finish();
    }
}
