//! A later failure cannot give outer healing permission to repeat queue starts.

use super::*;
use fsonos_core::heal::{self, Recovery};

const ORDERED_WRITES: [&str; 4] = ["SetAVTransportURI", "SetPlayMode", "Seek", "Play"];

#[derive(Clone, Copy)]
enum Failure {
    Refused,
    Unreachable,
}

struct Interrupted {
    inner: SimLan,
    peer: PlayerId,
    peer_host: IpAddr,
    after: Option<&'static str>,
    fault_at: &'static str,
    occurrence: u32,
    failure: Failure,
    regroup: bool,
    armed: Cell<bool>,
    matches: Cell<u32>,
    failed: Cell<bool>,
    calls: RefCell<Vec<String>>,
}

impl Interrupted {
    fn new(sim: &SimHandle, after: Option<&'static str>, fault_at: &'static str) -> Self {
        let peer = sim.player("Peer").unwrap();
        Self {
            inner: sim.lan(),
            peer: PlayerId(peer.uuid.clone()),
            peer_host: peer.ip,
            after,
            fault_at,
            occurrence: 1,
            failure: Failure::Refused,
            regroup: false,
            armed: Cell::new(after.is_none()),
            matches: Cell::new(0),
            failed: Cell::new(false),
            calls: RefCell::default(),
        }
    }

    fn writes(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|name| ORDERED_WRITES.contains(&name.as_str()))
            .cloned()
            .collect()
    }
}

impl Transport for Interrupted {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let name = action.trim_matches('"').rsplit('#').next().unwrap();
        self.calls.borrow_mut().push(name.into());
        if self.armed.get() && name == self.fault_at && !self.failed.get() {
            let matches = self.matches.get() + 1;
            self.matches.set(matches);
            if matches == self.occurrence {
                self.failed.set(true);
                if self.regroup {
                    // Independent listener changes are outside the request log.
                    // An unsafe retry would replace this newly selected source.
                    soap::set_av_transport_uri(&self.inner, self.peer_host, OTHER, "")?;
                    soap::play(&self.inner, self.peer_host)?;
                    soap::join_group(&self.inner, host, &self.peer)?;
                }
                return Err(match self.failure {
                    Failure::Refused => ProtoError::SoapFault {
                        code: 800,
                        reason: "injected queue-stage refusal".into(),
                    },
                    Failure::Unreachable => ProtoError::Network {
                        target: host.to_string(),
                        detail: "injected queue-stage read failure".into(),
                    },
                });
            }
        }
        let reply = self.inner.soap_post(host, path, action, body)?;
        if self.after == Some(name) {
            self.armed.set(true);
        }
        Ok(reply)
    }
}

fn prepare_peer_queue(sim: &SimHandle) {
    let host = sim.player("Peer").unwrap().ip;
    for uri in TRACKS {
        soap::add_uri_to_queue(&sim.lan(), host, uri, "", false).unwrap();
    }
}

fn assert_partial(error: CoreError) {
    let CoreError::Uncertain(detail) = &error else {
        panic!("queue selection already completed: {error:?}");
    };
    assert!(detail.contains("injected queue-stage"));
    assert!(detail.contains("completed writes were not replayed"));
    assert!(!heal::is_unreachable(&error));
}

#[test]
fn late_refusals_cannot_restart_queue_selection_on_a_new_coordinator() {
    for generation in [1, 2] {
        for ordered in [false, true] {
            let stages = if ordered {
                &ORDERED_WRITES[..]
            } else {
                &WRITES[..]
            };
            for (index, stage) in stages.iter().enumerate().skip(1) {
                let (sim, mut houses, id, host) = fixture(generation);
                prepare_peer_queue(&sim);
                let mut replies = Interrupted::new(&sim, Some("SetAVTransportURI"), stage);
                replies.regroup = true;
                let attempts = Cell::new(0);
                let error = heal::on_coordinator(&replies, &mut houses, &id, |hs, coordinator| {
                    attempts.set(attempts.get() + 1);
                    if ordered {
                        control::play_queue_from_in_order(&replies, hs, coordinator, 2)
                    } else {
                        control::play_queue_from(&replies, hs, coordinator, 2)
                    }
                })
                .unwrap_err();
                assert_partial(error);
                assert!(replies.failed.get());
                assert_eq!(attempts.get(), 1, "no outer replay after a completed stage");
                assert_eq!(replies.writes(), stages[..=index]);
                assert_eq!(
                    soap::get_media_info(&sim.lan(), replies.peer_host)
                        .unwrap()
                        .uri,
                    OTHER
                );
                assert_eq!(
                    soap::get_transport_info(&sim.lan(), replies.peer_host)
                        .unwrap()
                        .state,
                    TransportState::Playing
                );
                assert_eq!(queue(&sim, host), TRACKS);
            }
        }
    }
}

#[test]
fn an_initial_source_refusal_still_recovers_once_on_the_new_coordinator() {
    for generation in [1, 2] {
        let (sim, mut houses, id, _) = fixture(generation);
        prepare_peer_queue(&sim);
        let mut replies = Interrupted::new(&sim, None, "SetAVTransportURI");
        replies.regroup = true;
        let attempts = Cell::new(0);
        let (_, recovery) = heal::on_coordinator(&replies, &mut houses, &id, |hs, coordinator| {
            attempts.set(attempts.get() + 1);
            control::play_queue_from(&replies, hs, coordinator, 2)
        })
        .unwrap();
        assert_eq!(attempts.get(), 2);
        assert_eq!(
            recovery,
            Recovery::CoordinatorMoved {
                from: id,
                to: replies.peer.clone()
            }
        );
        assert_eq!(
            replies.writes(),
            ["SetAVTransportURI", "SetAVTransportURI", "Seek", "Play"]
        );
        let position = soap::get_position_info(&sim.lan(), replies.peer_host).unwrap();
        assert_eq!(position.track, 2);
        assert_eq!(position.uri, TRACKS[1]);
    }
}

#[test]
fn silent_load_read_failures_retain_partial_progress_at_each_confirmation_boundary() {
    for generation in [1, 2] {
        for (after, read, occurrence) in [
            ("SetAVTransportURI", "GetMediaInfo", 1),
            ("SetAVTransportURI", "GetZoneGroupState", 1),
            ("SetAVTransportURI", "GetTransportInfo", 1),
            ("SetPlayMode", "GetTransportSettings", 1),
            ("Seek", "GetPositionInfo", 1),
            ("Seek", "Browse", 1),
            ("Seek", "GetTransportInfo", 1),
            ("Seek", "GetTransportInfo", 2),
        ] {
            for failure in [Failure::Refused, Failure::Unreachable] {
                let (sim, houses, id, host) = fixture(generation);
                let mut replies = Interrupted::new(&sim, Some(after), read);
                replies.occurrence = occurrence;
                replies.failure = failure;
                let error =
                    control::load_queue_from_in_order(&replies, &houses, &id, 2).unwrap_err();
                assert_partial(error);
                assert!(replies.failed.get(), "{after} / {read} #{occurrence}");
                let last = ORDERED_WRITES
                    .iter()
                    .position(|stage| *stage == after)
                    .unwrap();
                assert_eq!(replies.writes(), ORDERED_WRITES[..=last]);
                assert_eq!(queue(&sim, host), TRACKS);
                assert_eq!(
                    soap::get_transport_info(&sim.lan(), host).unwrap().state,
                    TransportState::Stopped
                );
            }
        }
    }
}

#[test]
fn an_acknowledged_silent_load_cannot_report_a_takeover_as_retryable() {
    for generation in [1, 2] {
        let (sim, houses, id, host) = fixture(generation);
        let replies = Replies::new(&sim, Fault::AcknowledgedTakeover, Some("SetAVTransportURI"));
        let error = control::load_queue_from(&replies, &houses, &id, 2).unwrap_err();
        assert!(matches!(error, CoreError::Uncertain(_)));
        assert_eq!(replies.writes(), ["SetAVTransportURI"]);
        assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, OTHER);
    }
}
