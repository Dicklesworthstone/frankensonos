//! Lease completions must make progress during continuous callback intake
//! without cutting over ahead of buffered old-stream state.

use super::*;

fn drain_buffered(f: &mut Fixture) -> Vec<(Report, Instant)> {
    let mut reports = Vec::new();
    wait_for(|| {
        reports.extend(f.subs.poll_renewals_buffered(false));
        f.subs.maintenance.jobs.is_empty()
    });
    reports
}

#[test]
fn buffered_intake_finishes_renewals_without_losing_current_or_queued_events() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, Stage::Renew, 1);
        let before = f.subs.active[0].clone();
        let _ = f.start();
        wait_for(|| f.provider.gate.entered.load(Ordering::Acquire) == 1);
        set_volume(&*f.provider.inner, f.wants[0].host, 29).unwrap();
        let first = f.sink.recv_or_closed(WAIT).unwrap().unwrap();
        let mut playback = Playback::default();
        f.accept_volume(&mut playback, &first, 29);
        set_volume(&*f.provider.inner, f.wants[0].host, 30).unwrap();
        wait_for(|| {
            f.sim.gena_log().iter().any(|entry| {
                matches!(
                    entry.event,
                    fsonos_sim::GenaEvent::Delivered {
                        seq: 2,
                        status: 200,
                        ..
                    }
                )
            })
        });
        f.release();
        let reports = drain_buffered(&mut f);
        assert_eq!(reports.iter().map(|(r, _)| r.renewed).sum::<usize>(), 1);
        let after = &f.subs.active[0];
        assert_eq!(after.sid, before.sid);
        assert_eq!(after.last_seq, Some(first.seq));
        assert_eq!(after.initial_deadline, before.initial_deadline);
        assert!(after.renew_at > Instant::now());
        assert!(f.subs.route(&first).is_none());
        // The real callback stayed queued throughout completion and cleanup.
        let second = f.sink.recv_or_closed(WAIT).unwrap().unwrap();
        assert_eq!(second.sid, before.sid);
        assert_eq!(second.seq, 2);
        f.accept_volume(&mut playback, &second, 30);
        assert!(f.subs.route(&second).is_none());
        assert!(f.provider.retired.lock().unwrap().is_empty());
        assert_eq!(f.provider.subscriptions.load(Ordering::Relaxed), 1);
        f.finish();
    }
}

#[test]
fn a_deferred_replacement_does_not_block_another_rooms_renewal_or_stale_cleanup() {
    for generation in [1, 2] {
        let mut f = Fixture::new(generation, Stage::Subscribe, 2);
        let before = f.subs.active[0].clone();
        let other = f.subs.active[1].clone();
        f.subs.active[0].refresh_pending = true;
        let _ = f.start();
        wait_for(|| f.provider.gate.entered.load(Ordering::Acquire) == 1);
        let initial = f.sink.recv_or_closed(WAIT).unwrap().unwrap();
        assert_ne!(initial.sid, before.sid);
        assert_eq!(initial.seq, 0);
        assert!(f.subs.hold_early(&initial));
        // Another room's traffic can precede newer old-SID evidence. The
        // replacement must remain deferred regardless of that queue ordering.
        set_volume(&*f.provider.inner, f.wants[1].host, 37).unwrap();
        set_volume(&*f.provider.inner, f.wants[0].host, 43).unwrap();
        wait_for(|| {
            f.sim
                .gena_log()
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.event,
                        fsonos_sim::GenaEvent::Delivered {
                            seq: 1,
                            status: 200,
                            ..
                        }
                    )
                })
                .count()
                == 3
        });
        f.release();
        let mut reports = Vec::new();
        wait_for(|| {
            reports.extend(f.subs.poll_renewals_buffered(false));
            f.subs.maintenance.jobs.len() == 1 && f.subs.maintenance.jobs[0].completion.is_some()
        });
        assert_eq!(reports.iter().map(|(r, _)| r.renewed).sum::<usize>(), 1);
        assert_eq!(
            reports.iter().map(|(r, _)| r.resubscribed).sum::<usize>(),
            0
        );
        assert_eq!(f.subs.active[0].sid, before.sid);
        assert_eq!(f.subs.active[0].last_seq, before.last_seq);
        assert_eq!(f.subs.active[1].sid, other.sid);
        assert!(f.subs.active[1].renew_at > Instant::now());
        assert!(f.provider.retired.lock().unwrap().is_empty());
        for _ in 0..100 {
            assert!(f.subs.poll_renewals_buffered(false).is_empty());
        }
        assert_eq!(f.subs.maintenance.jobs.len(), 1);
        assert_eq!(f.subs.active[0].sid, before.sid);

        let mut playback = Playback::default();
        loop {
            let event = f.sink.recv_or_closed(WAIT).unwrap().unwrap();
            if event.sid == before.sid {
                f.accept_volume(&mut playback, &event, 43);
                break;
            }
            // Drop the new stream's counterpart if it arrived first. Its
            // retained initial must never roll the accepted volume backwards.
            assert!(event.sid == initial.sid || event.sid == other.sid);
        }
        assert!(drain_buffered(&mut f).is_empty());
        let retained = &f.subs.active[0];
        assert_eq!(retained.sid, before.sid);
        assert_eq!(retained.last_seq, Some(1));
        assert!(retained.refresh_pending);
        assert!(retained.renew_at > Instant::now());
        assert!(f.subs.take_early().is_none());
        assert!(f.subs.route(&initial).is_none());
        assert_eq!(playback.of(&f.wants[0].player).unwrap().volume, Some(43));
        assert_eq!(
            f.provider.retired.lock().unwrap().as_slice(),
            std::slice::from_ref(&initial.sid)
        );
        f.finish();
    }
}

#[test]
fn deferred_replacements_release_their_slot_when_forgotten_or_stopped() {
    for stopping in [false, true] {
        let mut f = Fixture::new(2, Stage::Subscribe, 1);
        let old = f.subs.active[0].sid.clone();
        f.subs.active[0].refresh_pending = true;
        let _ = f.start();
        wait_for(|| f.provider.gate.entered.load(Ordering::Acquire) == 1);
        let initial = f.sink.recv_or_closed(WAIT).unwrap().unwrap();
        assert_ne!(initial.sid, old);
        assert!(f.subs.hold_early(&initial));
        f.release();
        wait_for(|| {
            assert!(f.subs.poll_renewals_buffered(false).is_empty());
            f.subs.maintenance.jobs[0].completion.is_some()
        });
        if stopping {
            f.stop.store(true, Ordering::Release);
        } else {
            assert_eq!(f.subs.forget(&f.wants[0].player), 1);
        }
        wait_for(|| {
            assert!(f.subs.poll_renewals_buffered(stopping).is_empty());
            f.subs.maintenance.jobs.is_empty()
        });
        assert!(f.subs.active.iter().all(|active| active.sid == old));
        assert_eq!(f.subs.active.len(), usize::from(stopping));
        assert!(f.subs.take_early().is_none());
        assert_eq!(
            f.provider.retired.lock().unwrap().as_slice(),
            std::slice::from_ref(&initial.sid)
        );
        f.finish();
    }
}
