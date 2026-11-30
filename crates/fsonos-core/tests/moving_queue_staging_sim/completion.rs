//! Complete a staged queue move after an applied final write loses its reply.
//! All speaker behavior uses the real simulator; only replies and independent
//! listener changes are injected at the selected mutation boundary.

use super::*;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Load,
    Track,
    Position,
    Play,
}

const PHASES: [Phase; 4] = [Phase::Load, Phase::Track, Phase::Position, Phase::Play];

impl Phase {
    fn of(action: &str, body: &str) -> Option<Self> {
        match action {
            "SetAVTransportURI" => Some(Self::Load),
            "Seek" if body.contains("<Unit>TRACK_NR</Unit>") => Some(Self::Track),
            "Seek" if body.contains("<Unit>REL_TIME</Unit>") => Some(Self::Position),
            "Play" => Some(Self::Play),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Lost,
    Malformed,
    Unapplied,
    Refused,
    Cancelled,
    Unreadable,
    SourceChanged,
    QueueChanged,
    ModeChanged,
}

struct CompletionReplies {
    inner: SimLan,
    target: IpAddr,
    phase: Phase,
    reply: Reply,
    fired: Cell<bool>,
    writes: RefCell<Vec<Phase>>,
}

impl CompletionReplies {
    fn new(f: &Fixture, phase: Phase, reply: Reply) -> Self {
        Self {
            inner: f.sim.lan(),
            target: f.target,
            phase,
            reply,
            fired: Cell::new(false),
            writes: RefCell::default(),
        }
    }

    fn lost(&self) -> ProtoError {
        ProtoError::Network {
            target: self.target.to_string(),
            detail: "injected lost final relocation reply".into(),
        }
    }

    fn no_following_writes(&self) {
        let last = PHASES
            .iter()
            .position(|phase| *phase == self.phase)
            .unwrap();
        assert!(self.fired.get(), "the requested fault was reached");
        assert_eq!(*self.writes.borrow(), PHASES[..=last]);
    }
}

impl Transport for CompletionReplies {
    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }

    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if host != self.target {
            return self.inner.soap_post(host, path, action, body);
        }
        let name = action.trim_matches('"').rsplit('#').next().unwrap();
        if self.fired.get() && self.reply == Reply::Unreadable && name == "GetMediaInfo" {
            return Err(ProtoError::Network {
                target: host.to_string(),
                detail: "injected unavailable completion observation".into(),
            });
        }
        let phase = Phase::of(name, body);
        if let Some(phase) = phase {
            self.writes.borrow_mut().push(phase);
        }
        if phase != Some(self.phase) || self.fired.replace(true) {
            return self.inner.soap_post(host, path, action, body);
        }
        match self.reply {
            Reply::Unapplied => return Err(self.lost()),
            Reply::Refused => {
                return Err(ProtoError::SoapFault {
                    code: 800,
                    reason: "injected definite completion refusal".into(),
                });
            }
            Reply::Cancelled => return Err(ProtoError::NotWired("cancelled relocation")),
            _ => {}
        }
        self.inner.soap_post(host, path, action, body)?;
        match self.reply {
            Reply::Malformed => return Ok("<incomplete-relocation-reply>".into()),
            Reply::SourceChanged => {
                soap::set_av_transport_uri(&self.inner, host, STREAM, "")?;
            }
            Reply::QueueChanged => {
                soap::enqueue_uri(&self.inner, host, OTHER, "", 0, false)?;
            }
            Reply::ModeChanged => set_play_mode(&self.inner, host, PlayMode::Shuffle)?,
            _ => {}
        }
        Err(self.lost())
    }
}

fn fixture(s2: bool) -> Fixture {
    let f = Fixture::new(s2);
    // Loading the queue must change the selected source, so an unapplied load
    // cannot happen to satisfy the desired postcondition as a no-op.
    soap::set_av_transport_uri(&f.sim.lan(), f.target, STREAM, "").unwrap();
    soap::play(&f.sim.lan(), f.target).unwrap();
    f
}

#[test]
fn applied_final_writes_complete_after_lost_or_malformed_replies_without_repetition() {
    for s2 in [false, true] {
        for phase in PHASES {
            for reply in [Reply::Lost, Reply::Malformed] {
                let f = fixture(s2);
                let t = CompletionReplies::new(&f, phase, reply);
                let since = f.sim.soap_log().len();
                assert_eq!(
                    f.copy(&t)
                        .unwrap_or_else(|error| panic!("{phase:?}: {reply:?}: {error}"))
                        .method,
                    MoveMethod::Copied
                );
                assert!(t.fired.get());
                assert_eq!(*t.writes.borrow(), PHASES);
                f.copied();
                f.no_clear(since);
                assert_eq!(
                    f.sim.soap_log()[since..]
                        .iter()
                        .filter(
                            |entry| entry.room == f.target_name && entry.action == "AddURIToQueue"
                        )
                        .count(),
                    INCOMING.len(),
                    "finishing must not restage the duplicate incoming occurrences"
                );
            }
        }
    }
}

#[test]
fn paused_queue_moves_finish_readback_without_starting_the_loaded_music() {
    for s2 in [false, true] {
        for phase in &PHASES[..3] {
            let f = fixture(s2);
            soap::pause(&f.sim.lan(), f.source).unwrap();
            let t = CompletionReplies::new(&f, *phase, Reply::Lost);
            let since = f.sim.soap_log().len();
            assert_eq!(f.copy(&t).unwrap().method, MoveMethod::Copied);
            assert!(t.fired.get());
            assert_eq!(*t.writes.borrow(), PHASES[..3]);
            assert_eq!(f.queue(), INCOMING);
            let position = soap::get_position_info(&f.sim.lan(), f.target).unwrap();
            assert_eq!((position.track, position.position_secs), (2, Some(37)));
            assert_eq!(
                get_play_mode(&f.sim.lan(), f.target).unwrap(),
                PlayMode::RepeatOne
            );
            for host in [f.source, f.target] {
                assert_eq!(
                    soap::get_transport_info(&f.sim.lan(), host).unwrap().state,
                    TransportState::Stopped
                );
            }
            assert!(
                f.sim.soap_log()[since..]
                    .iter()
                    .all(|entry| entry.action != "Play")
            );
        }
    }
}

#[test]
fn unobserved_final_writes_keep_the_source_and_the_original_error() {
    for s2 in [false, true] {
        for phase in PHASES {
            for reply in [Reply::Unapplied, Reply::Unreadable] {
                let f = fixture(s2);
                let t = CompletionReplies::new(&f, phase, reply);
                let since = f.sim.soap_log().len();
                let error = f.copy(&t).unwrap_err().to_string();
                assert!(
                    error.contains("injected lost final relocation reply"),
                    "{error}"
                );
                t.no_following_writes();
                f.source_kept(since);
                f.no_clear(since);
            }
        }
    }
}

#[test]
fn definite_refusals_and_cancellation_are_not_treated_as_lost_acknowledgements() {
    for s2 in [false, true] {
        for phase in PHASES {
            for reply in [Reply::Refused, Reply::Cancelled] {
                let f = fixture(s2);
                let t = CompletionReplies::new(&f, phase, reply);
                let since = f.sim.soap_log().len();
                let error = f.copy(&t).unwrap_err();
                match reply {
                    Reply::Refused => assert!(matches!(
                        error,
                        MoveError::Core(fsonos_core::CoreError::Proto(ProtoError::SoapFault {
                            code: 800,
                            ..
                        }))
                    )),
                    Reply::Cancelled => assert!(matches!(
                        error,
                        MoveError::Core(fsonos_core::CoreError::Proto(ProtoError::NotWired(
                            "cancelled relocation"
                        )))
                    )),
                    _ => unreachable!(),
                }
                t.no_following_writes();
                f.source_kept(since);
            }
        }
    }
}

#[test]
fn a_listener_takeover_after_an_applied_write_cannot_complete_the_move() {
    for s2 in [false, true] {
        for phase in PHASES {
            for reply in [
                Reply::SourceChanged,
                Reply::QueueChanged,
                Reply::ModeChanged,
            ] {
                let f = fixture(s2);
                let t = CompletionReplies::new(&f, phase, reply);
                let since = f.sim.soap_log().len();
                let error = f.copy(&t).unwrap_err().to_string();
                assert!(
                    error.contains("injected lost final relocation reply"),
                    "{error}"
                );
                t.no_following_writes();
                f.source_kept(since);
                match reply {
                    Reply::SourceChanged => assert_eq!(
                        soap::get_media_info(&f.sim.lan(), f.target).unwrap().uri,
                        STREAM
                    ),
                    Reply::QueueChanged => assert_eq!(f.queue(), [FIRST, FIRST, LAST, OTHER]),
                    Reply::ModeChanged => assert_eq!(
                        get_play_mode(&f.sim.lan(), f.target).unwrap(),
                        PlayMode::Shuffle
                    ),
                    _ => unreachable!(),
                }
            }
        }
    }
}
