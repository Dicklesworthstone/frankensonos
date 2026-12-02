//! Complete a direct source start without replaying completed writes.
//! Read-back must establish the requested source and coordinator before
//! advancing, including after acknowledged source selection. A lost Play
//! reply also needs Playing without an explicitly reported renderer error.
//! An acknowledged Play gets one optional status read for an explicit error;
//! buffering or unavailable status never turns its acknowledgement into failure.
//! A definite refusal of source selection retains the caller's existing
//! recovery. After selection, a failed Play or silent-load read-back
//! must not replay the already completed source change.

use crate::CoreError;
use crate::topology::read_at;
use fsonos_proto::control::{self as soap, MediaInfo};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{PlayerId, TransportState};
use std::net::IpAddr;
use std::time::{Duration, Instant};

struct Source<'a> {
    uri: &'a str,
    metadata: &'a str,
}

impl Source<'_> {
    fn matches(&self, media: &MediaInfo) -> bool {
        // Do not collapse renderer parameters to a track ID: the same track
        // with another account's metadata is not proof of this request.
        media.uri == self.uri
            && (self.metadata.trim().is_empty()
                || fsonos_proto::didl::equivalent_metadata(&media.uri_metadata, self.metadata))
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Source,
    Play,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Load,
    Play,
    Monitored,
}

pub(super) fn play<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
) -> Result<(), CoreError> {
    start(transport, host, coordinator, uri, metadata, Start::Play).map(|_| ())
}

/// The announcement watcher owns the first playback observation. It can
/// distinguish an owned failed clip from a newer pause or replacement source,
/// and stop the failed clip before restoring the original rooms. Returns true
/// when reconciling a lost Play reply already proved that this clip was playing.
pub(crate) fn play_monitored<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
) -> Result<bool, CoreError> {
    start(
        transport,
        host,
        coordinator,
        uri,
        metadata,
        Start::Monitored,
    )
}

/// Select the source without Play, and verify both its identity and silence.
pub(super) fn load<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
) -> Result<(), CoreError> {
    start(transport, host, coordinator, uri, metadata, Start::Load)?;
    let source = Source { uri, metadata };
    let loaded = (|| -> Result<bool, ProtoError> {
        Ok(
            confirmed(transport, host, coordinator, &source, Stage::Source)?
                && matches!(
                    soap::get_transport_info(transport, host)?.state,
                    TransportState::Paused | TransportState::Stopped
                )
                && source.matches(&soap::get_media_info(transport, host)?),
        )
    })();
    match loaded {
        Ok(true) => Ok(()),
        Ok(false) => Err(after_selection(
            "the requested source was not confirmed loaded without playback",
        )),
        Err(error) => Err(after_selection(error)),
    }
}

fn start<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    uri: &str,
    metadata: &str,
    intent: Start,
) -> Result<bool, CoreError> {
    if uri.trim().is_empty() {
        let detail = "cannot start an empty source URI";
        return Err(ProtoError::Malformed(detail.into()).into());
    }
    super::require_coordinator(transport, host, coordinator)?;
    let source = Source { uri, metadata };
    let mut playing_observed = false;
    for stage in [Stage::Source, Stage::Play] {
        if matches!(stage, Stage::Play) && intent == Start::Load {
            continue;
        }
        if matches!(stage, Stage::Play) {
            // A successful reply acknowledges the earlier write, not continued
            // ownership of its source. Another controller can replace it or
            // regroup while that reply is in flight. Do not Play that source,
            // or return a retryable failure after our selection already landed.
            match confirmed(transport, host, coordinator, &source, Stage::Source) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(after_selection(
                        "the source or coordinator changed before Play; Play was not sent",
                    ));
                }
                Err(error) => return Err(after_selection(error)),
            }
        }
        let result = match stage {
            Stage::Source => soap::set_av_transport_uri(transport, host, uri, metadata),
            Stage::Play => soap::play(transport, host),
        };
        if let Err(error) = result {
            let ambiguous = matches!(
                &error,
                ProtoError::Network { .. } | ProtoError::Malformed(_)
            );
            if !ambiguous
                || !confirmed(transport, host, coordinator, &source, stage).unwrap_or(false)
            {
                // Keep the original failure, not the read-back error. Never
                // reset the source, repeat Play, or roll back another app.
                return Err(match stage {
                    Stage::Source => error.into(),
                    Stage::Play => after_selection(error),
                });
            }
            playing_observed = matches!(stage, Stage::Play);
            tracing::warn!(cause = %error, "source start confirmed without replaying its write");
        } else if matches!(stage, Stage::Play) && intent == Start::Play {
            observe_acknowledged_play(transport, host)?;
        }
    }
    Ok(playing_observed)
}

/// A successful SOAP reply can still accompany an immediate renderer failure.
/// Observe once, without waiting for buffered sources or requiring a readable
/// state after an acknowledged command. A known failure cannot authorize a
/// second Play or restarting source/queue selection.
pub(super) fn observe_acknowledged_play<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
) -> Result<(), CoreError> {
    if soap::get_transport_info(transport, host).is_ok_and(|info| info.status == "ERROR_OCCURRED") {
        Err(CoreError::Uncertain(
            "Play was acknowledged but the renderer reported ERROR_OCCURRED; \
             playback was not confirmed and Play was not repeated; \
             inspect the current source before trying again"
                .into(),
        ))
    } else {
        Ok(())
    }
}

/// A completed SetAVTransportURI is a mutation even when Play was explicitly
/// refused. Keep the original cause, but retire the outer retry permission:
/// another controller may already have selected different music or regrouped.
fn after_selection(error: impl std::fmt::Display) -> CoreError {
    CoreError::Uncertain(format!(
        "source selection completed but the requested playback state was not confirmed: \
         {error}; source selection was not replayed; read the current source before trying again"
    ))
}

/// Recheck source identity across topology/transport reads. A transitioning
/// Play may settle, but a changed source, pause, stop or read failure cannot.
fn confirmed<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    source: &Source<'_>,
    stage: Stage,
) -> Result<bool, ProtoError> {
    let unchanged = || {
        if !source.matches(&soap::get_media_info(transport, host)?) {
            return Ok(false);
        }
        let topology = read_at(transport, host, coordinator)?;
        crate::topology::coordinator_at(&topology, host, coordinator)
    };
    match stage {
        Stage::Source => {
            Ok(unchanged()? && source.matches(&soap::get_media_info(transport, host)?))
        }
        Stage::Play => wait_for_playing(transport, host, unchanged),
    }
}

/// Shared by direct-source and queue starts. Wait only for TRANSITIONING,
/// never retry a write or a failed read. The proof callback retains the
/// caller's original identity/revision, rather than adopting a changed queue.
/// Five seconds bound further observations and deliberate waits; an in-flight
/// network request remains bounded by the transport's own timeout.
pub(super) fn wait_for_playing<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    unchanged: impl FnMut() -> Result<bool, ProtoError>,
) -> Result<bool, ProtoError> {
    wait_with_budget(transport, host, Duration::from_secs(5), unchanged)
}

fn wait_with_budget<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    budget: Duration,
    mut unchanged: impl FnMut() -> Result<bool, ProtoError>,
) -> Result<bool, ProtoError> {
    let started = Instant::now();
    for attempt in 0..51 {
        if (attempt > 0 && started.elapsed() >= budget) || !unchanged()? {
            return Ok(false);
        }
        let info = soap::get_transport_info(transport, host)?;
        // State and status are independent: a renderer can still report
        // PLAYING or TRANSITIONING while its source has failed. That is not
        // proof that the lost Play succeeded, nor a reason to wait or replay it.
        if info.status == "ERROR_OCCURRED" {
            return Ok(false);
        }
        match info.state {
            TransportState::Playing => return unchanged(),
            TransportState::Transitioning => {}
            _ => return Ok(false),
        }
        let left = budget.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100).min(left));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::net::Ipv4Addr;

    struct Renderer {
        state: &'static str,
        status: Option<&'static str>,
        calls: Cell<u32>,
    }

    impl Renderer {
        fn new(state: &'static str) -> Self {
            Self {
                state,
                status: None,
                calls: Cell::new(0),
            }
        }

        fn with_status(state: &'static str, status: &'static str) -> Self {
            Self {
                status: Some(status),
                ..Self::new(state)
            }
        }
    }

    impl Transport for Renderer {
        fn soap_post(
            &self,
            _: IpAddr,
            _: &str,
            action: &str,
            _: &str,
        ) -> Result<String, ProtoError> {
            assert!(action.ends_with("#GetTransportInfo\""));
            self.calls.set(self.calls.get() + 1);
            let status = self.status.map_or_else(String::new, |status| {
                format!("<CurrentTransportStatus>{status}</CurrentTransportStatus>")
            });
            Ok(format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\
                 <s:Body><u:GetTransportInfoResponse xmlns:u=\"urn:x\">\
                 <CurrentTransportState>{}</CurrentTransportState>\
                 {status}\
                 </u:GetTransportInfoResponse></s:Body></s:Envelope>",
                self.state
            ))
        }
    }

    #[test]
    fn exhausted_transition_budget_does_not_start_another_read() {
        let t = Renderer::new("TRANSITIONING");
        let host = Ipv4Addr::LOCALHOST.into();
        assert!(!wait_with_budget(&t, host, Duration::ZERO, || Ok(true)).unwrap());
        assert_eq!(t.calls.get(), 1);
    }

    #[test]
    fn paused_stopped_and_unknown_states_do_not_wait_for_an_owner_to_resume() {
        for state in ["PAUSED_PLAYBACK", "STOPPED", "UNKNOWN"] {
            let t = Renderer::new(state);
            let host = Ipv4Addr::LOCALHOST.into();
            assert!(!wait_for_playing(&t, host, || Ok(true)).unwrap());
            assert_eq!(t.calls.get(), 1);
        }
    }

    #[test]
    fn renderer_errors_never_confirm_or_extend_a_lost_play_reply() {
        for state in ["PLAYING", "TRANSITIONING"] {
            let t = Renderer::with_status(state, " ERROR_OCCURRED ");
            let host = Ipv4Addr::LOCALHOST.into();
            let mut proofs = 0;
            assert!(
                !wait_for_playing(&t, host, || {
                    proofs += 1;
                    Ok(true)
                })
                .unwrap()
            );
            assert_eq!(t.calls.get(), 1, "an explicit renderer error ends recovery");
            assert_eq!(proofs, 1);
        }
    }

    #[test]
    fn playing_with_no_reported_error_keeps_the_existing_confirmation_contract() {
        for status in [None, Some(""), Some("OK"), Some("vendor-specific")] {
            let t = Renderer {
                status,
                ..Renderer::new("PLAYING")
            };
            let host = Ipv4Addr::LOCALHOST.into();
            assert!(wait_for_playing(&t, host, || Ok(true)).unwrap());
            assert_eq!(t.calls.get(), 1);
        }
    }

    #[test]
    fn a_changed_identity_prevents_even_the_transport_read() {
        let t = Renderer::new("PLAYING");
        let host = Ipv4Addr::LOCALHOST.into();
        assert!(!wait_for_playing(&t, host, || Ok(false)).unwrap());
        assert_eq!(t.calls.get(), 0);
    }

    #[test]
    fn read_errors_propagate_without_retrying() {
        let t = Renderer::new("PLAYING");
        let host = Ipv4Addr::LOCALHOST.into();
        let result = wait_for_playing(&t, host, || {
            Err(ProtoError::Malformed("proof unavailable".into()))
        });
        assert!(result.is_err());
        assert_eq!(t.calls.get(), 0);
    }

    #[test]
    fn playing_requires_identity_to_match_on_both_sides_of_the_read() {
        for stable in [false, true] {
            let t = Renderer::new("PLAYING");
            let host = Ipv4Addr::LOCALHOST.into();
            let mut proofs = 0;
            let result = wait_for_playing(&t, host, || {
                proofs += 1;
                Ok(stable || proofs == 1)
            });
            assert_eq!(result.unwrap(), stable);
            assert_eq!(proofs, 2);
            assert_eq!(t.calls.get(), 1);
        }
    }
}
