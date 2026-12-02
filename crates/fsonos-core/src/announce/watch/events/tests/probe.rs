//! The ownership read itself may be in flight while accepted callbacks queue.

use super::*;
use crate::HouseholdState;
use crate::announce::{Clip, plan_group};
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport, control as soap};
use fsonos_sim::{SimHousehold, SimLan, SimModel, SimPlayerSpec};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;

struct Probed {
    lan: SimLan,
    player: PlayerId,
    events: Sender<LiveEvent>,
    first: AtomicBool,
    reads: AtomicUsize,
    renderer_failed: bool,
    during_stop: bool,
}

impl Transport for Probed {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let mut response = self.lan.soap_post(host, path, action, body)?;
        if self.renderer_failed && action.trim_matches('"').ends_with("#GetTransportInfo") {
            response = response.replace(
                "<CurrentTransportStatus>OK</CurrentTransportStatus>",
                "<CurrentTransportStatus>ERROR_OCCURRED</CurrentTransportStatus>",
            );
        }
        let observe = if self.during_stop {
            "#Stop"
        } else {
            "#GetMediaInfo"
        };
        if action.trim_matches('"').ends_with(observe) && self.first.swap(false, Ordering::AcqRel) {
            // The response still names the clip, but the accepted event
            // prefix recorded a source away and back while it was read.
            for uri in ["test:newer", CLIP] {
                self.events
                    .send(LiveEvent::Playback {
                        player: self.player.clone(),
                        changes: Changes {
                            track: Some((None, Some(uri.into()))),
                            transport: Some((None, TransportState::Playing)),
                            ..Changes::default()
                        },
                    })
                    .unwrap();
            }
        }
        Ok(response)
    }
}

#[test]
fn recovery_read_keeps_intervening_source_events_terminal() {
    recovery_read_keeps_source_events(false, false);
}

#[test]
fn failed_clip_keeps_intervening_source_events_terminal() {
    recovery_read_keeps_source_events(true, false);
}

#[test]
fn failed_clip_keeps_source_events_arriving_during_stop_terminal() {
    recovery_read_keeps_source_events(true, true);
}

fn recovery_read_keeps_source_events(renderer_failed: bool, during_stop: bool) {
    let sim = SimHousehold::builder()
        .s2([SimPlayerSpec::new("Alpha", SimModel::One)])
        .spawn()
        .unwrap();
    let lan = sim.lan();
    let host = sim.player("Alpha").unwrap().ip;
    let clip = Clip {
        url: CLIP.into(),
        title: "Held ownership observation".into(),
        duration: Duration::from_secs(3),
    };
    soap::set_av_transport_uri(&lan, host, CLIP, &clip.didl()).unwrap();
    soap::play(&lan, host).unwrap();
    let mut household = HouseholdState::default();
    household.apply_topology(&get_zone_group_state(&lan, host).unwrap());
    let plan = plan_group(&household, &[&household.rooms[0]]).unwrap();
    let (send, receive) = mpsc::channel();
    send.send(LiveEvent::Resync).unwrap();
    let transport = Probed {
        lan,
        player: plan.lead.clone(),
        events: send,
        first: AtomicBool::new(true),
        reads: AtomicUsize::new(0),
        renderer_failed,
        during_stop,
    };
    let mut watch = Watch {
        transport: &transport,
        household: &household,
        plan: &plan,
        clip: &clip,
        host,
        started: Instant::now(),
        deadline: Duration::from_millis(500),
        began: false,
        renderer_failed: false,
        observed: None,
        control: None,
    };
    assert!(matches!(
        wait(&mut watch, &receive),
        Err(Interrupted::LeaveAlone(why)) if why.contains("superseded")
    ));
    assert_eq!(
        transport.reads.load(Ordering::Relaxed),
        if during_stop {
            11
        } else if renderer_failed {
            4
        } else {
            2
        }
    );
    assert!(
        receive.try_recv().is_ok(),
        "never discard the queued return to our clip"
    );
    assert_eq!(
        soap::get_transport_info(&transport.lan, host)
            .unwrap()
            .state,
        if during_stop {
            TransportState::Stopped
        } else {
            TransportState::Playing
        }
    );
    assert_eq!(
        sim.soap_log()
            .iter()
            .filter(|entry| entry.action == "Stop")
            .count(),
        usize::from(during_stop),
        "observed supersession cannot authorize a second Stop"
    );
}

#[test]
fn a_short_clip_can_finish_before_the_first_watchdog_without_callbacks() {
    struct ShortClip {
        lan: SimLan,
        state_reads: AtomicUsize,
    }
    impl Transport for ShortClip {
        fn soap_post(
            &self,
            host: IpAddr,
            path: &str,
            action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            if action.trim_matches('"').ends_with("#GetTransportInfo")
                && self.state_reads.fetch_add(1, Ordering::Relaxed) == 1
            {
                soap::stop(&self.lan, host)?;
            }
            self.lan.soap_post(host, path, action, body)
        }
    }

    let sim = SimHousehold::builder()
        .s2([SimPlayerSpec::new("Alpha", SimModel::One)])
        .spawn()
        .unwrap();
    let host = sim.player("Alpha").unwrap().ip;
    let transport = ShortClip {
        lan: sim.lan(),
        state_reads: AtomicUsize::new(0),
    };
    let clip = Clip {
        url: CLIP.into(),
        title: "Short chime".into(),
        duration: Duration::from_millis(750),
    };
    soap::set_av_transport_uri(&transport.lan, host, CLIP, &clip.didl()).unwrap();
    soap::play(&transport.lan, host).unwrap();
    let mut household = HouseholdState::default();
    household.apply_topology(&get_zone_group_state(&transport.lan, host).unwrap());
    let plan = plan_group(&household, &[&household.rooms[0]]).unwrap();
    let (_sender, incoming) = mpsc::channel();
    let ending = super::super::super::wait(
        &transport,
        &household,
        &plan,
        &clip,
        super::super::super::Start {
            at: Instant::now(),
            playing_observed: false,
            checkpoint: None,
        },
        clip.duration,
        Duration::from_millis(1),
        Some(&incoming),
        None,
    )
    .unwrap();
    assert_eq!(ending, Ending::Finished);
    assert_eq!(transport.state_reads.load(Ordering::Relaxed), 2);
}

#[test]
fn deadline_respects_manual_pause_and_recovers_a_lost_stop_reply() {
    struct DeadlineTransport {
        lan: SimLan,
        pause_before_stop: bool,
        reads: AtomicUsize,
        stops: AtomicUsize,
    }

    impl Transport for DeadlineTransport {
        fn soap_post(
            &self,
            host: IpAddr,
            path: &str,
            action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            let action_name = action.trim_matches('"');
            if self.pause_before_stop
                && action_name.ends_with("#GetTransportInfo")
                && self.reads.fetch_add(1, Ordering::Relaxed) == 1
            {
                soap::pause(&self.lan, host)?;
            }
            let reply = self.lan.soap_post(host, path, action, body)?;
            if action_name.ends_with("#Stop") {
                self.stops.fetch_add(1, Ordering::Relaxed);
                return Err(ProtoError::Malformed("truncated Stop reply".into()));
            }
            Ok(reply)
        }
    }

    let sim = SimHousehold::builder()
        .s2([SimPlayerSpec::new("Alpha", SimModel::One)])
        .spawn()
        .unwrap();
    let host = sim.player("Alpha").unwrap().ip;
    let mut household = HouseholdState::default();
    household.apply_topology(&get_zone_group_state(&sim.lan(), host).unwrap());
    let plan = plan_group(&household, &[&household.rooms[0]]).unwrap();
    let clip = Clip {
        url: CLIP.into(),
        title: "Deadline chime".into(),
        duration: Duration::from_secs(1),
    };
    for event_driven in [false, true] {
        for pause_before_stop in [false, true] {
            let transport = DeadlineTransport {
                lan: sim.lan(),
                pause_before_stop,
                reads: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
            };
            soap::set_av_transport_uri(&transport.lan, host, CLIP, &clip.didl()).unwrap();
            soap::play(&transport.lan, host).unwrap();
            let (_sender, incoming) = mpsc::channel();
            let outcome = super::super::super::wait(
                &transport,
                &household,
                &plan,
                &clip,
                super::super::super::Start {
                    at: Instant::now(),
                    playing_observed: false,
                    checkpoint: None,
                },
                Duration::ZERO,
                Duration::from_millis(1),
                event_driven.then_some(&incoming),
                None,
            );
            let state = soap::get_transport_info(&transport.lan, host)
                .unwrap()
                .state;
            if pause_before_stop {
                assert!(matches!(outcome, Err(Interrupted::LeaveAlone(_))));
                assert_eq!(state, TransportState::Paused);
                assert_eq!(transport.stops.load(Ordering::Relaxed), 0);
            } else {
                assert_eq!(outcome.unwrap(), Ending::Deadline);
                assert_eq!(state, TransportState::Stopped);
                assert_eq!(transport.stops.load(Ordering::Relaxed), 1);
            }
        }
    }
}

#[test]
fn confirmed_renderer_failure_survives_a_topology_callback_and_healthy_eof() {
    struct FailedOnce {
        lan: SimLan,
        events: Sender<LiveEvent>,
        reads: AtomicUsize,
    }

    impl Transport for FailedOnce {
        fn soap_post(
            &self,
            host: IpAddr,
            path: &str,
            action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            let reply = self.lan.soap_post(host, path, action, body)?;
            if action.trim_matches('"').ends_with("#GetTransportInfo")
                && self.reads.fetch_add(1, Ordering::Relaxed) == 0
            {
                // A topology notification with no layout change crosses the
                // read. The renderer reaches a healthy-looking EOF just after
                // its one explicit failure, before the required second probe.
                self.events.send(LiveEvent::Topology).unwrap();
                soap::stop(&self.lan, host)?;
                return Ok(reply.replace(">OK<", ">ERROR_OCCURRED<"));
            }
            Ok(reply)
        }
    }

    let sim = SimHousehold::builder()
        .s2([SimPlayerSpec::new("Alpha", SimModel::One)])
        .spawn()
        .unwrap();
    let lan = sim.lan();
    let host = sim.player("Alpha").unwrap().ip;
    let clip = Clip {
        url: CLIP.into(),
        title: "Failed chime".into(),
        duration: Duration::from_secs(1),
    };
    soap::set_av_transport_uri(&lan, host, CLIP, &clip.didl()).unwrap();
    soap::play(&lan, host).unwrap();
    let mut household = HouseholdState::default();
    household.apply_topology(&get_zone_group_state(&lan, host).unwrap());
    let plan = plan_group(&household, &[&household.rooms[0]]).unwrap();
    let (send, incoming) = mpsc::channel();
    send.send(LiveEvent::Playback {
        player: plan.lead.clone(),
        changes: Changes {
            track: Some((None, Some(CLIP.into()))),
            transport: Some((None, TransportState::Playing)),
            ..Changes::default()
        },
    })
    .unwrap();
    let transport = FailedOnce {
        lan,
        events: send,
        reads: AtomicUsize::new(0),
    };
    let outcome = super::super::super::wait(
        &transport,
        &household,
        &plan,
        &clip,
        super::super::super::Start {
            at: Instant::now(),
            playing_observed: false,
            checkpoint: None,
        },
        clip.duration,
        Duration::from_millis(1),
        Some(&incoming),
        None,
    );
    assert!(matches!(
        outcome,
        Err(Interrupted::Failed(why)) if why.contains("ERROR_OCCURRED")
    ));
    assert!(transport.reads.load(Ordering::Relaxed) >= 2);
    assert_eq!(
        sim.soap_log()
            .iter()
            .filter(|entry| entry.action == "Stop")
            .count(),
        1,
        "the watcher must leave the already-stopped renderer quiet"
    );
}
