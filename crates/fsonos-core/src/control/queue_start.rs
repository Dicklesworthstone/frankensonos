//! Complete an explicit queue start without replaying completed stages.
//! Source selection, ordered mode, track selection and Play are sent once.
//! Starts confirm endpoint ownership before writing; ordered starts set NORMAL after
//! selecting the queue and before seeking or playing. Dependent writes recheck
//! the retained selection even after acknowledged stages. Ambiguous failures
//! permit read-back only; a confirmed stage advances to the next one rather
//! than resetting the source or seeking again. Ordinary callers receive partial
//! progress after selection. An exhausted feed can retain a definite final
//! Play refusal and revalidate the complete queue on its next stopped event.

use super::source_start::{observe_acknowledged_play, wait_for_playing};
use crate::CoreError;
use crate::topology::read_at;
use fsonos_proto::content::{BrowseFlag, BrowseSnapshot, QUEUE, browse, browse_range_snapshot};
use fsonos_proto::control as soap;
use fsonos_proto::didl::{spotify_track_id, spotify_uri_from_renderer_uri};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::{PlayMode, PlayerId, TransportState};
use std::net::IpAddr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    Load,
    Play,
    ContinueAfterExhaustion,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Source,
    Mode,
    Track,
    Play,
}

#[derive(Clone, Copy)]
enum Retained<'a> {
    None,
    Skip(&'a super::QueueSkip<'a>),
    Selection(&'a super::QueueSelection<'a>),
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Source => "SetAVTransportURI",
            Self::Mode => "SetPlayMode",
            Self::Track => "Seek",
            Self::Play => "Play",
        }
    }
}

pub(super) fn play<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
) -> Result<(), CoreError> {
    start(
        transport,
        host,
        coordinator,
        position,
        false,
        Start::Play,
        Retained::None,
    )
    .map(drop)
}

pub(super) fn selected<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    selection: &super::QueueSelection<'_>,
) -> Result<(), CoreError> {
    start(
        transport,
        host,
        coordinator,
        selection.position,
        false,
        Start::Play,
        Retained::Selection(selection),
    )
    .map(drop)
}

pub(super) fn play_in_order<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    intent: Start,
) -> Result<(), CoreError> {
    start(
        transport,
        host,
        coordinator,
        position,
        true,
        intent,
        Retained::None,
    )
    .map(drop)
}

/// Select a queue slot while stopped. Retain the pre-load revision so a
/// shifted or replaced queue cannot be reported as the requested selection.
pub(super) fn load<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    in_order: bool,
) -> Result<(), CoreError> {
    let offset = position
        .checked_sub(1)
        .ok_or_else(|| ProtoError::Malformed("queue positions start at one".into()))?;
    let before = start(
        transport,
        host,
        coordinator,
        position,
        in_order,
        Start::Load,
        Retained::None,
    )?;
    let loaded = (|| -> Result<bool, ProtoError> {
        Ok(confirmed(
            transport,
            host,
            coordinator,
            position,
            Stage::Track,
            &before,
        )? && matches!(
            soap::get_transport_info(transport, host)?.state,
            TransportState::Paused | TransportState::Stopped
        ) && before == browse_range_snapshot(transport, host, QUEUE, offset, 1)?)
    })();
    match loaded {
        Ok(true) => Ok(()),
        Ok(false) => Err(after_selection(
            "the requested queue slot was not confirmed loaded without playback",
        )),
        Err(error) => Err(after_selection(error)),
    }
}

impl super::QueueSelection<'_> {
    fn snapshot(&self) -> Result<BrowseSnapshot, CoreError> {
        if self.position == 0
            || self.position > self.page.total_matches
            || self.page.number_returned != 1
            || self.page.objects.len() != 1
        {
            return Err(ProtoError::Malformed("invalid retained queue selection".into()).into());
        }
        Ok(BrowseSnapshot {
            objects: self.page.objects.clone(),
            update_id: self.page.update_id,
        })
    }

    fn confirm<T: Transport + ?Sized>(
        &self,
        transport: &T,
        host: IpAddr,
        coordinator: &PlayerId,
        stage: Stage,
    ) -> Result<(), CoreError> {
        let live = super::SourceDestination::read(transport, host, coordinator)?;
        if !self.destination.same_group(&live) {
            return Err(CoreError::TargetChanged(
                "the selected queue's group, endpoint or boot changed".into(),
            ));
        }
        // An explicit selection may begin on radio or an idle source. Once
        // selected, the queue may acquire its own renderer metadata, but its
        // original audience and boot must still match.
        let source_matches = if stage == Stage::Source {
            *self.destination == live
        } else {
            live.is_queue(coordinator)
        };
        if !source_matches {
            return Err(CoreError::TargetChanged(
                "the source changed while the queue selection was prepared".into(),
            ));
        }
        if *self.page
            != browse(
                transport,
                host,
                QUEUE,
                BrowseFlag::DirectChildren,
                self.position - 1,
                1,
            )?
        {
            return Err(CoreError::QueueChanged(
                "the selected queue occurrence or revision changed before playback".into(),
            ));
        }
        Ok(())
    }
}

impl super::QueueSkip<'_> {
    fn matches_target(&self, resource: &str) -> bool {
        match spotify_track_id(self.target_uri) {
            Some(track) => spotify_track_id(resource) == Some(track),
            None => same_track(resource, self.target_uri),
        }
    }

    fn confirm<T: Transport + ?Sized>(
        &self,
        transport: &T,
        host: IpAddr,
        coordinator: &PlayerId,
        before: &BrowseSnapshot,
        review: Review<'_>,
    ) -> Result<(), ProtoError> {
        let Review {
            stage,
            post_source,
            intent,
        } = review;
        if stage == Stage::Source {
            self.destination.confirm(transport, host, coordinator)?;
        } else {
            // Queue selection can legitimately clear the old source metadata.
            // Retain its original audience and boot through the remaining writes.
            let live = super::SourceDestination::read(transport, host, coordinator)?;
            if !self.destination.same_group(&live) || !live.is_queue(coordinator) {
                return Err(ProtoError::Malformed(
                    "the reviewed group or queue source changed during skip".into(),
                ));
            }
        }
        if *before != browse_range_snapshot(transport, host, QUEUE, self.target - 1, 1)? {
            return Err(ProtoError::Malformed(
                "the reviewed queue target changed during skip".into(),
            ));
        }
        // Selecting the queue can reset the cursor. Before that first write,
        // only the original occurrence authorizes leaving the current music.
        // Before Play, the requested successor must be selected instead.
        let expected = match stage {
            Stage::Source => Some((self.current.track, self.current.uri.as_str())),
            Stage::Play => Some((self.target, self.target_uri)),
            Stage::Mode | Stage::Track => post_source.map(|p| (p.track, p.uri.as_str())),
        };
        if let Some((position, uri)) = expected {
            let current = soap::get_position_info(transport, host)?;
            let matches = if stage == Stage::Play {
                self.matches_target(&current.uri)
            } else {
                current.uri == uri || same_track(&current.uri, uri)
            };
            let bookmark_changed = intent == Start::ContinueAfterExhaustion
                && match stage {
                    Stage::Source => current.position_secs != self.current.position_secs,
                    Stage::Mode | Stage::Track => {
                        post_source.is_some_and(|p| p.position_secs != current.position_secs)
                    }
                    Stage::Play => current.position_secs.is_some_and(|seconds| seconds > 0),
                };
            if current.track != position || !matches || bookmark_changed {
                return Err(ProtoError::Malformed(
                    "the selected queue occurrence changed during skip".into(),
                ));
            }
        }
        if intent != Start::ContinueAfterExhaustion
            && stage == Stage::Source
            && soap::get_transport_info(transport, host)?.state != self.transport
        {
            return Err(ProtoError::Malformed(
                "the reviewed playback state changed during skip".into(),
            ));
        }
        if soap::get_media_info(transport, host)?.uri
            != format!("x-rincon-queue:{}#0", coordinator.0)
        {
            return Err(ProtoError::Malformed(
                "the active source changed during skip".into(),
            ));
        }
        if intent == Start::ContinueAfterExhaustion {
            let live = soap::get_transport_info(transport, host)?;
            if live.state != TransportState::Stopped || live.status == "ERROR_OCCURRED" {
                return Err(ProtoError::Malformed(
                    "the exhausted queue is no longer stopped and ready to continue".into(),
                ));
            }
        }
        Ok(())
    }
}

struct Review<'a> {
    stage: Stage,
    post_source: Option<&'a soap::PositionInfo>,
    intent: Start,
}

pub(super) fn reviewed<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    skip: &super::QueueSkip<'_>,
    intent: Start,
) -> Result<(), CoreError> {
    start(
        transport,
        host,
        coordinator,
        skip.target,
        true,
        intent,
        Retained::Skip(skip),
    )
    .map(drop)
}

fn start<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    in_order: bool,
    intent: Start,
    retained: Retained<'_>,
) -> Result<BrowseSnapshot, CoreError> {
    if position == 0 {
        return Err(ProtoError::Malformed("queue positions start at one".into()).into());
    }
    super::require_coordinator(transport, host, coordinator)?;
    // Retain the selected occurrence before changing the source. A later
    // read must not silently adopt a replacement queue at the same position.
    let before = match retained {
        Retained::Selection(selection) => selection.snapshot()?,
        _ => browse_range_snapshot(transport, host, QUEUE, position - 1, 1)?,
    };
    let skip = match retained {
        Retained::Skip(skip) => Some(skip),
        _ => None,
    };
    let [item] = before.objects.as_slice() else {
        return Err(ProtoError::Malformed("the requested queue slot is absent".into()).into());
    };
    if item
        .res
        .as_ref()
        .is_none_or(|res| res.uri.trim().is_empty() || res.uri == "NOT_IMPLEMENTED")
    {
        return Err(ProtoError::Malformed("the queue slot has no identity".into()).into());
    }
    if let Some(skip) = skip
        && (!skip.destination.is_queue(coordinator)
            || before.update_id != skip.update_id
            || item
                .res
                .as_ref()
                .is_none_or(|res| !skip.matches_target(&res.uri)))
    {
        return Err(ProtoError::Malformed("the reviewed DJ queue target changed".into()).into());
    }
    // The bounded queue read can outlive the endpoint's group membership.
    // A mismatch before our first write may still use ordinary target recovery.
    super::require_coordinator(transport, host, coordinator)?;
    let mut post_source = None;
    for stage in [Stage::Source, Stage::Mode, Stage::Track, Stage::Play] {
        if (stage == Stage::Mode && !in_order) || (stage == Stage::Play && intent == Start::Load) {
            continue;
        }
        if stage != Stage::Source {
            require_previous_stage(
                transport,
                host,
                coordinator,
                position,
                stage,
                &before,
                in_order,
            )?;
        }
        if let Retained::Selection(selection) = retained {
            selection
                .confirm(transport, host, coordinator, stage)
                .map_err(|error| {
                    if stage == Stage::Source {
                        error
                    } else {
                        after_selection(error)
                    }
                })?;
        }
        if let Some(skip) = skip {
            skip.confirm(
                transport,
                host,
                coordinator,
                &before,
                Review {
                    stage,
                    post_source: post_source.as_ref(),
                    intent,
                },
            )
            .map_err(|error| {
                if stage == Stage::Source {
                    CoreError::from(error)
                } else {
                    after_selection(error)
                }
            })?;
        }
        let result = match stage {
            Stage::Source => soap::play_from_queue(transport, host, coordinator),
            Stage::Mode => soap::set_normal_play_mode(transport, host),
            Stage::Track => soap::seek_track(transport, host, position),
            Stage::Play => soap::play(transport, host),
        };
        if let Err(error) = result {
            // Each ambiguous reply needs evidence for its own stage. Mode
            // recovery reads the setting explicitly; being on the queue or
            // already playing cannot prove NORMAL. Definite faults stop here.
            if matches!(
                &error,
                ProtoError::Network { .. } | ProtoError::Malformed(_)
            ) && confirmed(transport, host, coordinator, position, stage, &before)
                .unwrap_or(false)
            {
                if let Retained::Selection(selection) = retained {
                    // A read-back after an uncertain source write observes the
                    // selected queue, even when that write was the first stage.
                    selection
                        .confirm(transport, host, coordinator, Stage::Track)
                        .map_err(after_selection)?;
                }
                tracing::warn!(
                    action = stage.name(),
                    cause = %error,
                    "queue start stage confirmed by read-back; command not replayed"
                );
            } else {
                // Preserve the original failure and never execute a later
                // stage without proof. A read failure is not permission to
                // retry a mutation or roll playback back.
                // A definite final Play refusal left the successor selected.
                // The exhausted feed owns a durable cursor and must prove the
                // stopped queue again before continuing on a later event.
                let refused_restart = intent == Start::ContinueAfterExhaustion
                    && stage == Stage::Play
                    && matches!(&error, ProtoError::SoapFault { .. });
                // A skip may already have reset the selected occurrence in
                // its first source write. An unconfirmed reply must retire the
                // feed, while a definite refusal remains a retryable error.
                let unconfirmed_skip = skip.is_some()
                    && matches!(
                        &error,
                        ProtoError::Network { .. } | ProtoError::Malformed(_)
                    );
                return Err(if stage == Stage::Source && unconfirmed_skip {
                    uncertain_skip_source(error)
                } else if stage == Stage::Source
                    && matches!(retained, Retained::Selection(_))
                    && matches!(
                        &error,
                        ProtoError::Network { .. } | ProtoError::Malformed(_)
                    )
                {
                    CoreError::Uncertain(format!(
                        "queue source selection was not confirmed: {error}; the write may have \
                         completed and was not repeated; read the current source and queue"
                    ))
                } else if stage == Stage::Source || refused_restart {
                    error.into()
                } else {
                    after_selection(error)
                });
            }
        } else if stage == Stage::Play {
            observe_acknowledged_play(transport, host)?;
        }
        if stage == Stage::Source
            && let Some(skip) = skip
        {
            // Queue reselection can unselect, reset to the first track, or
            // retain the old occurrence. Do not adopt another listener's seek.
            let selected = soap::get_position_info(transport, host).map_err(after_selection)?;
            if selected.track > 1
                && (selected.track != skip.current.track
                    || !same_track(&selected.uri, &skip.current.uri))
            {
                return Err(after_selection("the cursor moved during queue reselection"));
            }
            post_source = Some(selected);
        }
        if intent == Start::Load {
            let inactive = (|| -> Result<bool, ProtoError> {
                let selected = if stage == Stage::Mode {
                    fsonos_proto::play_mode::get_play_mode(transport, host)? == PlayMode::Normal
                } else {
                    confirmed(transport, host, coordinator, position, stage, &before)?
                };
                Ok(selected
                    && matches!(
                        soap::get_transport_info(transport, host)?.state,
                        TransportState::Paused | TransportState::Stopped
                    ))
            })();
            match inactive {
                Ok(true) => {}
                Ok(false) => {
                    return Err(after_selection(format!(
                        "{} did not establish the requested inactive queue state",
                        stage.name()
                    )));
                }
                Err(error) => return Err(after_selection(error)),
            }
        }
    }
    Ok(before)
}

/// An acknowledgement proves a completed write, not continued ownership of
/// the source. Bind each dependent write to the retained selection and stage.
fn require_previous_stage<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    next: Stage,
    before: &BrowseSnapshot,
    in_order: bool,
) -> Result<(), CoreError> {
    let previous = match next {
        Stage::Mode => Stage::Source,
        Stage::Track if in_order => Stage::Mode,
        Stage::Track => Stage::Source,
        Stage::Play => Stage::Track,
        Stage::Source => return Ok(()),
    };
    let current = (|| {
        if in_order
            && matches!(next, Stage::Track | Stage::Play)
            && fsonos_proto::play_mode::get_play_mode(transport, host)? != PlayMode::Normal
        {
            return Ok(false);
        }
        // An acknowledged mode write need not leave playback stopped: a
        // native queue reselection may remain active or transitioning. Only
        // ambiguous mode replies need the stricter stopped/stable proof.
        let proof = if previous == Stage::Mode {
            Stage::Source
        } else {
            previous
        };
        confirmed(transport, host, coordinator, position, proof, before)
    })();
    match current {
        Ok(true) => Ok(()),
        Ok(false) => Err(after_selection(
            "the source, queue, coordinator or completed stage changed",
        )),
        Err(error) => Err(after_selection(error)),
    }
}

fn after_selection(error: impl std::fmt::Display) -> CoreError {
    CoreError::Uncertain(format!(
        "queue source selection completed but the requested playback state was not confirmed: \
         {error}; completed writes were not replayed; read the current queue before trying again"
    ))
}

fn uncertain_skip_source(error: impl std::fmt::Display) -> CoreError {
    CoreError::Uncertain(format!(
        "DJ skip source selection was not confirmed: {error}; the write may have completed \
         and was not repeated; inspect the current source and queue before trying again"
    ))
}

/// Check only the state promised by this stage. Reads are bounded, and no
/// mutation is retried. This is an observed result, not a transaction with
/// other controllers: later user changes remain possible.
fn confirmed<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    stage: Stage,
    before: &BrowseSnapshot,
) -> Result<bool, ProtoError> {
    let own_queue = format!("x-rincon-queue:{}#0", coordinator.0);
    if soap::get_media_info(transport, host)?.uri != own_queue {
        return Ok(false);
    }
    if !crate::topology::coordinator_at(&read_at(transport, host, coordinator)?, host, coordinator)?
    {
        return Ok(false);
    }
    if stage == Stage::Source {
        return Ok(
            *before == browse_range_snapshot(transport, host, QUEUE, position - 1, 1)?
                && soap::get_media_info(transport, host)?.uri == own_queue,
        );
    }
    // Keep the original pre-selection revision through every observation,
    // including ordinary acknowledged stages and lost-reply recovery.
    let [item] = before.objects.as_slice() else {
        return Ok(false);
    };
    let Some(resource) = &item.res else {
        return Ok(false);
    };
    if stage == Stage::Mode {
        if resource.uri.trim().is_empty() || resource.uri == "NOT_IMPLEMENTED" {
            return Ok(false);
        }
        return mode_confirmed(transport, host, coordinator, position, before);
    }
    let unchanged = || {
        let current = soap::get_position_info(transport, host)?;
        if current.track != position || !same_track(&current.uri, &resource.uri) {
            return Ok(false);
        }
        if soap::get_media_info(transport, host)?.uri != own_queue {
            return Ok(false);
        }
        let topology = read_at(transport, host, coordinator)?;
        if !crate::topology::coordinator_at(&topology, host, coordinator)? {
            return Ok(false);
        }
        // Topology reads can outlive a listener's source or occurrence
        // selection. Bracket that read before allowing the dependent write;
        // elapsed playback time is deliberately not part of identity.
        if *before != browse_range_snapshot(transport, host, QUEUE, position - 1, 1)? {
            return Ok(false);
        }
        let current = soap::get_position_info(transport, host)?;
        Ok(current.track == position
            && same_track(&current.uri, &resource.uri)
            && soap::get_media_info(transport, host)?.uri == own_queue)
    };
    if stage == Stage::Play {
        wait_for_playing(transport, host, unchanged)
    } else {
        unchanged()
    }
}

/// Seek has not been sent yet. Confirm NORMAL against the still-stopped
/// selected queue, not against a target position we have not selected. Retain
/// the original read-back revision and current occurrence across these reads.
/// This observes the requested result; it cannot attribute it to a controller
/// or detect a change completed before the first read or after the last one.
fn mode_confirmed<T: Transport + ?Sized>(
    transport: &T,
    host: IpAddr,
    coordinator: &PlayerId,
    position: u32,
    before: &BrowseSnapshot,
) -> Result<bool, ProtoError> {
    let current = soap::get_position_info(transport, host)?;
    if current.track == 0
        || current.uri.trim().is_empty()
        || current.uri == "NOT_IMPLEMENTED"
        || soap::get_transport_info(transport, host)?.state != TransportState::Stopped
        || fsonos_proto::play_mode::get_play_mode(transport, host)? != PlayMode::Normal
    {
        return Ok(false);
    }
    // An owner's seek, including one within the same track, invalidates the
    // observation. Do not reset or play over that change to finish our start.
    let after = soap::get_position_info(transport, host)?;
    if current.track != after.track
        || current.position_secs != after.position_secs
        || !same_track(&current.uri, &after.uri)
        || *before != browse_range_snapshot(transport, host, QUEUE, position - 1, 1)?
    {
        return Ok(false);
    }
    let own_queue = format!("x-rincon-queue:{}#0", coordinator.0);
    Ok(
        crate::topology::coordinator_at(
            &read_at(transport, host, coordinator)?,
            host,
            coordinator,
        )? && soap::get_media_info(transport, host)?.uri == own_queue
            && fsonos_proto::play_mode::get_play_mode(transport, host)? == PlayMode::Normal
            && soap::get_transport_info(transport, host)?.state == TransportState::Stopped,
    )
}

fn same_track(actual: &str, expected: &str) -> bool {
    if actual.is_empty() || expected.is_empty() {
        return false;
    }
    match (
        spotify_uri_from_renderer_uri(actual),
        spotify_uri_from_renderer_uri(expected),
    ) {
        (Some(actual), Some(expected)) => actual == expected,
        _ => actual == expected,
    }
}
