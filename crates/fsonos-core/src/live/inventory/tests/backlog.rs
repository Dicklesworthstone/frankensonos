use super::*;
use crate::live::test_callbacks::queue_unrouted_event;

#[test]
fn continuous_callback_backlog_does_not_retain_a_completed_inventory() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, Stage::Discovery, false);
        let before = f.model.surveyed_at;
        let mut surveys = Surveys::default();
        f.start(&mut surveys);
        let started = surveys.pending.as_ref().unwrap().started;
        f.release();
        wait_for(|| surveys.pending.as_ref().unwrap().thread.is_finished());
        let address = f.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        surveys.complete(&f.engine, &mut f.model);
        assert!(surveys.busy());
        assert_eq!(f.model.surveyed_at, before);
        let deadline = Instant::now() + WAIT;
        let mut sequence = 320;
        loop {
            pump::turn(&f.engine, &mut f.model);
            surveys.complete(&f.engine, &mut f.model);
            if !surveys.busy() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "completed inventory waited for an empty inbox"
            );
            // Keep the queue nonempty after both the bounded pump and the
            // inventory completion's one additional receive.
            for _ in 0..259 {
                queue_unrouted_event(address, sequence);
                sequence += 1;
            }
        }
        assert_eq!(f.model.surveyed_at, Some(started));
        assert_eq!(f.engine.snapshot.lock().unwrap().surveyed_at, Some(started));
        assert_eq!(f.model.rec.households[0].groups.len(), 2);
        assert!(
            f.model
                .sink
                .as_ref()
                .unwrap()
                .recv_event(Duration::ZERO)
                .unwrap()
                .is_some()
        );
        f.finish(surveys);
    }
}

#[test]
fn a_completed_inventory_cannot_overtake_topology_behind_the_callback_burst() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, Stage::Topology, false);
        let before = f.model.surveyed_at;
        let mut surveys = Surveys::default();
        f.start(&mut surveys);
        f.release();
        wait_for(|| surveys.pending.as_ref().unwrap().thread.is_finished());
        let address = f.model.sink.as_ref().unwrap().local_addr();
        for sequence in 0..320 {
            queue_unrouted_event(address, sequence);
        }
        let leader = f.sim.player("A").unwrap().uuid.clone();
        let member = f.sim.player("B").unwrap().ip;
        set_av_transport_uri(&f.sim.lan(), member, &format!("x-rincon:{leader}"), "").unwrap();
        wait_for(|| {
            f.sim.gena_log().iter().any(|entry| {
                entry.service == "ZoneGroupTopology"
                    && matches!(
                        entry.event,
                        GenaEvent::Delivered {
                            seq: 1,
                            status: 200,
                            ..
                        }
                    )
            })
        });
        surveys.complete(&f.engine, &mut f.model);
        pump::turn(&f.engine, &mut f.model);
        surveys.complete(&f.engine, &mut f.model);
        assert!(
            surveys.busy(),
            "the newer topology is still behind the bounded burst"
        );
        assert_eq!(f.model.surveyed_at, before);
        assert_eq!(f.model.rec.households[0].groups.len(), 2);
        wait_for(|| {
            pump::turn(&f.engine, &mut f.model);
            surveys.complete(&f.engine, &mut f.model);
            !surveys.busy() && f.model.rec.households[0].groups.len() == 1
        });
        assert_eq!(
            f.model.surveyed_at, before,
            "the stale survey must be discarded"
        );
        assert_eq!(
            f.engine.snapshot.lock().unwrap().households[0].groups.len(),
            1
        );
        f.finish(surveys);
    }
}
