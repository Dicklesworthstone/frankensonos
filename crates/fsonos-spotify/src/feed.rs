//! Keeping a coordinator's queue fed with whole works.
//!
//! The DJ plans [`PlannedWork`](crate::dj::PlannedWork)s; [`QueueFeed`] puts
//! them on the speakers. A work's movements go onto the queue together and in
//! order — never part of one by choice — appended after whatever the queue
//! already holds, so the owner's own queue is left alone. The feed keeps
//! [`QueueFeed::lookahead`] more works queued beyond the one playing: when
//! playback enters the last queued work it tops the queue up, so a finishing
//! work always has a successor waiting.
//!
//! It is driven by the coordinator's playback state, which the daemon folds
//! from GENA AVTransport events (`fsonos_core::events` / `playback`).
//! [`QueueFeed::on_playback`] checks the playing track and the queue's length
//! against its model of the queue — re-reading the queue when the owner has
//! inserted, removed or replaced items, and stepping aside when none of the
//! DJ's works is left on it — records each new DJ track once, and tops up. A
//! rejected top-up is retried after reconciling the queue; a work that only
//! partly made it onto the queue is completed in place. A lost enqueue reply
//! is accepted only when read-back confirms exactly the intended insertion.
//! An indeterminate write relinquishes automatic feeding, without stopping
//! the music: replaying that write could duplicate a movement.
//! [`QueueFeed::skip`] re-reads the queue and skips the rest of the current
//! work; [`QueueFeed::stop`] stops owned playback and releases management.
//! Played works stay where they are until
//! the queue grows past [`DjConfig::trim_queue_at`]; then the long-played
//! ones come off it, so a DJ left on for days never fills the queue.
//!
//! A running feed outlives its process as a [`FeedSnapshot`]: the daemon
//! saves one per feed and, restarted, [`QueueFeed::restore`]s them. A
//! restored feed checks the queue against its works at the first playback
//! event, and steps aside if none is left (the owner cleared or replaced
//! the queue meanwhile).
//!
//! Synchronous and generic over the proto `Transport` and the core `Store`, so
//! the daemon drives it from its event loop and tests drive it against
//! `fsonos-sim` over real localhost sockets.

use std::net::IpAddr;

use chrono::{DateTime, FixedOffset};

use fsonos_core::playback::PlayerPlayback;
use fsonos_core::store::{Store, StoreError};
use fsonos_core::{CoreError, HouseholdState, control, moving};
use fsonos_proto::content::{QUEUE, browse_all};
use fsonos_proto::didl::{SpotifyRenderParams, spotify_track_id};
use fsonos_proto::soap::{self, AV_TRANSPORT};
use fsonos_proto::{ProtoError, Transport};
use fsonos_types::PlayerId;
use serde::{Deserialize, Serialize};

use crate::dj::{
    DjConfig, PickContext, PickReason, PlayRecord, Rng, UnavailableTrack, WorkPool, pick_next,
};
use crate::feedback::FeedbackModel;
use crate::rehearse::{Rehearsed, Span, rehearse};
use crate::steer::Steer;

/// A DJ claim names a Spotify track. Other queue resources belong to the listener,
/// even when their URL path or query contains an encoded Spotify URI.
fn queue_track_uri(value: &str) -> Option<String> {
    spotify_track_id(value).map(|id| format!("spotify:track:{id}"))
}

mod catalog;
mod enqueue;
pub use catalog::CatalogReceipt;
mod history;
mod loading;
mod mode;
mod readiness;
mod reconcile;
mod recovery;
mod render;
use render::add_movement;
mod stop;
pub use recovery::{RecoveryBudget, RecoveryNotice};

/// Owned read-only inputs for a preview, separate from a live feed's RNG,
/// queue ownership and recovery state. Several can share a virtual clock.
pub struct RehearsalInput {
    pub history: Vec<PlayRecord>,
    pub elsewhere: Vec<PlayRecord>,
    pub unavailable: Vec<UnavailableTrack>,
    pub config: DjConfig,
}
mod navigation {
    //! Follow a listener back through the retained DJ queue without mistaking an
    //! old event for a new seek. Queue positions are checked against the player
    //! before they can bring a previously played work back into the active set.

    use fsonos_proto::Transport;
    use fsonos_proto::content::{QUEUE, browse_range_snapshot};
    use fsonos_proto::control::{get_media_info, get_position_info, get_transport_info};
    use fsonos_proto::topology::get_zone_group_state;

    use super::{FeedError, QueueFeed, Speakers, host_of, queue_track_uri};

    impl QueueFeed {
        pub(super) fn moves_back_to(&self, position: Option<u32>) -> bool {
            position
                .zip(self.playing)
                .is_some_and(|(position, previous)| position < previous)
        }
    }

    /// Buffered events can name an earlier track even though the player has
    /// already moved on. Check both the occurrence (not just the Spotify URI)
    /// and the active source. A temporary announcement must not be interrupted.
    /// These are read-before-write checks, not an atomic device transaction.
    pub(super) fn is_current<T: Transport + ?Sized>(
        at: &Speakers<'_, T>,
        position: Option<u32>,
        uri: Option<&str>,
    ) -> Result<bool, FeedError> {
        let Some(position) = position.filter(|position| *position > 0) else {
            return Ok(false);
        };
        let Some(uri) = uri.filter(|uri| !uri.is_empty()) else {
            return Ok(false);
        };
        let host = host_of(at)?;
        let own_queue = format!("x-rincon-queue:{}#0", at.coordinator.0);
        if get_media_info(at.transport, host)?.uri != own_queue {
            return Ok(false);
        }
        let current = get_position_info(at.transport, host)?;
        if current.track != position || !same_track(uri, &current.uri) {
            return Ok(false);
        }
        Ok(get_media_info(at.transport, host)?.uri == own_queue)
    }

    fn same_track(expected: &str, actual: &str) -> bool {
        expected == actual || super::recovery::same_track(expected, actual)
    }

    pub(super) struct SkipOrigin {
        pub(super) destination: fsonos_core::control::SourceDestination,
        pub(super) current: fsonos_proto::control::PositionInfo,
        pub(super) transport: fsonos_types::TransportState,
        pub(super) revision: u32,
    }

    /// A skip is an explicit request to advance the DJ, not permission to
    /// replace whatever source or queue the owner selected since the last event.
    /// Read into a clone so a failed prerequisite never publishes half a model.
    pub(super) fn prepare_skip<T: Transport + ?Sized>(
        feed: &mut QueueFeed,
        at: &Speakers<'_, T>,
    ) -> Result<SkipOrigin, FeedError> {
        let host = host_of(at)?;
        let own_queue = format!("x-rincon-queue:{}#0", at.coordinator.0);
        let before = browse_range_snapshot(at.transport, host, QUEUE, 0, 1)?;
        // A rejected later observation must still leave the old cache invalid.
        feed.queue_len = None;
        let destination =
            fsonos_core::control::SourceDestination::read(at.transport, host, at.coordinator)?;
        let mut reconciled = feed.clone();
        let queue = reconciled.resync(at)?;
        if !reconciled.is_active() {
            let after = browse_range_snapshot(at.transport, host, QUEUE, 0, 1)?;
            destination.confirm(at.transport, host, at.coordinator)?;
            if before == after {
                feed.release();
            }
            return Err(FeedError::Inactive);
        }
        if get_media_info(at.transport, host)?.uri != own_queue {
            // Preserve a temporary announcement's retained queue. If clearing
            // the queue also cleared its source, still relinquish the session.
            if reconciled.queued.is_empty() && reconciled.played.is_empty() {
                let after = browse_range_snapshot(at.transport, host, QUEUE, 0, 1)?;
                if before == after {
                    feed.release();
                } else {
                    feed.queue_len = None;
                }
            }
            return Err(FeedError::Inactive);
        }
        let current = if queue.is_empty() {
            None
        } else {
            Some(get_position_info(at.transport, host)?)
        };
        let topology = get_zone_group_state(at.transport, host)?;
        let after = browse_range_snapshot(at.transport, host, QUEUE, 0, 1)?;
        if before != after
            || !topology
                .groups
                .iter()
                .any(|group| group.coordinator == *at.coordinator)
            || get_media_info(at.transport, host)?.uri != own_queue
        {
            // A concurrent edit is not a coherent replacement. Keep ownership
            // provisional and force the next event to read the queue again.
            feed.queue_len = None;
            return Err(FeedError::Inactive);
        }
        if reconciled.queued.is_empty() && reconciled.played.is_empty() {
            feed.release();
            return Err(FeedError::Inactive);
        }
        let Some(current) = current else {
            return Err(FeedError::Inactive);
        };
        let index = current
            .track
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok());
        let source = queue_track_uri(&current.uri);
        // Non-Spotify items belong to the owner, but can still be skipped to a
        // waiting DJ work. A missing track or a changed Spotify occurrence is
        // not evidence on which to seek or enqueue.
        if current.uri.is_empty()
            || index
                .and_then(|index| queue.get(index))
                .map(Option::as_deref)
                != Some(source.as_deref())
        {
            feed.queue_len = None;
            return Err(FeedError::Inactive);
        }
        reconciled.restore_played_from(current.track);
        if reconciled.queued.is_empty() {
            // Only already-past remnants are left. No DJ work is current or
            // waiting, so skip must not create a new session behind the owner.
            feed.release();
            return Err(FeedError::Inactive);
        }
        reconciled.playing = Some(current.track);
        let transport = get_transport_info(at.transport, host)?.state;
        destination.confirm(at.transport, host, at.coordinator)?;
        *feed = reconciled;
        Ok(SkipOrigin {
            destination,
            current,
            transport,
            revision: after.update_id,
        })
    }
}
mod trim;

/// Where the feed plays: the transport, the households' state, and the group
/// coordinator it feeds.
pub struct Speakers<'a, T: ?Sized> {
    pub transport: &'a T,
    pub households: &'a [HouseholdState],
    pub coordinator: &'a PlayerId,
}

/// What the DJ plans from right now.
#[derive(Debug, Clone, Copy)]
pub struct Planning<'a> {
    pub pool: &'a WorkPool,
    /// Account/catalog observation that supplied `pool`. When present, every
    /// append rechecks it after speaker preflight, including renderer retries.
    pub catalog: Option<&'a CatalogReceipt>,
    pub steer: Option<&'a Steer>,
    /// The owner's feedback, decayed to now.
    pub feedback: Option<&'a FeedbackModel>,
    /// Unix seconds, stamped by the caller.
    pub now: i64,
    /// Local hour 0–23, for the time-of-day energy target.
    pub local_hour: Option<u8>,
    /// What the house's other DJ feeds play now or have queued
    /// ([`QueueFeed::on_or_ahead`]): with the other rooms' recorded plays it
    /// cools a work here as if heard ([`PickContext::elsewhere`]).
    pub queued_elsewhere: &'a [PlayRecord],
}

#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    #[error(
        "the Spotify account or library changed after the DJ selected this music, or current \
         content settings exclude it; \
         no further music was appended from that selection"
    )]
    CatalogChanged,
    #[error("the DJ has nothing to play: the library cache holds no tracks it can play")]
    EmptyPool,
    /// The library has works, but the preferences keep every one out.
    #[error("the DJ may play nothing in the library: {0}")]
    NothingAllowed(String),
    #[error(
        "the remaining matching recordings recently failed on this speaker; \
         new selections wait for a renderer retry in {retry_after_secs} s"
    )]
    TemporarilyUnavailable { retry_after_secs: u64 },
    #[error(
        "this group has no usable Spotify renderer settings: play a Spotify track here \
         with the Sonos app, or add a track to its Sonos favorites, then try again"
    )]
    NoRenderParams,
    #[error(
        "the DJ isn't running on this zone (stopped, or the queue was cleared or replaced): \
         start it again"
    )]
    Inactive,
    /// The add may have succeeded, but read-back could not establish its
    /// outcome. Automatic feeding stops without changing existing playback.
    #[error("the enqueue outcome is uncertain; automatic feeding has stopped: {0}")]
    UncertainEnqueue(String),
    /// Automatic recovery could not safely continue. Release management
    /// without stopping, clearing or undoing the speaker's current state.
    #[error("automatic DJ playback recovery stopped: {0}")]
    RecoveryStopped(String),
    /// Durable admission failed before any recovery mutation. The feed keeps
    /// its ownership and unused attempt budget so the caller can retry later.
    #[error("automatic DJ playback recovery could not be saved: {0}")]
    RecoveryCheckpoint(String),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Proto(#[from] ProtoError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One movement of a queued work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Movement {
    /// `spotify:track:` URI.
    pub uri: String,
    pub title: String,
    /// Where it sits on the queue; `None` if it isn't there (not added yet,
    /// or removed by the owner).
    pub position: Option<u32>,
    /// Whether the feed has added it (a failed top-up can leave some unadded).
    pub added: bool,
}

/// One of the DJ's works on the coordinator's queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedWork {
    pub title: String,
    pub composer: String,
    pub work_key: String,
    /// In playing order.
    pub movements: Vec<Movement>,
    /// Why the DJ chose it.
    pub reason: PickReason,
}

impl QueuedWork {
    /// Queue position of its first movement on the queue.
    #[must_use]
    pub fn first(&self) -> Option<u32> {
        self.movements.iter().find_map(|m| m.position)
    }

    /// Queue position of its last movement on the queue.
    #[must_use]
    pub fn last(&self) -> Option<u32> {
        self.movements.iter().rev().find_map(|m| m.position)
    }

    /// Every movement has been added.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.movements.iter().all(|m| m.added)
    }

    /// Opening position when every accepted movement still occupies its exact
    /// consecutive slot. Only an unadded suffix may be completed by a skip.
    fn intact_prefix(&self) -> Option<u32> {
        let first = self.movements.first()?.position.filter(|&p| p > 0)?;
        let prefix = self.movements.iter().take_while(|m| m.added).count();
        (prefix > 0
            && self.movements[..prefix].iter().enumerate().all(|(i, m)| {
                u32::try_from(i).ok().and_then(|i| first.checked_add(i)) == m.position
                    && m.position.is_some()
            })
            && self.movements[prefix..]
                .iter()
                .all(|m| !m.added && m.position.is_none()))
        .then_some(first)
    }

    #[must_use]
    pub fn contains(&self, position: u32) -> bool {
        self.track_at(position).is_some()
    }

    /// The movement at a queue position, if it is one of this work's.
    #[must_use]
    pub fn track_at(&self, position: u32) -> Option<&str> {
        self.movements
            .iter()
            .find(|m| m.position == Some(position))
            .map(|m| m.uri.as_str())
    }

    /// Its movements' URIs, in order.
    #[must_use]
    pub fn tracks(&self) -> Vec<&str> {
        self.movements.iter().map(|m| m.uri.as_str()).collect()
    }
}

/// A DJ session's hold on one coordinator's queue.
#[derive(Debug, Clone)]
pub struct QueueFeed {
    /// The zone plays are recorded under: the coordinator's id.
    zone: String,
    /// Zones the feed recorded under before the music moved, oldest first:
    /// their plays still count against repeats.
    earlier: Vec<String>,
    config: DjConfig,
    rng: Rng,
    /// Whole works kept queued beyond the one playing (at least 1).
    pub lookahead: usize,
    /// Started, and neither stopped nor let go.
    active: bool,
    /// Silent preparation waits for a fresh owned Playing observation or an
    /// explicit start/skip before automatic playback may continue.
    suspended: bool,
    /// The DJ's works from the current one on, in queue order.
    queued: Vec<QueuedWork>,
    /// The DJ's works already played and still on the queue, in queue
    /// order, until they are trimmed off it.
    played: Vec<QueuedWork>,
    /// The queue position last seen playing (or jumped to).
    playing: Option<u32>,
    /// The last play recorded: (position, URI), so repeated events for one
    /// track record it once. It moves with the track when the queue shifts.
    recorded: Option<(u32, String)>,
    /// How long the feed believes the queue is; an event reporting another
    /// length means the queue changed under it.
    queue_len: Option<u32>,
    /// Exact-position evidence for the current live native queue generation.
    /// Never restored from disk or transferred to another coordinator.
    queue_continuity: Option<enqueue::Continuity>,
    /// Why the last trim failed, until it is taken.
    trim_error: Option<String>,
    /// The queue's end when it ran dry, until the feed plays on past it
    /// ([`Self::dry`]).
    dry_end: Option<u32>,
    /// Whether `playing` is where the feed itself jumped (a start, a skip,
    /// playing on past a dry queue), with no event saying so since.
    jumped: bool,
    recovery: RecoveryBudget,
    recovery_notice: Option<RecoveryNotice>,
    /// Whether the last playback observation passed the feed's ownership
    /// checks. This is transient evidence, never restored from a saved feed.
    accepted_playback: bool,
}

/// What a running feed knows of its queue, to carry it across a restart
/// ([`QueueFeed::snapshot`], [`QueueFeed::restore`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSnapshot {
    /// The coordinator it feeds (and records plays under).
    pub zone: String,
    pub earlier: Vec<String>,
    pub lookahead: usize,
    pub queued: Vec<QueuedWork>,
    pub playing: Option<u32>,
    pub recorded: Option<(u32, String)>,
    /// A silently prepared scene remains silent across daemon restarts.
    /// Legacy feeds retain their ordinary automatic continuation behavior.
    #[serde(default)]
    pub suspended: bool,
    /// Works already played and still on the queue (none in a feed saved
    /// before the DJ trimmed its queue).
    #[serde(default)]
    pub played: Vec<QueuedWork>,
    /// Bound renderer-error recovery even across a daemon restart.
    #[serde(default)]
    pub recovery: RecoveryBudget,
    /// The exhausted queue's original end while refilling or starting its
    /// successor. This is a retry cursor, not permission to play: fresh queue,
    /// source, occurrence and group observations must still confirm it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_end: Option<u32>,
}

impl QueueFeed {
    #[must_use]
    pub fn new(coordinator: &PlayerId, config: DjConfig, seed: u64) -> Self {
        Self {
            zone: coordinator.0.clone(),
            earlier: Vec::new(),
            config,
            rng: Rng::new(seed),
            lookahead: 1,
            active: false,
            suspended: false,
            queued: Vec::new(),
            played: Vec::new(),
            playing: None,
            recorded: None,
            queue_len: None,
            queue_continuity: None,
            trim_error: None,
            dry_end: None,
            jumped: false,
            recovery: RecoveryBudget::default(),
            recovery_notice: None,
            accepted_playback: false,
        }
    }

    /// The feed as it stands, if it is running.
    #[must_use]
    pub fn snapshot(&self) -> Option<FeedSnapshot> {
        self.active.then(|| FeedSnapshot {
            zone: self.zone.clone(),
            earlier: self.earlier.clone(),
            lookahead: self.lookahead,
            queued: self.queued.clone(),
            playing: self.playing,
            recorded: self.recorded.clone(),
            suspended: self.suspended,
            played: self.played.clone(),
            recovery: self.recovery.clone(),
            dry_end: self.dry_end,
        })
    }

    /// A running feed again, from `snapshot`. It doesn't know the queue's
    /// length, so its first playback event re-reads the queue: works still
    /// there are fed on, and with none left it lets go. An in-flight renderer
    /// recovery is never resumed: its command may have reached the speaker
    /// before the process stopped, so that restored feed remains inactive.
    #[must_use]
    pub fn restore(snapshot: FeedSnapshot, config: DjConfig, seed: u64) -> Self {
        let active = !snapshot.recovery.in_flight();
        Self {
            zone: snapshot.zone,
            earlier: snapshot.earlier,
            config,
            rng: Rng::new(seed),
            lookahead: snapshot.lookahead,
            active,
            suspended: snapshot.suspended,
            queued: snapshot.queued,
            played: snapshot.played,
            playing: snapshot.playing,
            recorded: snapshot.recorded,
            queue_len: None,
            queue_continuity: None,
            trim_error: None,
            dry_end: snapshot.dry_end,
            jumped: false,
            recovery: snapshot.recovery,
            recovery_notice: None,
            accepted_playback: false,
        }
    }

    /// Why the last trim of the queue failed, if it did, once: the feed
    /// tops up anyway and tries the trim again on the next track.
    pub fn take_trim_error(&mut self) -> Option<String> {
        self.trim_error.take()
    }

    /// The latest move past a renderer failure, once, for the action log.
    pub fn take_recovery_notice(&mut self) -> Option<RecoveryNotice> {
        self.recovery_notice.take()
    }

    /// Whether the latest [`Self::on_playback`] accepted its observation for
    /// listening feedback. Ignored stale events and failed ownership checks
    /// cannot teach taste. A later refill failure does not invalidate an
    /// already accepted observation. Starts and restored feeds carry no such
    /// evidence until their next playback observation.
    #[must_use]
    pub fn accepted_playback(&self) -> bool {
        self.accepted_playback
    }

    /// The coordinator it feeds.
    #[must_use]
    pub fn coordinator(&self) -> PlayerId {
        PlayerId(self.zone.clone())
    }

    /// The DJ's works on the queue, the current one first.
    #[must_use]
    pub fn queued(&self) -> &[QueuedWork] {
        &self.queued
    }

    /// The work playing now, if the queue is on one of the DJ's movements.
    #[must_use]
    pub fn current(&self) -> Option<&QueuedWork> {
        let at = self.playing?;
        self.queued.iter().find(|w| w.contains(at))
    }

    /// Feed `coordinator`'s group from here on, recording its plays there:
    /// the music moved with its queue (`fsonos_core::moving`).
    pub fn rekey(&mut self, coordinator: &PlayerId) {
        if coordinator.0 == self.zone {
            return;
        }
        let old = std::mem::replace(&mut self.zone, coordinator.0.clone());
        self.earlier.retain(|z| *z != old && *z != self.zone);
        self.earlier.push(old);
        self.queue_continuity = None;
        self.invalidate_queue();
    }

    /// Whether the feed is running: started, not stopped, and not let go
    /// because the owner cleared or replaced the queue.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// A queue notification (or lost event coverage) invalidates the feed's
    /// cached positions even when playback and queue length did not change.
    /// The next queue playback observation reconciles a complete, consistent
    /// Browse before trimming, completing or adding works. This makes no
    /// speaker requests and retains ownership until that read succeeds.
    /// An exhausted queue's original end remains a retry cursor: automatic
    /// restart still requires fresh, exact queue and playback evidence.
    pub fn invalidate_queue(&mut self) {
        self.queue_len = None;
        self.accepted_playback = false;
    }

    fn lookahead(&self) -> usize {
        self.lookahead.max(1)
    }

    /// Start (or, after a failure, resume starting): queue the first work and
    /// `lookahead` more, and play from the first. Repeating a start on an owned
    /// playing or paused queue continues its current movement without seeking.
    /// Returns the queued works, beginning with the current one.
    /// A start that fails with none of its works on the queue lets go: it
    /// owns nothing there, and running on would fill the queue on some later
    /// playback event, days after the owner saw the start fail.
    pub fn start<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
    ) -> Result<&[QueuedWork], FeedError> {
        if let Err(e) = self.begin(at, plan, store, true) {
            if self.queued.is_empty() && self.played.is_empty() {
                self.release();
            }
            return Err(e);
        }
        self.suspended = false;
        Ok(&self.queued)
    }

    fn begin<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        autoplay: bool,
    ) -> Result<(), FeedError> {
        self.accepted_playback = false;
        // An explicit start is the owner's decision to try this session anew.
        self.recovery = RecoveryBudget::default();
        let continuation = if self.active {
            // Resuming: the queue and current movement may have changed since
            // the last event, including a seek back into a retained work.
            self.resync(at)?;
            let continuation = if autoplay {
                mode::continuation(self, at)
            } else {
                mode::loading_continuation(self, at)
            };
            if continuation.is_err() {
                self.invalidate_queue();
            }
            continuation?
        } else {
            self.release();
            None
        };
        if let Some(selected) = &continuation {
            self.place_current(selected.position);
        }
        if !autoplay {
            self.suspend();
            control::pause_confirmed(at.transport, at.households, at.coordinator)?;
        }
        // An explicit start authorizes a new set even if reconciliation
        // relinquished every old occurrence. Automatic callers stay released.
        self.active = true;
        let mut proof = enqueue::Batch::new(at.coordinator).retaining(
            self.queue_continuity.clone(),
            self.played.is_empty() && self.queued.is_empty(),
        );
        self.finish_partial(at, store, plan, &mut proof)?;
        let want = 1 + self.lookahead();
        if self.queued.len() < want {
            self.enqueue(at, plan, store, want - self.queued.len(), &mut proof)?;
        }
        if let Some(selected) = continuation {
            let result = if autoplay {
                mode::resume(self, at, &selected)
            } else {
                loading::hold(self, at, &selected)
            };
            if let Err(error) = result {
                self.invalidate_queue();
                return Err(error);
            }
        } else {
            let first = self.queued[0]
                .first()
                .expect("a queued work has a queued movement");
            if autoplay {
                mode::start(at, first)?;
            } else {
                control::load_queue_from_in_order(
                    at.transport,
                    at.households,
                    at.coordinator,
                    first,
                )?;
            }
            self.playing = Some(first);
            self.jumped = true;
        }
        Ok(())
    }

    /// Fold in the coordinator's latest playback state (after a GENA event).
    /// Re-read the queue when the playing track isn't where the feed expects
    /// it or the queue's length changed (the owner inserted, removed or
    /// replaced items); let go if the owner cleared or replaced the queue;
    /// record a new DJ track once; and keep `lookahead` works queued beyond
    /// the current one — retrying a top-up that failed before. Returns how
    /// many works it queued. The owner's own items are left alone.
    pub fn on_playback<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        playback: &PlayerPlayback,
    ) -> Result<usize, FeedError> {
        self.on_playback_with_recovery_checkpoint(at, plan, store, playback, &mut |_| Ok(()))
    }

    /// Handle playback with durable admission for automatic renderer recovery.
    /// The checkpoint receives the reserved attempt and an in-flight marker
    /// after live validation, before any SetPlayMode, Seek or Play. It must
    /// durably replace the saved feed (and its caller/group provenance) before
    /// returning success. Failure sends no recovery writes and consumes no
    /// in-memory attempt; the caller may retry with its normal backoff.
    ///
    /// After a confirmed recovery, save the resulting snapshot to clear the
    /// marker. A restart from an in-flight snapshot stays inactive, even when
    /// the command succeeded but its final save failed. The ordinary
    /// `on_playback` entry point keeps this admission in memory only; a daemon
    /// that saves feeds must use this method.
    pub fn on_playback_with_recovery_checkpoint<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        playback: &PlayerPlayback,
        checkpoint: &mut dyn FnMut(&FeedSnapshot) -> Result<(), String>,
    ) -> Result<usize, FeedError> {
        self.accepted_playback = false;
        if !self.active || !playback.is_queue_of(at.coordinator) {
            // Temporary announcements, radio and Connect retain the DJ set,
            // but cannot move its cursor, record listens, trim or refill it.
            return Ok(0);
        }
        if self.suspended {
            if !loading::observed_resume(self, at, playback)? {
                return Ok(0);
            }
            self.suspended = false;
            self.dry_end = None;
        }
        if self.recovery.in_flight() {
            // Unwinding may leave a live engine in the same uncertain state
            // as a restarted snapshot. It must not resume automatic writes.
            self.release();
            return Err(FeedError::RecoveryStopped(
                "an interrupted recovery may have reached the speaker; start the DJ again".into(),
            ));
        }
        if playback.transport_status.as_deref() == Some("ERROR_OCCURRED") {
            self.dry_end = None;
            // Errors are neither listens nor ordinary queue exhaustion.
            // A stale error also exits after its read-only confirmation.
            return recovery::recover(self, at, playback, plan.now, checkpoint).map(|()| 0);
        }
        if self.may_maintain_queue(playback) {
            // A buffered queue event can arrive after another controller has
            // selected radio or an announcement. Reject it before changing the
            // cursor, invalidating queue evidence or recording a listen.
            let response = soap::call(
                at.transport,
                host_of(at)?,
                &AV_TRANSPORT,
                "GetMediaInfo",
                &soap::args_xml(&[("InstanceID", "0")]),
            )?;
            let own_queue = format!("x-rincon-queue:{}#0", at.coordinator.0);
            if response.require("CurrentURI")? != own_queue {
                return Ok(0);
            }
        }
        use mode::exhaustion::Observation;
        let observation = mode::exhaustion::observe(self, at, playback)?;
        if matches!(observation, Observation::Changed) || !mode::maintain(self, at, playback)? {
            return Ok(0);
        }
        if let Some((end, part_way)) = self.dry(playback) {
            if !part_way || self.topped_up_past(at, end)? {
                return match observation {
                    Observation::Stopped(stopped) => {
                        self.play_on_past_the_end(at, plan, store, end, &stopped)
                    }
                    _ => Ok(0),
                };
            }
            // Someone else's edit, not the feed's own top-up: theirs.
            self.dry_end = None;
        }
        let mut position = playback.queue_position.filter(|&p| p > 0);
        let uri = playback
            .track_uri
            .as_deref()
            .and_then(queue_track_uri);
        let moved = position.is_some_and(|p| !self.agrees(p, uri.as_deref()));
        // A feed that doesn't know the queue's length (restored after a
        // restart, or a start that failed early) reads it.
        let resized = self.queue_len.is_none()
            || playback
                .queue_length
                .is_some_and(|n| self.queue_len != Some(n));
        let backwards = self.moves_back_to(position);
        if moved || resized || backwards {
            let had = !self.queued.is_empty();
            // Keep cursor changes provisional, but never let a rejected or
            // failed later observation make stale queue positions usable.
            self.queue_len = None;
            let mut reconciled = self.clone();
            let queue = reconciled.resync(at)?;
            if !reconciled.is_active() {
                self.release();
                return Ok(0);
            }
            // Queue trims can renumber a still-playing track while its
            // events are on their way. Match its observed occurrence first.
            position = position.and_then(|p| placed(&queue, p, uri.as_deref()));
            if (backwards || self.moves_back_to(position))
                && !navigation::is_current(at, position, playback.track_uri.as_deref())?
            {
                return Ok(0);
            }
            if let Some(position) = position {
                reconciled.restore_played_from(position);
            }
            if had && reconciled.queued.is_empty() {
                // No current or waiting DJ work remains, including one the
                // owner sought back to: leave their replacement queue alone.
                self.release();
                return Ok(0);
            }
            *self = reconciled;
        }
        // Queue maintenance can legitimately do nothing for a rejected event.
        // Keep its disposition separate from the count of works added so the
        // caller cannot turn an ignored event into listening feedback.
        self.accepted_playback = true;
        if let Some(position) = position {
            self.place_current(position);
            // Selecting a queue occurrence while stopped or buffering is not
            // listening. A later PLAYING event for that same occurrence still
            // records it once, without making pause/resume a new play.
            if playback.transport == Some(fsonos_types::TransportState::Playing)
                && let Some(uri) =
                    uri.filter(|u| self.current().and_then(|w| w.track_at(position)) == Some(u))
                && self.recorded.as_ref() != Some(&(position, uri.clone()))
            {
                store.record_play(&self.zone, &uri, plan.now)?;
                self.recorded = Some((position, uri));
            }
            // A trim the player refuses waits for the next track: the
            // queue still gets topped up.
            if let Err(e) = self.trim(at) {
                self.trim_error = Some(e.to_string());
            }
        }
        self.top_up(at, plan, store)
    }

    /// Adopt a freshly observed occurrence without recording a listen. Starts
    /// and playback events share cursor movement, but only playing events
    /// enter the listening history.
    fn place_current(&mut self, position: u32) {
        self.restore_played_from(position);
        self.playing = Some(position);
        self.jumped = false;
        let (played, ahead): (Vec<QueuedWork>, Vec<QueuedWork>) = std::mem::take(&mut self.queued)
            .into_iter()
            .partition(|w| w.is_whole() && w.last().is_none_or(|last| last < position));
        self.queued = ahead;
        self.played
            .extend(played.into_iter().filter(|w| w.last().is_some()));
    }

    /// Preserve the event-only fast path while enough whole works remain.
    /// Anything that could reconcile, complete, trim or refill the queue first
    /// checks the live source; an old queue event is not maintenance permission.
    fn may_maintain_queue(&self, playback: &PlayerPlayback) -> bool {
        let position = playback.queue_position.filter(|&position| position > 0);
        let uri = playback
            .track_uri
            .as_deref()
            .and_then(queue_track_uri);
        if self.queue_len.is_none()
            || playback
                .queue_length
                .is_some_and(|length| self.queue_len != Some(length))
            || position.is_some_and(|position| !self.agrees(position, uri.as_deref()))
            || self.moves_back_to(position)
            || self.queued.iter().any(|work| !work.is_whole())
        {
            return true;
        }
        let playing = position.or(self.playing).unwrap_or(0);
        let ahead = self
            .queued
            .iter()
            .filter(|work| work.first().is_some_and(|first| first > playing))
            .count();
        if ahead < self.lookahead() {
            return true;
        }
        let before = playing.saturating_sub(self.config.keep_played);
        self.queue_len
            .is_some_and(|length| length > self.config.trim_queue_at)
            && self
                .played
                .iter()
                .chain(&self.queued)
                .any(|work| work.is_whole() && work.last().is_some_and(|last| last < before))
    }

    /// Whether the queue ran out under the feed: the group was last seen on
    /// the queue's final track and has stopped back on its first, a Spotify
    /// track, with the queue as it was (Sonos stops a finished queue there).
    /// An owner's Stop keeps the group on its track; a cleared or extended
    /// queue changes its length; a station started isn't on the queue.
    fn ran_dry(&self, playback: &PlayerPlayback) -> bool {
        let (Some(playing), Some(length)) = (self.playing, self.left_at()) else {
            return false;
        };
        let on_the_queue = playback
            .track_uri
            .as_deref()
            .and_then(queue_track_uri)
            .is_some();
        playback.transport == Some(fsonos_types::TransportState::Stopped)
            && playback.transport_status.as_deref() != Some("ERROR_OCCURRED")
            && playing == length
            && !self.jumped
            && length > 1
            && playback.queue_position == Some(1)
            && playback.queue_length == Some(length)
            && on_the_queue
    }

    /// The queue's end if it ran out under the feed and the feed has yet to
    /// play on past it: seen now ([`Self::ran_dry`]), or before and the
    /// group still stopped with the queue as the feed left it, so a try that
    /// failed part-way (a top-up cut short, a play refused) is tried again.
    /// A length between that end and the feed's own new end may be its
    /// top-up seen part-way (a work's movements are added one by one, and
    /// their events can arrive after the try failed), or an edit of someone
    /// else's: such an end comes with `true`, and the caller reads the queue
    /// before playing on ([`Self::topped_up_past`]).
    fn dry(&mut self, playback: &PlayerPlayback) -> Option<(u32, bool)> {
        if playback.transport_status.as_deref() == Some("ERROR_OCCURRED") {
            self.dry_end = None;
            return None;
        }
        let stopped = playback.transport == Some(fsonos_types::TransportState::Stopped);
        let left = self.left_at();
        let exact = playback.queue_length.is_some() && playback.queue_length == left;
        let part_way = !exact
            && playback.queue_length.is_some_and(|n| {
                self.dry_end.is_some_and(|end| end < n) && left.is_some_and(|left| n < left)
            });
        if !(stopped && (exact || part_way)) {
            self.dry_end = None;
        }
        if self.dry_end.is_none() && self.ran_dry(playback) {
            self.dry_end = self.left_at();
        }
        self.dry_end.map(|end| (end, part_way))
    }

    /// Whether the queue, read now, ends where the feed left it and holds
    /// exactly the movements it put past `end`: its own top-up, all of it,
    /// not an edit of someone else's.
    fn topped_up_past<T: Transport + ?Sized>(
        &self,
        at: &Speakers<'_, T>,
        end: u32,
    ) -> Result<bool, FeedError> {
        let queue: Vec<Option<String>> = browse_all(at.transport, host_of(at)?, QUEUE)?
            .iter()
            .map(|o| {
                o.res
                    .as_ref()
                    .and_then(|r| queue_track_uri(&r.uri))
            })
            .collect();
        let ends = u32::try_from(queue.len()).ok() == self.left_at();
        let ours = self
            .queued
            .iter()
            .flat_map(|work| &work.movements)
            .filter_map(|m| Some((m.position.filter(|&p| p > end)?, m.uri.as_str())))
            .all(|(position, uri)| {
                usize::try_from(position - 1)
                    .ok()
                    .and_then(|i| queue.get(i))
                    .and_then(Option::as_deref)
                    == Some(uri)
            });
        Ok(ends && ours)
    }

    /// Where the queue ends as the feed left it: its length when the feed
    /// knows it, or else (a failed add forgets it) the last track the feed
    /// put there.
    fn left_at(&self) -> Option<u32> {
        self.queue_len.or_else(|| {
            (self.queued.iter().chain(&self.played))
                .filter_map(QueuedWork::last)
                .max()
        })
    }

    /// Everything up to `end`, the queue's end when it ran dry, has played:
    /// let those works go as played, top up past it and play from the first
    /// track past it. Returns how many works it queued.
    fn play_on_past_the_end<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        end: u32,
        stopped: &mode::exhaustion::StoppedQueue,
    ) -> Result<usize, FeedError> {
        // A failed add forgets the queue's length, and a top-up waits for the
        // queue to be read back first, as on_playback does for other events.
        if self.queue_len.is_none() {
            self.resync(at)?;
        }
        if self.queued.is_empty() {
            // Old played history cannot authorize continuation after the
            // current and waiting works lose their ownership proof.
            self.release();
            return Ok(0);
        }
        let (played, ahead): (Vec<QueuedWork>, Vec<QueuedWork>) = std::mem::take(&mut self.queued)
            .into_iter()
            .partition(|w| w.is_whole() && w.last().is_none_or(|last| last <= end));
        self.queued = ahead;
        self.played
            .extend(played.into_iter().filter(|w| w.last().is_some()));
        let mut proof = enqueue::Batch::on_queue(at.coordinator)
            .retaining(self.queue_continuity.clone(), false)
            .requiring_revision(stopped.revision);
        let queued = self.top_up_with(at, plan, store, &mut proof)?;
        let Some(next) = end.checked_add(1) else {
            return Ok(queued);
        };
        // Keep the original stopped selection and the revision advanced by
        // our own appends. A fresh read alone could adopt a listener's change.
        if let Some(successor) = self.queued.iter().find_map(|work| work.track_at(next)) {
            use mode::exhaustion::Selection;
            match stopped.selection(at)? {
                Selection::Unchanged => {}
                Selection::GroupChanged => return Ok(queued),
                Selection::PlaybackChanged => {
                    self.dry_end = None;
                    return Ok(queued);
                }
            }
            if let Err(error) = control::restart_reviewed_queue_in_order(
                at.transport,
                at.households,
                at.coordinator,
                control::QueueSkip {
                    destination: &stopped.destination,
                    current: &stopped.position,
                    transport: fsonos_types::TransportState::Stopped,
                    update_id: proof.skip_revision().unwrap_or(stopped.revision),
                    target: next,
                    target_uri: successor,
                },
            ) {
                // Queue starts already confirm lost stage replies without
                // repeating writes. If that confirmation failed, a durable
                // continuation must not replay an uncertain source/seek/Play.
                if matches!(
                    &error,
                    CoreError::Proto(
                        ProtoError::Network { .. }
                            | ProtoError::Malformed(_)
                            | ProtoError::NotWired(_)
                    ) | CoreError::Uncertain(_)
                ) {
                    self.release();
                    return Err(FeedError::RecoveryStopped(format!(
                        "the exhausted queue's restart was not confirmed ({error}); \
                         it will not be replayed"
                    )));
                }
                return Err(error.into());
            }
            self.playing = Some(next);
            self.jumped = true;
            self.dry_end = None;
        }
        Ok(queued)
    }

    /// Skip the rest of the current work (or the owner's item playing): play
    /// the next DJ work from its first movement, queuing one if none waits.
    /// The queue and the playing position are read afresh first, so an
    /// insert or removal the feed hasn't heard about yet can't make it land
    /// mid-work or past the end.
    pub fn skip<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
    ) -> Result<&QueuedWork, FeedError> {
        if !self.active {
            return Err(FeedError::Inactive);
        }
        let origin = navigation::prepare_skip(self, at)?;
        let mut proof = enqueue::Batch::on_queue(at.coordinator)
            .retaining(self.queue_continuity.clone(), false)
            .requiring_revision(origin.revision);
        let playing = self.playing.unwrap_or(0);
        let waiting = self
            .queued
            .iter()
            .position(|w| w.intact_prefix().is_some_and(|first| first > playing));
        let appending = waiting.is_none_or(|index| !self.queued[index].is_whole());
        let next = if let Some(next) = waiting {
            // Skip leaves the current work, including movements an earlier
            // enqueue could not add. Only the selected successor must be
            // completed before playback can move to it.
            if !self.queued[next].is_whole() {
                self.finish_partial_work(at, store, plan, next, &mut proof)?;
            }
            next
        } else {
            self.enqueue(at, plan, store, 1, &mut proof)?;
            self.queued.len() - 1
        };
        let first = self.queued[next]
            .first()
            .expect("a queued work has a queued movement");
        let revision = proof.skip_revision().unwrap_or(origin.revision);
        if appending {
            // Reconcile the completed work without adopting any intervening
            // queue mutation beyond this skip's confirmed single-step adds.
            let mut confirmed = self.clone();
            let after = navigation::prepare_skip(&mut confirmed, at)
                .inspect_err(|_| self.invalidate_queue())?;
            if origin.destination != after.destination
                || after.revision != revision
                || !confirmed.queued.contains(&self.queued[next])
            {
                self.invalidate_queue();
                return Err(FeedError::Inactive);
            }
        }
        let result = control::skip_queue_in_order(
            at.transport,
            at.households,
            at.coordinator,
            control::QueueSkip {
                destination: &origin.destination,
                current: &origin.current,
                transport: origin.transport,
                update_id: revision,
                target: first,
                target_uri: &self.queued[next].movements[0].uri,
            },
        );
        if let Err(error) = result {
            self.invalidate_queue();
            if matches!(&error, CoreError::Uncertain(_)) {
                self.release();
            }
            return Err(error.into());
        }
        self.suspended = false;
        self.dry_end = None;
        self.playing = Some(first);
        self.jumped = true;
        self.recovery.reset_attempts();
        Ok(&self.queued[next])
    }

    /// Stop the selected DJ work and let go of the queue (its items stay).
    /// Another source or a replaced occurrence only releases management: the
    /// listener's playback is left alone. Failed prerequisite reads and definite
    /// refusals retain the session. An ambiguous Stop relinquishes feeding even
    /// on error, so automatic recovery cannot undo a possibly successful stop.
    pub fn stop<T: Transport + ?Sized>(&mut self, at: &Speakers<'_, T>) -> Result<(), FeedError> {
        if !self.active || self.coordinator() != *at.coordinator {
            return Err(FeedError::Inactive);
        }
        if stop::owned(self, at)?
            && let Err(error) = control::stop(at.transport, at.households, at.coordinator)
        {
            if matches!(
                &error,
                CoreError::Proto(ProtoError::Network { .. } | ProtoError::Malformed(_))
                    | CoreError::Uncertain(_)
            ) {
                self.release();
            }
            return Err(error.into());
        }
        self.release();
        Ok(())
    }

    /// A rejected or failed request is reconciled against fresh queue state
    /// before the next attempt. An indeterminate write must never be replayed
    /// automatically; relinquished feeds are omitted from subsequent snapshots.
    fn add_result(
        &mut self,
        result: Result<(u32, Option<u32>), FeedError>,
        proof: &enqueue::Batch,
    ) -> Result<(u32, Option<u32>), FeedError> {
        if result.is_ok() {
            self.queue_continuity = proof.continuity();
        }
        if result.is_err() {
            self.queue_len = None;
        }
        if matches!(&result, Err(FeedError::UncertainEnqueue(_))) {
            // This only relinquishes management: do not Stop, clear, or undo
            // anything on the speaker when the write's outcome is unknown.
            self.release();
        }
        result
    }

    /// Forget the queue and stop feeding it.
    fn release(&mut self) {
        self.active = false;
        self.suspended = false;
        self.queued.clear();
        self.played.clear();
        self.playing = None;
        self.recorded = None;
        self.queue_len = None;
        self.queue_continuity = None;
        self.dry_end = None;
        self.jumped = false;
        self.recovery = RecoveryBudget::default();
        self.recovery_notice = None;
        self.accepted_playback = false;
    }

    /// Whether the playing (position, track) matches the feed's model of the
    /// queue: a DJ position must hold the DJ track there, and a DJ track must
    /// be at its DJ position.
    fn agrees(&self, position: u32, uri: Option<&str>) -> bool {
        let expected = self
            .played
            .iter()
            .chain(&self.queued)
            .find_map(|w| w.track_at(position));
        match (expected, uri) {
            (Some(expected), Some(uri)) => expected == uri,
            (Some(_), None) => false,
            (None, Some(uri)) => !self
                .played
                .iter()
                .chain(&self.queued)
                .any(|w| w.movements.iter().any(|m| m.uri == uri)),
            (None, None) => true,
        }
    }

    /// Re-place retained movements by reading the complete queue. An unchanged
    /// live native generation preserves its proven positions, including newly
    /// queued repetitions of older music. Otherwise an occurrence must agree
    /// in every maximum ordered matching; ambiguous works are retired.
    /// Returns the queue as read: each item's Spotify track, if it is one.
    fn resync<T: Transport + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
    ) -> Result<Vec<Option<String>>, FeedError> {
        // A failed owner or queue read cannot leave the old positions trusted.
        // Retain the claims for a later successful reconciliation, including
        // after a repeated start whose first prerequisite read fails.
        self.invalidate_queue();
        let host = host_of(at)?;
        let observed = enqueue::observation(at.transport, host, at.coordinator)?;
        let queue = observed.tracks;
        let unchanged = self
            .queue_continuity
            .as_ref()
            .zip(observed.continuity.as_ref())
            .is_some_and(|(before, after)| before.same_generation(after))
            && self.played.iter().chain(&self.queued).all(|work| {
                work.movements.iter().all(|movement| {
                    movement.position.is_none_or(|position| {
                        position
                            .checked_sub(1)
                            .and_then(|index| usize::try_from(index).ok())
                            .and_then(|index| queue.get(index))
                            .and_then(Option::as_deref)
                            == Some(movement.uri.as_str())
                    })
                })
            });
        let positions = if unchanged {
            self.played
                .iter()
                .chain(&self.queued)
                .map(|work| {
                    work.movements
                        .iter()
                        .map(|movement| movement.position)
                        .collect()
                })
                .collect()
        } else {
            reconcile::positions(&self.played, &self.queued, &queue).unwrap_or_else(|| {
                tracing::warn!(
                    "DJ queue ownership exceeds the bounded reconciliation proof; retiring claims"
                );
                self.played
                    .iter()
                    .chain(&self.queued)
                    .map(|work| vec![None; work.movements.len()])
                    .collect()
            })
        };
        let recorded = self.recorded.as_ref().and_then(|(position, uri)| {
            self.played
                .iter()
                .chain(&self.queued)
                .enumerate()
                .find_map(|(w, work)| {
                    work.movements
                        .iter()
                        .position(|m| m.position == Some(*position) && m.uri == *uri)
                        .map(|m| (w, m, uri.clone()))
                })
        });
        for (work, positions) in self
            .played
            .iter_mut()
            .chain(&mut self.queued)
            .zip(&positions)
        {
            for (movement, &position) in work.movements.iter_mut().zip(positions) {
                movement.position = position;
            }
        }
        self.recorded = recorded.and_then(|(w, m, uri)| positions[w][m].map(|p| (p, uri)));
        self.queued.retain(|w| w.first().is_some());
        self.played.retain(|w| w.first().is_some());
        if self.queued.is_empty() && self.played.is_empty() {
            // Every automatic caller must stop when fresh evidence cannot
            // identify anything we still own, including dry-queue retries.
            self.release();
        } else {
            self.queue_len = Some(u32::try_from(queue.len()).unwrap_or(u32::MAX));
            self.queue_continuity = observed.continuity;
        }
        Ok(queue)
    }

    /// Keep `lookahead` works queued beyond the playing position, finishing a
    /// partly-queued work first. Returns how many works it queued.
    fn top_up<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
    ) -> Result<usize, FeedError> {
        let mut proof = enqueue::Batch::on_queue(at.coordinator)
            .retaining(self.queue_continuity.clone(), false);
        self.top_up_with(at, plan, store, &mut proof)
    }

    fn top_up_with<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        proof: &mut enqueue::Batch,
    ) -> Result<usize, FeedError> {
        // A failed trim read-back leaves positions untrusted. The next
        // playback event must reconcile before any partial work is completed.
        if self.queue_len.is_none() {
            return Ok(0);
        }
        self.finish_partial(at, store, plan, proof)?;
        let playing = self.playing.unwrap_or(0);
        let ahead = self
            .queued
            .iter()
            .filter(|w| w.first().is_some_and(|first| first > playing))
            .count();
        let want = self.lookahead();
        if ahead >= want {
            return Ok(0);
        }
        self.enqueue(at, plan, store, want - ahead, proof)?;
        Ok(want - ahead)
    }

    /// Discard unfinished works a start would already have passed. Retire an
    /// unadded suffix the current plan no longer permits, retaining its confirmed
    /// prefix and ownership so a selected movement can continue in place.
    /// Admission applies the same decision to a clone before counting picks.
    fn partial_to_finish(&mut self, plan: Planning<'_>) -> Option<usize> {
        loop {
            let index = self.queued.iter().position(|work| !work.is_whole())?;
            if self.queued[index]
                .last()
                .is_some_and(|last| !self.playing.is_some_and(|playing| playing > last))
            {
                if self.partial_permitted(index, plan) {
                    return Some(index);
                }
                self.queued[index]
                    .movements
                    .retain(|movement| movement.added);
            } else {
                self.queued.remove(index);
            }
        }
    }

    /// Already queued occurrences stay in place. Before sending any missing
    /// part, recheck the recording against current content settings, bans and
    /// strict direction, and every unadded URI against a versioned catalog.
    fn partial_permitted(&self, index: usize, plan: Planning<'_>) -> bool {
        let movements = &self.queued[index].movements;
        plan.pool.permits_completion(
            movements.iter().map(|m| m.uri.as_str()),
            plan.steer,
            plan.now,
        ) && movements.iter().all(|movement| {
            match plan.pool.track_explicit(&movement.uri) {
                Some(explicit) => !explicit || plan.pool.preferences().explicit,
                None => movement.added || plan.catalog.is_none(),
            }
        })
    }

    /// Add the movements an earlier failure left unadded, right after the
    /// ones that made it — ahead of anything queued since — so the work
    /// plays whole and in order. A work already played past is let go.
    fn finish_partial<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        store: &mut S,
        plan: Planning<'_>,
        proof: &mut enqueue::Batch,
    ) -> Result<(), FeedError> {
        if self.queued.iter().any(|work| !work.is_whole())
            && let Some(receipt) = plan.catalog
        {
            receipt.confirm(store)?;
        }
        let Some(index) = self.partial_to_finish(plan) else {
            return Ok(());
        };
        self.finish_partial_work(at, store, plan, index, proof)
    }

    fn finish_partial_work<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        store: &mut S,
        plan: Planning<'_>,
        index: usize,
        proof: &mut enqueue::Batch,
    ) -> Result<(), FeedError> {
        if let Some(receipt) = plan.catalog {
            receipt.confirm(store)?;
        }
        if !self.partial_permitted(index, plan) {
            // The confirmed prefix stays owned, including any selected slot.
            // Its retired suffix cannot inherit the new catalog's permission.
            self.queued[index]
                .movements
                .retain(|movement| movement.added);
            return Err(FeedError::CatalogChanged);
        }
        let mut params = render_params(at, store, plan.now)?;
        let host = host_of(at)?;
        while let Some(m) = self.queued[index].movements.iter().position(|m| !m.added) {
            let desired = self.queued[index].last().map_or(0, |last| last + 1);
            let previous_params = params.clone();
            let result = add_movement(
                at.transport,
                host,
                &mut params,
                &self.queued[index].movements[m],
                desired,
                proof,
                &|| {
                    plan.catalog
                        .map_or(Ok(()), |receipt| receipt.confirm(store))
                },
            )
            .map_err(|e| render_refused(at, e));
            if params != previous_params {
                remember_render_params(at, store, &params, plan.now);
            }
            let (position, len) = self.add_result(result, proof)?;
            // Inserted ahead of something (rather than appended): that
            // something moved down one.
            let before = len.map(|len| len.saturating_sub(1)).or(self.queue_len);
            if before.is_some_and(|before| position <= before) {
                self.shift_from(position);
            }
            let movement = &mut self.queued[index].movements[m];
            movement.position = Some(position);
            movement.added = true;
            self.queue_len = len.or(Some(position));
        }
        Ok(())
    }

    /// Everything the feed knows at or after queue `position` moves down
    /// one: an item was inserted there.
    fn shift_from(&mut self, position: u32) {
        let shift = |p: &mut u32| {
            if *p >= position {
                *p += 1;
            }
        };
        for work in &mut self.queued {
            for m in &mut work.movements {
                if let Some(p) = m.position.as_mut() {
                    shift(p);
                }
            }
        }
        if let Some(p) = self.playing.as_mut() {
            shift(p);
        }
        if let Some((p, _)) = self.recorded.as_mut() {
            shift(p);
        }
    }

    /// Pick and enqueue `count` works, each movement added in order. On a
    /// failure partway, the movements that made it stay tracked (the next
    /// top-up adds the rest) and the error is returned.
    fn enqueue<T: Transport + ?Sized, S: Store + ?Sized>(
        &mut self,
        at: &Speakers<'_, T>,
        plan: Planning<'_>,
        store: &mut S,
        count: usize,
        proof: &mut enqueue::Batch,
    ) -> Result<(), FeedError> {
        if plan.pool.is_empty() {
            return Err(FeedError::EmptyPool);
        }
        let mut params = render_params(at, store, plan.now)?;
        let host = host_of(at)?;
        let mut history = self.history(&*store, plan.now)?;
        let elsewhere = self.elsewhere(&*store, &plan)?;
        for _ in 0..count {
            let ctx = PickContext {
                history: &history,
                elsewhere: &elsewhere,
                unavailable: self.recovery.unavailable(),
                now: Some(plan.now),
                local_hour: plan.local_hour,
                energy_target: None,
                steer: plan.steer,
                feedback: plan.feedback,
            };
            let pick = pick_next(plan.pool, &ctx, &self.config, &mut self.rng)
                .ok_or_else(|| self.selection_error(plan.pool, plan.steer, plan.now))?;
            let mut work = QueuedWork {
                title: pick.work.title.clone(),
                composer: pick.work.composer.clone(),
                work_key: pick.work.work_key.clone(),
                movements: pick
                    .movements
                    .iter()
                    .map(|m| Movement {
                        uri: m.track.source_uri.clone(),
                        title: m.track.title.clone(),
                        position: None,
                        added: false,
                    })
                    .collect(),
                reason: pick.reason,
            };
            history.extend(
                work.movements
                    .iter()
                    .map(|m| PlayRecord::at(m.uri.clone(), plan.now)),
            );
            let previous_params = params.clone();
            let added = self.append(at.transport, host, &mut params, &mut work, proof, &|| {
                plan.catalog
                    .map_or(Ok(()), |receipt| receipt.confirm(store))
            });
            if params != previous_params {
                // Recovery updates params only after an observed insertion.
                // Keep that usable account even if a later movement failed.
                remember_render_params(at, store, &params, plan.now);
            }
            if self.active && work.first().is_some() {
                self.queued.push(work);
            }
            added.map_err(|e| render_refused(at, e))?;
        }
        Ok(())
    }

    fn selection_error(&self, pool: &WorkPool, steer: Option<&Steer>, now: i64) -> FeedError {
        if let Some(reason) = pool.why_nothing_plays(steer, Some(now)) {
            return FeedError::NothingAllowed(reason);
        }
        self.recovery
            .retry_after(now)
            .filter(|_| !pool.is_empty())
            .map_or(FeedError::EmptyPool, |retry_after_secs| {
                FeedError::TemporarilyUnavailable { retry_after_secs }
            })
    }

    /// Append a work's unadded movements to the end of the queue, in order,
    /// recording where each lands.
    fn append<T: Transport + ?Sized>(
        &mut self,
        t: &T,
        host: IpAddr,
        params: &mut SpotifyRenderParams,
        work: &mut QueuedWork,
        proof: &mut enqueue::Batch,
        admit: &dyn Fn() -> Result<(), FeedError>,
    ) -> Result<(), FeedError> {
        for m in work.movements.iter_mut().filter(|m| !m.added) {
            let result = add_movement(t, host, params, m, 0, proof, admit);
            let (position, len) = self.add_result(result, proof)?;
            m.position = Some(position);
            m.added = true;
            self.queue_len = len.or(Some(position));
        }
        Ok(())
    }

    /// The zone's recorded plays (with those of the zones it fed before the
    /// music moved), then the unheard selected and waiting movements, as if
    /// just played. A recorded selection keeps its actual listening timestamp.
    fn history<S: Store + ?Sized>(
        &self,
        store: &S,
        now: i64,
    ) -> Result<Vec<PlayRecord>, FeedError> {
        let mut history: Vec<PlayRecord> = Vec::new();
        for zone in self.earlier.iter().chain(std::iter::once(&self.zone)) {
            let plays = store.recent_plays(Some(zone), self.config.history_horizon)?;
            history.extend(
                plays
                    .into_iter()
                    .map(|p| PlayRecord::at(p.source_uri, p.played_at)),
            );
        }
        // What the owner played on Spotify lately, on any device, counts as
        // heard too; a play recorded here as well counts once.
        history::merge_spotify(&mut history, store.spotify_heard()?);
        // Oldest first, the earlier zones' first in a tie.
        history.sort_by_key(|p| p.played_at);
        let recorded_current = self.recorded.as_ref().is_some_and(|(position, uri)| {
            self.playing == Some(*position)
                && self.current().and_then(|work| work.track_at(*position)) == Some(uri.as_str())
        });
        history.extend(self.queued_from(now, !recorded_current));
        Ok(history)
    }

    /// The movement playing now and those queued after it, as if played at
    /// `now`: what another room's DJ must not pick
    /// ([`Planning::queued_elsewhere`]). The playing one counts before its
    /// play is recorded, which waits for the next playback event.
    #[must_use]
    pub fn on_or_ahead(&self, now: i64) -> Vec<PlayRecord> {
        self.queued_from(now, true)
    }

    fn queued_from(&self, now: i64, include_current: bool) -> Vec<PlayRecord> {
        let reached = self.playing.unwrap_or(0);
        self.queued
            .iter()
            .flat_map(|work| &work.movements)
            .filter(|m| {
                m.position
                    .is_none_or(|p| p > reached || (include_current && p == reached))
            })
            .map(|m| PlayRecord::at(m.uri.clone(), now))
            .collect()
    }

    /// What this feed would play from `start` over `span`, writing nothing
    /// ([`crate::rehearse`]): planned from what a top-up reads (this
    /// group's history with the works queued ahead counted as heard, and the
    /// house's plays), with the steering `steering` answers at each pick's
    /// time in place of `plan.steer`. A pool that is empty, or that the
    /// steering and preferences keep every work of, is the error a top-up
    /// gives.
    pub fn rehearse<'p, S: Store + ?Sized>(
        &self,
        store: &S,
        plan: Planning<'p>,
        start: DateTime<FixedOffset>,
        span: Span,
        steering: &dyn Fn(DateTime<FixedOffset>) -> Option<Steer>,
        seed: u64,
    ) -> Result<Vec<Rehearsed<'p>>, FeedError> {
        if plan.pool.is_empty() {
            return Err(FeedError::EmptyPool);
        }
        let history = self.history(store, plan.now)?;
        let elsewhere = self.elsewhere(store, &plan)?;
        let ctx = PickContext {
            history: &history,
            elsewhere: &elsewhere,
            unavailable: self.recovery.unavailable(),
            now: Some(plan.now),
            local_hour: plan.local_hour,
            energy_target: None,
            steer: None,
            feedback: plan.feedback,
        };
        let set = rehearse(
            plan.pool,
            &ctx,
            &self.config,
            start,
            span,
            steering,
            &mut Rng::new(seed),
        );
        if set.is_empty() {
            let steer = steering(start);
            return Err(self.selection_error(plan.pool, steer.as_ref(), start.timestamp()));
        }
        Ok(set)
    }

    /// Read the same history and exclusions used by a single-group rehearsal,
    /// without changing the feed or recording hypothetical listening.
    pub fn rehearsal_input<S: Store + ?Sized>(
        &self,
        store: &S,
        plan: &Planning<'_>,
    ) -> Result<RehearsalInput, FeedError> {
        Ok(RehearsalInput {
            history: self.history(store, plan.now)?,
            elsewhere: self.elsewhere(store, plan)?,
            unavailable: self.recovery.unavailable().to_vec(),
            config: self.config.clone(),
        })
    }

    /// What the house's other rooms played (the store's plays under other
    /// zones) and what their DJ feeds have queued: anti-repeat is house-wide.
    fn elsewhere<S: Store + ?Sized>(
        &self,
        store: &S,
        plan: &Planning<'_>,
    ) -> Result<Vec<PlayRecord>, FeedError> {
        let mine = |zone: &str| zone == self.zone || self.earlier.iter().any(|z| z == zone);
        let mut heard: Vec<PlayRecord> = store
            .recent_plays(None, self.config.history_horizon)?
            .into_iter()
            .filter(|p| !mine(p.zone.as_str()))
            .map(|p| PlayRecord::at(p.source_uri, p.played_at))
            .collect();
        heard.extend_from_slice(plan.queued_elsewhere);
        Ok(heard)
    }
}

/// The household's Spotify render parameters: learned from favorites or this
/// group's current native track, and cached in `store` for the household.
/// A previous observation can be reused when neither live source supplies it.
fn render_params<T: Transport + ?Sized, S: Store + ?Sized>(
    at: &Speakers<'_, T>,
    store: &mut S,
    now: i64,
) -> Result<SpotifyRenderParams, FeedError> {
    let (params, learned_for) = read_render_params(at, &*store)?;
    if let Some(household) = learned_for {
        let _ = store.save_render_params(&household, &params, now);
    }
    Ok(params)
}

/// The same lookup without publishing newly learned parameters. The optional
/// household names only a live observation, so reusing a cache never refreshes
/// its observation time.
fn read_render_params<T: Transport + ?Sized, S: Store + ?Sized>(
    at: &Speakers<'_, T>,
    store: &S,
) -> Result<(SpotifyRenderParams, Option<String>), FeedError> {
    let household = household_of(at);
    if let Some(params) = control::spotify_params(at.transport, at.households, at.coordinator)? {
        return Ok((params, household.map(str::to_owned)));
    }
    if let Some(hh) = household
        && let Some((params, _)) = store.render_params(hh)?
    {
        return Ok((params, None));
    }
    Err(FeedError::NoRenderParams)
}

fn household_of<'a, T: ?Sized>(at: &'a Speakers<'_, T>) -> Option<&'a str> {
    at.households
        .iter()
        .find(|h| h.players.iter().any(|p| p.id == *at.coordinator))
        .map(|h| {
            h.id.as_ref()
                .map(|id| id.0.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(at.coordinator.0.as_str())
        })
}

fn remember_render_params<T: ?Sized, S: Store + ?Sized>(
    at: &Speakers<'_, T>,
    store: &mut S,
    params: &SpotifyRenderParams,
    now: i64,
) {
    if let Some(household) = household_of(at) {
        let _ = store.save_render_params(household, params, now);
    }
}

/// Where the track an event names is in `queue` (as just read): at the
/// event's own position `p` when it is there, else the nearest place before
/// `p` that holds it (tracks taken off ahead of it moved it up), else
/// nowhere, and the event is out of date. `uri` is `None` for an item that
/// isn't a Spotify track.
fn placed(queue: &[Option<String>], p: u32, uri: Option<&str>) -> Option<u32> {
    let at = usize::try_from(p).ok()?.checked_sub(1)?;
    if queue.get(at).map(Option::as_deref) == Some(uri) {
        return Some(p);
    }
    let uri = uri?;
    queue[..at.min(queue.len())]
        .iter()
        .rposition(|q| q.as_deref() == Some(uri))
        .and_then(|i| u32::try_from(i + 1).ok())
}

/// The enqueue helper marks only an actual, definitively refused render as
/// stale parameters. Recheck its destination before suggesting that Spotify
/// be relinked; prerequisite, favorites and read-back errors keep their own
/// diagnosis even when the speaker returns UPnP 800 for those reads.
fn render_refused<T: Transport + ?Sized>(at: &Speakers<'_, T>, err: FeedError) -> FeedError {
    if !matches!(err, FeedError::Core(CoreError::RenderParamsStale)) {
        return err;
    }
    match moving::coordinator_now(at.transport, at.households, at.coordinator) {
        Ok(now) if now == *at.coordinator => err,
        Ok(_) => CoreError::TargetChanged(
            "the DJ coordinator changed after the renderer refused the enqueue".into(),
        )
        .into(),
        Err(error) => error.into(),
    }
}

fn host_of<T: Transport + ?Sized>(at: &Speakers<'_, T>) -> Result<IpAddr, FeedError> {
    Ok(control::locate(at.households, at.coordinator)?.ip)
}

#[cfg(test)]
mod tests {
    //! End to end against `fsonos-sim` over real loopback sockets: the DJ's
    //! works go onto a simulated S2 coordinator's queue, and the coordinator's
    //! own GENA AVTransport events — delivered to the feed one at a time, as
    //! the daemon would — drive it. The simulator doesn't advance on its own,
    //! so the tests step through tracks with `next`, as a listener's speaker
    //! would.

    use std::cell::Cell;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use fsonos_core::playback::{EventSource, Playback};
    use fsonos_core::resolve_room;
    use fsonos_core::store::MemStore;
    use fsonos_proto::control::{add_uri_to_queue, remove_all_tracks_from_queue};
    use fsonos_proto::didl::{spotify_queue_uri, spotify_track_didl, spotify_uri_from_renderer_uri};
    use fsonos_proto::gena::Notify;
    use fsonos_proto::net::{EventSink, Lan};
    use fsonos_proto::topology::get_zone_group_state;
    use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
    use fsonos_types::TransportState;

    use super::*;
    use crate::cache::{apply_library_read, pool_from_store};
    use crate::test_shelf::{MIDNIGHT, shelf_items, song_items, works_of};

    mod history;
    mod invalidation;
    mod loading;
    mod navigation;
    mod ownership;
    mod recovery;
    mod render;
    mod source;
    mod start;
    mod stop;

    const ROOM: &str = "Living Room";

    /// The simulator's transport, able to fail the `n`th `AddURIToQueue` from
    /// now on, or to answer that the household has no favorites at all.
    struct Flaky {
        inner: SimLan,
        adds: Cell<usize>,
        fail_add: Cell<Option<usize>>,
        no_favorites: bool,
    }

    impl Flaky {
        fn new(inner: SimLan) -> Self {
            Self {
                inner,
                adds: Cell::new(0),
                fail_add: Cell::new(None),
                no_favorites: false,
            }
        }

        /// Fail the `n`th add from now (1 = the very next).
        fn fail_add_in(&self, n: usize) {
            self.fail_add.set(Some(self.adds.get() + n));
        }
    }

    impl Transport for Flaky {
        fn soap_post(
            &self,
            host: IpAddr,
            control_path: &str,
            soap_action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            if soap_action.ends_with("#AddURIToQueue\"") || soap_action.ends_with("#AddURIToQueue")
            {
                self.adds.set(self.adds.get() + 1);
                if self.fail_add.get() == Some(self.adds.get()) {
                    return Err(ProtoError::SoapFault {
                        code: 501,
                        reason: "enqueue rejected (injected)".into(),
                    });
                }
            }
            if self.no_favorites && soap_action.contains("#Browse") && body.contains("FV:2") {
                return Ok(EMPTY_BROWSE.to_owned());
            }
            self.inner.soap_post(host, control_path, soap_action, body)
        }
    }

    /// A ContentDirectory answer with no items: a household with no favorites.
    const EMPTY_BROWSE: &str = concat!(
        r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" "#,
        r#"s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body>"#,
        r#"<u:BrowseResponse xmlns:u="urn:schemas-upnp-org:service:ContentDirectory:1">"#,
        r#"<Result>&lt;DIDL-Lite xmlns=&quot;urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/&quot;&gt;&lt;/DIDL-Lite&gt;</Result>"#,
        r#"<NumberReturned>0</NumberReturned><TotalMatches>0</TotalMatches><UpdateID>1</UpdateID>"#,
        r#"</u:BrowseResponse></s:Body></s:Envelope>"#
    );

    /// One simulated S2 player, its household snapshot, and a GENA
    /// subscription to its AVTransport events.
    struct Rig {
        sim: SimHandle,
        lan: SimLan,
        houses: Vec<HouseholdState>,
        coordinator: PlayerId,
        _events: Lan,
        sink: EventSink,
        sid: String,
        playback: Playback,
    }

    impl Rig {
        fn new() -> Self {
            Self::generation(true)
        }

        fn generation(s2: bool) -> Self {
            Self::rooms(s2, &[ROOM])
        }

        fn rooms(s2: bool, rooms: &[&str]) -> Self {
            let builder = SimHousehold::builder();
            let players = rooms.iter().map(|room| {
                SimPlayerSpec::new(
                    *room,
                    if s2 {
                        SimModel::One
                    } else {
                        SimModel::Play5Gen1
                    },
                )
            });
            let sim = if s2 {
                builder.s2(players)
            } else {
                builder.s1(players)
            }
            .spawn()
            .unwrap();
            let lan = sim.lan();
            let mut house = HouseholdState::default();
            house
                .apply_topology(&get_zone_group_state(&lan, sim.player(ROOM).unwrap().ip).unwrap());
            let houses = vec![house];
            let coordinator = resolve_room(&houses, ROOM).unwrap().coordinator.id.clone();
            let events = Lan::start().unwrap();
            let sink = EventSink::start("127.0.0.1:0".parse().unwrap()).unwrap();
            let url = format!(
                "{}{}",
                sim.player(ROOM).unwrap().base_url,
                AV_TRANSPORT.event_path
            );
            let sid = events
                .subscribe_at(&url, &sink.callback_url("avt"), 600)
                .unwrap()
                .sid;
            let mut rig = Self {
                sim,
                lan,
                houses,
                coordinator,
                _events: events,
                sink,
                sid,
                playback: Playback::default(),
            };
            rig.notifies(); // the initial event
            rig
        }

        fn speakers<'a, T: Transport + ?Sized>(&'a self, t: &'a T) -> Speakers<'a, T> {
            Speakers {
                transport: t,
                households: &self.houses,
                coordinator: &self.coordinator,
            }
        }

        /// This player's AVTransport NOTIFYs, until the line goes quiet.
        fn notifies(&mut self) -> Vec<Notify> {
            let mut got = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let wait = Duration::from_millis(if got.is_empty() { 200 } else { 150 });
                match self.sink.recv_timeout(wait) {
                    Some(n) if n.sid == self.sid => got.push(n),
                    None if !got.is_empty() => break,
                    Some(_) | None => {}
                }
            }
            got
        }

        /// Deliver each NOTIFY to the feed in turn, as the daemon would; the
        /// works queued, or the first error.
        fn pump<T: Transport + ?Sized>(
            &mut self,
            t: &T,
            feed: &mut QueueFeed,
            plan: Planning<'_>,
            store: &mut MemStore,
        ) -> Result<usize, FeedError> {
            let notifies = self.notifies();
            assert!(!notifies.is_empty(), "no AVTransport event arrived");
            let mut queued = 0;
            for n in &notifies {
                self.playback
                    .apply(
                        &self.coordinator,
                        EventSource::AvTransport,
                        n,
                        Instant::now(),
                    )
                    .unwrap();
                let state = self
                    .playback
                    .of(&self.coordinator)
                    .expect("a playback state");
                queued += feed.on_playback(&self.speakers(t), plan, store, state)?;
            }
            Ok(queued)
        }

        /// The coordinator's queue as `spotify:track:` URIs.
        fn queue(&self) -> Vec<String> {
            let host = control::locate(&self.houses, &self.coordinator).unwrap().ip;
            browse_all(&self.lan, host, QUEUE)
                .unwrap()
                .iter()
                .filter_map(|o| {
                    o.res
                        .as_ref()
                        .and_then(|r| spotify_uri_from_renderer_uri(&r.uri))
                })
                .collect()
        }

        fn position(&self) -> u32 {
            control::playback(&self.lan, &self.houses, &self.coordinator)
                .unwrap()
                .position
                .track
        }

        fn next(&self) {
            control::next(&self.lan, &self.houses, &self.coordinator).unwrap();
        }

        /// Pause and resume: fresh events for the same track.
        fn nudge(&self) {
            control::pause(&self.lan, &self.houses, &self.coordinator).unwrap();
            control::resume(&self.lan, &self.houses, &self.coordinator).unwrap();
        }

        fn host(&self) -> IpAddr {
            control::locate(&self.houses, &self.coordinator).unwrap().ip
        }

        /// The owner adds a track in the Sonos app: at the end, or "Play
        /// Next" (right after the current track).
        fn owner_adds(&self, uri: &str, play_next: bool) {
            let params = self.sim.render_params(2).unwrap();
            add_uri_to_queue(
                &self.lan,
                self.host(),
                &spotify_queue_uri(uri),
                &spotify_track_didl(uri, "Owner", &params),
                play_next,
            )
            .unwrap();
        }

        /// The owner removes the item at a queue position.
        fn owner_removes(&self, position: u32) {
            soap::call(
                &self.lan,
                self.host(),
                &AV_TRANSPORT,
                "RemoveTrackFromQueue",
                &soap::args_xml(&[
                    ("InstanceID", "0"),
                    ("ObjectID", &format!("Q:0/{position}")),
                    ("UpdateID", "0"),
                ]),
            )
            .unwrap();
        }
    }

    fn plan(pool: &WorkPool, now: i64) -> Planning<'_> {
        Planning {
            pool,
            catalog: None,
            steer: None,
            feedback: None,
            now,
            local_hour: Some(20),
            queued_elsewhere: &[],
        }
    }

    /// Works of several movements only, so mid-work scenarios always exist.
    fn multi_movement_pool() -> WorkPool {
        let items: Vec<_> = shelf_items(1)
            .into_iter()
            .filter(|i| i.title.contains(": "))
            .collect();
        works_of(&items)
    }

    fn plays(store: &MemStore) -> Vec<String> {
        store
            .recent_plays(None, 500)
            .unwrap()
            .into_iter()
            .map(|p| p.source_uri)
            .collect()
    }

    /// The queue is whole works back to back from `from` (1-based): each
    /// starts with its first movement and holds all of them, in order.
    fn assert_whole_works(rig: &Rig, pool: &WorkPool, from: usize) {
        let queue = rig.queue();
        let mut i = from - 1;
        while i < queue.len() {
            let work = pool.work_of(&queue[i]).expect("a DJ track");
            let whole: Vec<&str> = work
                .movements
                .iter()
                .map(|m| m.track.source_uri.as_str())
                .collect();
            let run: Vec<&str> = queue[i..]
                .iter()
                .take(whole.len())
                .map(String::as_str)
                .collect();
            assert_eq!(run, whole, "work at queue position {}", i + 1);
            i += whole.len();
        }
    }

    #[test]
    fn long_played_works_come_off_a_growing_queue_but_the_owners_items_stay() {
        const OWNERS: &str = "spotify:track:0OwnersOwnTrack0000001";
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let config = DjConfig {
            trim_queue_at: 8,
            keep_played: 1,
            ..DjConfig::default()
        };
        let mut feed = QueueFeed::new(&rig.coordinator, config, 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // The owner's own track, at the end of the queue: it is played soon
        // too, but never the DJ's to take off.
        rig.owner_adds(OWNERS, false);
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        let mut steps = 0;
        while steps < 30 {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
            steps += 1;
        }
        // Fresh events for the track playing, so the feed is up to date.
        rig.nudge();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let queue = rig.queue();
        assert!(
            plays(&store).len() >= 29,
            "the DJ played on: {}",
            plays(&store).len()
        );
        assert!(
            queue.len() < 25,
            "30 tracks played, but the queue holds only {}: {queue:?}",
            queue.len()
        );
        assert_eq!(queue[0], OWNERS, "the owner's item stays, now first");
        let current = feed.current().expect("on a DJ work");
        let at = rig.position();
        assert_eq!(
            current.track_at(at).map(str::to_owned),
            queue.get(at as usize - 1).cloned(),
            "the feed's model of the queue still matches it"
        );
        assert_whole_works(&rig, &pool, current.first().unwrap() as usize);
    }

    #[test]
    fn a_trimmed_work_never_claims_a_later_copy_of_its_tracks() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let config = DjConfig {
            trim_queue_at: 8,
            keep_played: 1,
            ..DjConfig::default()
        };
        let mut feed = QueueFeed::new(&rig.coordinator, config, 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // The owner queues the DJ's first work again, at the end: theirs.
        let again: Vec<String> = feed
            .queued
            .first()
            .expect("the DJ queued a work")
            .tracks()
            .iter()
            .map(|t| (*t).to_owned())
            .collect();
        for uri in &again {
            rig.owner_adds(uri, false);
        }
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        for _ in 0..30 {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        // Fresh events for the track playing, so the feed is up to date.
        rig.nudge();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let queue = rig.queue();
        assert!(
            queue.windows(again.len()).any(|w| w == again.as_slice()),
            "the owner's copy of a work the DJ trimmed stays: {again:?} in {queue:?}"
        );
        assert!(
            queue.len() < 25 + again.len(),
            "the DJ's own played works still come off: {queue:?}"
        );
        let current = feed.current().expect("on a DJ work");
        let at = rig.position();
        assert_eq!(
            current.track_at(at).map(str::to_owned),
            queue.get(at as usize - 1).cloned(),
            "the feed's model of the queue still matches it"
        );
    }

    #[test]
    fn an_event_from_before_a_trim_is_placed_where_its_track_is_now() {
        let queue: Vec<Option<String>> = ["a", "b", "c", "b"]
            .iter()
            .map(|u| Some((*u).to_owned()))
            .collect();
        assert_eq!(placed(&queue, 2, Some("b")), Some(2), "where it says");
        assert_eq!(placed(&queue, 4, Some("c")), Some(3), "moved up by a trim");
        assert_eq!(placed(&queue, 6, Some("b")), Some(4), "the nearest before");
        assert_eq!(placed(&queue, 3, Some("b")), Some(2), "not a later copy");
        assert_eq!(placed(&queue, 2, Some("z")), None, "nowhere: out of date");
        assert_eq!(placed(&queue, 1, None), None, "a Spotify track is there");
    }

    #[test]
    fn a_played_work_the_owner_took_off_never_claims_their_later_copy() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let config = DjConfig {
            trim_queue_at: 8,
            keep_played: 1,
            ..DjConfig::default()
        };
        let mut feed = QueueFeed::new(&rig.coordinator, config, 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // The owner queues the DJ's first work again, at the end...
        let again: Vec<String> = feed
            .queued
            .first()
            .expect("the DJ queued a work")
            .tracks()
            .iter()
            .map(|t| (*t).to_owned())
            .collect();
        for uri in &again {
            rig.owner_adds(uri, false);
        }
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // ...plays on past the DJ's, and takes the DJ's off themselves.
        for _ in 0..again.len() {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        for position in (1..=again.len()).rev() {
            rig.owner_removes(u32::try_from(position).unwrap());
        }
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        for _ in 0..30 {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        rig.nudge();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let queue = rig.queue();
        assert!(
            queue.windows(again.len()).any(|w| w == again.as_slice()),
            "the owner's copy stays: {again:?} in {queue:?}"
        );
        let current = feed.current().expect("on a DJ work");
        let at = rig.position();
        assert_eq!(
            current.track_at(at).map(str::to_owned),
            queue.get(at as usize - 1).cloned(),
            "the feed's model of the queue still matches it"
        );
    }

    #[test]
    fn a_render_its_coordinator_refuses_reads_as_stale_params() {
        let rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        rig.sim.upnp_fault(ROOM, "AddURIToQueue", 800).unwrap();
        let err = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap_err();
        assert!(
            matches!(err, FeedError::Core(CoreError::RenderParamsStale)),
            "{err}"
        );
    }

    #[test]
    fn a_queue_that_ran_dry_plays_on_once_a_top_up_works() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // Every top-up is refused: the queue plays out to its last track.
        rig.sim.upnp_fault(ROOM, "AddURIToQueue", 800).unwrap();
        let end = u32::try_from(rig.queue().len()).unwrap();
        while rig.position() < end {
            rig.next();
            let _ = rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store);
        }
        // The last track ends: Sonos stops, back on the queue's first track.
        rig.sim.advance(Duration::from_secs(3600));
        rig.sim.clear_faults(ROOM).unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let playback = control::playback(&lan, &rig.houses, &rig.coordinator).unwrap();
        assert_eq!(
            playback.transport.state,
            fsonos_types::TransportState::Playing,
            "the DJ plays on"
        );
        assert_eq!(rig.position(), end + 1, "from the first new work");
        assert!(rig.queue().len() > usize::try_from(end).unwrap());
        assert!(feed.is_active());
    }

    #[test]
    fn a_dry_queue_plays_on_after_a_try_that_failed_part_way() {
        plays_on_after_a_refused_play(&works_of(&shelf_items(1)));
    }

    /// The same when the top-up past the end is a work of several movements:
    /// they are added one by one, and the events of those adds can reach the
    /// feed after the player refused to play, each showing the queue part
    /// way to its new end. They are the feed's own top-up, not a change to
    /// the queue, and must not cost the retry.
    #[test]
    fn a_dry_queue_plays_on_after_a_whole_work_was_queued_but_not_played() {
        plays_on_after_a_refused_play(&multi_movement_pool());
    }

    /// While the retry waits, the owner takes the new work's first movement
    /// off in the Sonos app. The queue past the end is no longer the feed's
    /// top-up, so the DJ does not replay the Play (it would start the work
    /// on its second movement) and leaves the owner's queue be.
    #[test]
    fn a_dry_queue_retry_leaves_an_owner_edit_be() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.sim.upnp_fault(ROOM, "AddURIToQueue", 800).unwrap();
        let end = u32::try_from(rig.queue().len()).unwrap();
        while rig.position() < end {
            rig.next();
            let _ = rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store);
        }
        rig.sim.advance(Duration::from_secs(200));
        rig.sim.clear_faults(ROOM).unwrap();
        rig.sim.upnp_fault(ROOM, "Play", 800).unwrap();
        let _ = rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store);
        assert!(
            rig.queue().len() > usize::try_from(end).unwrap() + 1,
            "a whole work topped up past the end"
        );
        // UpdateID 0: the owner's app, whatever the queue's revision.
        fsonos_proto::control::remove_track_range_from_queue(&lan, rig.host(), 0, end + 1, 1)
            .unwrap();
        rig.sim.clear_faults(ROOM).unwrap();
        let _ = rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store);
        let playback = control::playback(&lan, &rig.houses, &rig.coordinator).unwrap();
        assert_ne!(
            playback.transport.state,
            fsonos_types::TransportState::Playing,
            "no Play of a work from its middle"
        );
    }

    /// The queue runs dry while adds fail; the top-up then works but the
    /// player refuses to play; at the next event the DJ plays on.
    fn plays_on_after_a_refused_play(pool: &WorkPool) {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        feed.start(&rig.speakers(&lan), plan(pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.sim.upnp_fault(ROOM, "AddURIToQueue", 800).unwrap();
        let end = u32::try_from(rig.queue().len()).unwrap();
        while rig.position() < end {
            rig.next();
            let _ = rig.pump(&lan, &mut feed, plan(pool, MIDNIGHT), &mut store);
        }
        // The last track (3 minutes) ends; a longer jump would let the
        // rig's event subscription (10 minutes) lapse before the retry.
        rig.sim.advance(Duration::from_secs(200));
        rig.sim.clear_faults(ROOM).unwrap();
        // The top-up works this time, but the player refuses to play.
        rig.sim.upnp_fault(ROOM, "Play", 800).unwrap();
        let _ = rig.pump(&lan, &mut feed, plan(pool, MIDNIGHT), &mut store);
        assert!(
            rig.queue().len() > usize::try_from(end).unwrap(),
            "topped up"
        );
        rig.sim.clear_faults(ROOM).unwrap();
        rig.pump(&lan, &mut feed, plan(pool, MIDNIGHT), &mut store)
            .unwrap();
        let playback = control::playback(&lan, &rig.houses, &rig.coordinator).unwrap();
        assert_eq!(
            playback.transport.state,
            fsonos_types::TransportState::Playing,
            "the DJ plays on at the next event"
        );
        assert_eq!(rig.position(), end + 1, "from the first new work");
        assert!(feed.is_active());
    }

    #[test]
    fn a_trim_the_player_refuses_never_stops_the_top_ups() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let config = DjConfig {
            trim_queue_at: 8,
            keep_played: 1,
            ..DjConfig::default()
        };
        let mut feed = QueueFeed::new(&rig.coordinator, config, 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // The player refuses every removal, so the queue only grows.
        rig.sim
            .upnp_fault(ROOM, "RemoveTrackRangeFromQueue", 801)
            .unwrap();
        let mut refused = 0;
        for _ in 0..20 {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
            refused += usize::from(feed.take_trim_error().is_some());
        }
        assert!(refused > 0, "the trim was tried, and refused");
        assert!(
            plays(&store).len() >= 19,
            "the DJ played on: {}",
            plays(&store).len()
        );
    }

    #[test]
    fn whole_works_are_queued_and_topped_up_as_they_play() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);

        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        assert_eq!(started.len(), 2, "the first work and one more");
        assert_eq!(started[0].first(), Some(1));
        assert_eq!(started[1].first(), started[0].last().map(|l| l + 1));
        let expected: Vec<String> = started
            .iter()
            .flat_map(|w| w.tracks())
            .map(str::to_owned)
            .collect();
        assert_eq!(rig.queue(), expected, "every movement, in order");
        assert_whole_works(&rig, &pool, 1);
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(rig.position(), 1);
        assert_eq!(feed.current().unwrap().title, started[0].title);

        // A pause and resume: more events for the same track, one play.
        rig.nudge();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(
            plays(&store).len(),
            1,
            "repeated events record a track once"
        );

        let mut topped = 0;
        for step in 1..=30 {
            rig.next();
            topped += rig
                .pump(
                    &lan,
                    &mut feed,
                    plan(&pool, MIDNIGHT + 300 * step),
                    &mut store,
                )
                .unwrap();
            let at = rig.position();
            assert!(
                feed.queued()
                    .iter()
                    .any(|w| w.first().is_some_and(|f| f > at)),
                "a work waits"
            );
            assert_eq!(
                feed.current().unwrap().track_at(at),
                Some(rig.queue()[at as usize - 1].as_str())
            );
        }
        assert!(topped >= 2, "the feed topped the queue up");
        assert_eq!(
            plays(&store),
            rig.queue()[..31].to_vec(),
            "the plays are exactly the tracks heard"
        );
        assert_whole_works(&rig, &pool, 1);
    }

    #[test]
    fn a_rekeyed_feed_plays_on_under_its_new_coordinator() {
        let mut rig = Rig::rooms(true, &[ROOM, "Study"]);
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // Transfer the actual source and queue, then follow its new topology
        // and event subscription, just as the daemon does after a move.
        let original = rig.coordinator.clone();
        let moved = moving::move_playback(
            &lan,
            &rig.houses,
            &resolve_room(&rig.houses, ROOM).unwrap(),
            &resolve_room(&rig.houses, "Study").unwrap(),
        )
        .unwrap()
        .new_coordinator;
        let successor = rig.sim.player("Study").unwrap();
        rig.houses[0].apply_topology(&get_zone_group_state(&lan, successor.ip).unwrap());
        rig.sid = rig
            ._events
            .subscribe_at(
                &format!("{}{}", successor.base_url, AV_TRANSPORT.event_path),
                &rig.sink.callback_url("successor"),
                600,
            )
            .unwrap()
            .sid;
        rig.coordinator = moved.clone();
        rig.playback = Playback::default();
        feed.rekey(&moved);
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT + 300), &mut store)
            .unwrap();
        let under = |zone: &PlayerId| store.recent_plays(Some(&zone.0), 500).unwrap().len();
        assert_eq!((under(&original), under(&moved)), (1, 1));
        assert!(feed.is_active());
        // Both plays still count against repeats, oldest first.
        let heard: Vec<String> = feed
            .history(&store, MIDNIGHT + 300)
            .unwrap()
            .into_iter()
            .map(|p| p.source_uri)
            .take(2)
            .collect();
        assert_eq!(heard, plays(&store));
        // Moving back keeps one key per zone.
        feed.rekey(&original);
        assert_eq!(feed.earlier, [moved.0.as_str()]);
    }

    /// The DJ's next pick for `feed` with `store`'s history, seed 7.
    fn first_pick<'p>(
        pool: &'p WorkPool,
        feed: &QueueFeed,
        store: &MemStore,
    ) -> crate::dj::PlannedWork<'p> {
        let history = feed.history(store, MIDNIGHT).unwrap();
        let ctx = PickContext {
            history: &history,
            now: Some(MIDNIGHT),
            local_hour: Some(20),
            ..PickContext::default()
        };
        pick_next(pool, &ctx, &DjConfig::default(), &mut Rng::new(7)).unwrap()
    }

    #[test]
    fn a_work_heard_lately_on_spotify_waits_like_one_played_here() {
        let pool = multi_movement_pool();
        let zone = PlayerId("RINCON_000000000000001400".into());
        let feed = QueueFeed::new(&zone, DjConfig::default(), 7);
        let mut store = MemStore::default();
        let planned = first_pick(&pool, &feed, &store);
        let movements: Vec<String> = planned
            .movements
            .iter()
            .map(|m| m.track.source_uri.clone())
            .collect();

        // The owner played that work on their phone an hour ago.
        let heard: Vec<(String, i64)> = movements
            .iter()
            .map(|uri| (uri.clone(), MIDNIGHT - 3600))
            .collect();
        store.save_spotify_heard(&heard).unwrap();
        let history = feed.history(&store, MIDNIGHT).unwrap();
        assert!(
            movements
                .iter()
                .all(|uri| history.contains(&PlayRecord::at(uri.clone(), MIDNIGHT - 3600))),
            "{history:?}"
        );
        let next = first_pick(&pool, &feed, &store);
        assert_ne!(
            next.work.work_key, planned.work.work_key,
            "heard lately, it waits its turn"
        );

        // A play recorded here that Spotify also lists counts once.
        store
            .record_play(&zone.0, &movements[0], MIDNIGHT - 3500)
            .unwrap();
        let history = feed.history(&store, MIDNIGHT).unwrap();
        let once = history
            .iter()
            .filter(|p| p.source_uri == movements[0])
            .count();
        assert_eq!(once, 1, "{history:?}");
    }

    #[test]
    fn a_work_another_room_played_or_queued_waits_here_too() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        // Another room's DJ, seed 7: it plays a work and queues the next.
        let mut there = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        there
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // Before its play is recorded, the playing movement already counts.
        let playing = rig.queue()[0].clone();
        assert!(
            there
                .on_or_ahead(MIDNIGHT)
                .iter()
                .any(|p| p.source_uri == playing)
        );
        rig.pump(&lan, &mut there, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let theirs: HashSet<String> = rig.queue().into_iter().collect();
        let ahead = there.on_or_ahead(MIDNIGHT);
        assert!(
            !plays(&store).is_empty(),
            "the other room's play is recorded"
        );
        assert!(!ahead.is_empty(), "the other room has movements waiting");
        assert!(ahead.iter().all(|p| theirs.contains(&p.source_uri)));

        // A DJ in this room, with nothing played here and the same seed.
        let zone = PlayerId("RINCON_000E58A0HERE001400".into());
        let here = QueueFeed::new(&zone, DjConfig::default(), 7);
        let planning = Planning {
            queued_elsewhere: &ahead,
            ..plan(&pool, MIDNIGHT)
        };
        let history = here.history(&store, MIDNIGHT).unwrap();
        let elsewhere = here.elsewhere(&store, &planning).unwrap();
        let ctx = PickContext {
            history: &history,
            elsewhere: &elsewhere,
            now: Some(MIDNIGHT),
            local_hour: Some(20),
            ..PickContext::default()
        };
        let pick = |ctx: &PickContext<'_>| {
            pick_next(&pool, ctx, &DjConfig::default(), &mut Rng::new(7))
                .unwrap()
                .movements
                .iter()
                .map(|m| m.track.source_uri.clone())
                .collect::<Vec<_>>()
        };
        let mine = pick(&ctx);
        assert!(
            mine.iter().all(|uri| !theirs.contains(uri)),
            "{mine:?} repeats the other room's {theirs:?}"
        );
        // This room's history alone would repeat the other room's work.
        let alone = pick(&PickContext {
            elsewhere: &[],
            ..ctx
        });
        assert!(alone.iter().any(|uri| theirs.contains(uri)), "{alone:?}");
    }

    /// A feed saved and read back, as across a daemon restart.
    fn reread(feed: &QueueFeed, seed: u64) -> QueueFeed {
        let saved = serde_json::to_string(&feed.snapshot().expect("a running feed")).unwrap();
        QueueFeed::restore(
            serde_json::from_str(&saved).unwrap(),
            DjConfig::default(),
            seed,
        )
    }

    #[test]
    fn a_restored_feed_plays_on_and_lets_go_of_a_queue_changed_meanwhile() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(plays(&store).len(), 1);

        // Restarted on the same track: it is not recorded again, and
        // nothing is queued.
        let mut feed = reread(&feed, 8);
        assert!(feed.is_active());
        assert_eq!(feed.coordinator(), rig.coordinator);
        rig.nudge();
        let queued = rig
            .pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!((queued, plays(&store).len()), (0, 1));

        // While the daemon is down, the music plays on into the last queued
        // work and the owner adds a track of their own.
        let saved = reread(&feed, 9);
        let last = started[1].first().unwrap();
        while rig.position() < last {
            rig.next();
        }
        rig.owner_adds(OWNER, false);
        rig.notifies();
        let mut feed = saved;
        rig.nudge();
        let queued = rig
            .pump(&lan, &mut feed, plan(&pool, MIDNIGHT + 600), &mut store)
            .unwrap();
        assert_eq!(queued, 1, "in the last queued work, it tops up");
        assert_eq!(feed.current().unwrap().title, started[1].title);
        assert_eq!(
            plays(&store).last().map(String::as_str),
            Some(started[1].tracks()[0])
        );
        let end = started[1].last().unwrap();
        assert_eq!(rig.queue()[end as usize], OWNER, "the owner's track stays");
        assert_eq!(feed.queued().last().unwrap().first(), Some(end + 2));
        assert_whole_works(&rig, &pool, end as usize + 2);

        // Down again, and the owner replaces the queue: restarted, the DJ
        // lets go and adds nothing.
        let saved = reread(&feed, 10);
        remove_all_tracks_from_queue(&lan, rig.host()).unwrap();
        rig.owner_adds(OWNER_2, false);
        control::play_queue_from(&lan, &rig.houses, &rig.coordinator, 1).unwrap();
        rig.notifies();
        let mut feed = saved;
        rig.nudge();
        let queued = rig
            .pump(&lan, &mut feed, plan(&pool, MIDNIGHT + 900), &mut store)
            .unwrap();
        assert_eq!(queued, 0);
        assert!(!feed.is_active() && feed.snapshot().is_none());
        assert_eq!(rig.queue(), [OWNER_2]);
    }

    #[test]
    fn a_failed_top_up_is_retried_and_a_half_queued_work_completed() {
        let mut rig = Rig::new();
        let flaky = Flaky::new(rig.lan.clone());
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 5);
        let started = feed
            .start(&rig.speakers(&flaky), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        // Walk to the second (last queued) work; entering it tops up — and
        // the top-up dies on its second movement.
        let second = started[1].first().unwrap();
        while rig.position() + 1 < second {
            rig.next();
            rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        flaky.fail_add_in(2);
        rig.next();
        let err = rig
            .pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap_err();
        assert!(err.to_string().contains("injected"), "{err}");
        let partial = feed.queued().last().unwrap().clone();
        assert!(
            !partial.is_whole(),
            "one movement made it, the rest did not"
        );
        assert_eq!(rig.queue().len(), partial.first().unwrap() as usize);

        // The next event for the same track retries: the half work is
        // completed in place, whole and in order.
        rig.nudge();
        rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let completed = feed
            .queued()
            .iter()
            .find(|w| w.work_key == partial.work_key)
            .unwrap();
        assert!(completed.is_whole());
        assert_whole_works(&rig, &pool, 1);

        // And playback carries on through it.
        for _ in 0..completed.movements.len() + 2 {
            rig.next();
            rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        assert_eq!(plays(&store), rig.queue()[..plays(&store).len()].to_vec());
    }

    #[test]
    fn play_next_from_the_app_is_followed_not_misrecorded() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 9);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert!(started[0].movements.len() > 1);

        // The owner taps "Play Next" in the Sonos app: it lands at position 2,
        // shifting every DJ movement after it.
        let owner = "spotify:track:0OwnerPlayNext00000001";
        let host = control::locate(&rig.houses, &rig.coordinator).unwrap().ip;
        let params = rig.sim.render_params(2).unwrap();
        add_uri_to_queue(
            &lan,
            host,
            &spotify_queue_uri(owner),
            &spotify_track_didl(owner, "Owner", &params),
            true,
        )
        .unwrap();
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(rig.position(), 2);
        assert!(feed.current().is_none(), "the owner's track isn't the DJ's");
        let shifted = feed.queued()[0].clone();
        assert_eq!(
            shifted.movements[1].position,
            Some(3),
            "the work moved down one"
        );

        // Back on the DJ's work, recorded correctly.
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(
            plays(&store),
            [
                shifted.movements[0].uri.clone(),
                shifted.movements[1].uri.clone()
            ]
        );

        // Skipping now lands on the next work's first movement, wherever it
        // moved to — not mid-work.
        let next = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(next.work_key, started[1].work_key);
        assert_eq!(rig.position(), next.first().unwrap());
        assert_eq!(
            rig.queue()[rig.position() as usize - 1],
            next.movements[0].uri
        );
    }

    #[test]
    fn skip_on_the_owners_item_or_the_last_work_never_replays_a_finished_one() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 11);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let first = started[0].clone();

        // Two skips before any event: the second finds no queued work after
        // the one just jumped to, so it queues one and plays that.
        let second = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        assert_eq!(second.work_key, started[1].work_key);
        let third = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        assert!(
            third.first().unwrap() > second.last().unwrap(),
            "a new work, after the last"
        );
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(rig.position(), third.first().unwrap());
        let seen: HashSet<&str> = [first.work_key.as_str(), second.work_key.as_str()].into();
        assert!(!seen.contains(third.work_key.as_str()));
        assert!(
            feed.queued().iter().all(|w| w.work_key != first.work_key),
            "finished works let go"
        );

        feed.stop(&rig.speakers(&lan)).unwrap();
        rig.notifies();
        let state = control::playback(&rig.lan, &rig.houses, &rig.coordinator)
            .unwrap()
            .transport
            .state;
        assert_eq!(state, TransportState::Stopped);
        assert!(feed.queued().is_empty() && feed.current().is_none());
    }

    const OWNER: &str = "spotify:track:0OwnerPlayNext00000001";
    const OWNER_2: &str = "spotify:track:0OwnerPlayNext00000002";

    #[test]
    fn play_next_then_an_immediate_skip_lands_on_the_next_work() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 9);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert!(started[0].movements.len() > 1);

        // "Play Next" lands right after the current track, and the owner
        // skips before its event arrives: where the next work used to start
        // is now the current work's last movement.
        rig.owner_adds(OWNER, true);
        let next = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        assert_eq!(next.work_key, started[1].work_key);
        assert_eq!(rig.position(), started[1].first().unwrap() + 1);
        assert_eq!(
            rig.queue()[rig.position() as usize - 1],
            next.movements[0].uri,
            "the next work's first movement, not the current work's last"
        );
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        // Another "Play Next", heard only through its event (the same track
        // plays on; the queue grew): the waiting works move down with it.
        let before: Vec<Option<u32>> = feed.queued().iter().map(QueuedWork::first).collect();
        rig.owner_adds(OWNER_2, true);
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let after: Vec<Option<u32>> = feed.queued().iter().map(QueuedWork::first).collect();
        let at = rig.position();
        for (was, now) in before.iter().zip(&after) {
            let shifted = was.map(|p| if p > at { p + 1 } else { p });
            assert_eq!(*now, shifted, "{before:?} -> {after:?}");
        }
        for work in feed.queued() {
            for m in work.movements.iter().filter(|m| m.position.is_some()) {
                assert_eq!(rig.queue()[m.position.unwrap() as usize - 1], m.uri);
            }
        }
    }

    #[test]
    fn a_copy_queued_ahead_of_a_dj_movement_does_not_capture_it() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 9);
        feed.lookahead = 2;
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        // On the current work's last movement, the owner plays next the very
        // track the waiting work opens with.
        while rig.position() < started[0].last().unwrap() {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        let waiting = &started[1];
        rig.owner_adds(&waiting.movements[0].uri, true);
        // Either identical opening movement fits the retained sequence.
        // Contiguity cannot prove which copy is ours, so retire that whole
        // work and skip to its uniquely identified successor.
        let queue = rig.queue();
        let next = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        assert_eq!(next.work_key, started[2].work_key);
        assert_eq!(rig.position(), started[2].first().unwrap() + 1);
        assert_eq!(rig.queue(), queue, "both identical copies stay untouched");
        assert!(!feed.queued().iter().any(|w| w.work_key == waiting.work_key));
    }

    #[test]
    fn a_cleared_or_replaced_queue_lets_the_dj_go() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 13);
        feed.start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();

        // The owner replaces the queue with two tracks of their own: shorter
        // than the DJ's, and none of it the DJ's.
        remove_all_tracks_from_queue(&lan, rig.host()).unwrap();
        rig.owner_adds(OWNER, false);
        rig.owner_adds(OWNER_2, false);
        control::play_queue_from(&lan, &rig.houses, &rig.coordinator, 1).unwrap();
        let queued = rig
            .pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(queued, 0);
        assert!(!feed.is_active() && feed.queued().is_empty());
        assert_eq!(rig.queue(), [OWNER, OWNER_2], "nothing added to theirs");

        // Later events change nothing, and a skip says why it can't.
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(rig.queue().len(), 2);
        let err = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap_err();
        assert!(matches!(err, FeedError::Inactive), "{err}");
        assert_eq!(rig.queue().len(), 2);

        // Started again, the DJ queues after the owner's tracks.
        let again = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        assert_eq!(again[0].first(), Some(3));
        assert!(feed.is_active());
    }

    #[test]
    fn removals_move_the_recorded_play_and_a_removed_work_is_not_sought() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        control::queue_spotify_tracks(&lan, &rig.houses, &rig.coordinator, &[(OWNER, "Owner")])
            .unwrap();
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 17);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        assert_eq!(started[0].first(), Some(2));
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!((rig.position(), plays(&store).len()), (3, 2));

        // The owner removes their own item ahead: the playing movement moves
        // from 3 to 2 and is not recorded a second time.
        rig.owner_removes(1);
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(rig.position(), 2);
        assert_eq!(plays(&store).len(), 2, "{:?}", plays(&store));
        assert_eq!(
            feed.current().and_then(|w| w.track_at(2)),
            Some(rig.queue()[1].as_str())
        );
        rig.next();
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert_eq!(plays(&store), rig.queue()[..3].to_vec());

        // The owner removes the waiting work outright, and skips before the
        // events arrive: the DJ queues a fresh work rather than seeking to
        // where the removed one was (past the end of the queue by now).
        let waiting = feed.queued().last().unwrap().clone();
        let mut gone: Vec<u32> = waiting
            .movements
            .iter()
            .filter_map(|m| m.position)
            .collect();
        gone.sort_unstable();
        for position in gone.into_iter().rev() {
            rig.owner_removes(position);
        }
        let len = rig.queue().len();
        let next = feed
            .skip(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .clone();
        assert_ne!(next.work_key, waiting.work_key);
        assert_eq!(next.first(), Some(u32::try_from(len).unwrap() + 1));
        assert_eq!(rig.position(), next.first().unwrap());
        assert_eq!(rig.queue()[len], next.movements[0].uri);
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
    }

    #[test]
    fn a_half_queued_work_is_completed_in_place_ahead_of_later_items() {
        let mut rig = Rig::new();
        let flaky = Flaky::new(rig.lan.clone());
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 5);
        let started = feed
            .start(&rig.speakers(&flaky), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let second = started[1].first().unwrap();
        while rig.position() + 1 < second {
            rig.next();
            rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        flaky.fail_add_in(2);
        rig.next();
        rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap_err();
        let partial = feed.queued().last().unwrap().clone();
        assert!(!partial.is_whole());
        let first = partial.first().unwrap() as usize;

        // Before the retry the owner queues a track: it lands right after
        // the half work's first movement. The retry fills the work in ahead
        // of it rather than leaving a fragment.
        rig.owner_adds(OWNER, false);
        rig.nudge();
        rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        let whole = partial.tracks().len();
        let queue = rig.queue();
        assert_eq!(queue[first - 1..first - 1 + whole], partial.tracks()[..]);
        assert_eq!(queue[first - 1 + whole], OWNER, "the owner's track follows");
        let completed = feed
            .queued()
            .iter()
            .find(|w| w.work_key == partial.work_key)
            .unwrap();
        assert!(completed.is_whole());
        for work in feed.queued() {
            for m in &work.movements {
                let at = m.position.unwrap() as usize;
                assert_eq!(queue[at - 1], m.uri, "the feed knows where it all is");
            }
        }

        // Playback runs on through the current work, the completed one whole,
        // then the owner's track (not recorded as the DJ's), then the DJ's
        // next work.
        let owner_at = first + whole;
        while (rig.position() as usize) <= owner_at {
            rig.next();
            rig.pump(&flaky, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        let plays = plays(&store);
        let i = plays
            .iter()
            .position(|p| *p == partial.movements[0].uri)
            .unwrap();
        assert_eq!(plays[i..i + whole], partial.tracks()[..]);
        assert_eq!(plays.len(), i + whole + 1, "{plays:?}");
        assert!(!plays.iter().any(|p| p == OWNER));
        assert!(feed.current().is_some(), "on the DJ's next work");
    }

    #[test]
    fn a_library_without_classical_music_feeds_the_queue() {
        let mut rig = Rig::new();
        let lan = rig.lan.clone();
        // As a sync leaves it: the cache, then the pool the daemon builds.
        let mut store = MemStore::default();
        let sync = apply_library_read(&mut store, &song_items()).unwrap();
        assert_eq!((sync.candidates, sync.classical), (25, 0));
        let pool = WorkPool::new(&pool_from_store(&store).unwrap());
        assert_eq!(pool.len(), 26, "the explicit song is in, flagged");
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);

        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        assert_eq!(started.len(), 2, "the first song and one more");
        assert_eq!(rig.queue().len(), 2, "a song is one track");
        rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        for _ in 0..4 {
            rig.next();
            rig.pump(&lan, &mut feed, plan(&pool, MIDNIGHT), &mut store)
                .unwrap();
        }
        let played = plays(&store);
        assert_eq!(played.len(), 5, "{played:?}");
        assert!(played.iter().all(|uri| pool.work_of(uri).is_some()));
        assert!(
            rig.queue().len() > usize::try_from(rig.position()).unwrap(),
            "a song is always waiting"
        );
        assert_whole_works(&rig, &pool, 1);
    }

    #[test]
    fn the_owners_queue_is_left_alone_and_dead_ends_are_explained() {
        let rig = Rig::new();
        let lan = rig.lan.clone();
        let owner = "spotify:track:0OwnerQueued0000000001";
        let at =
            control::queue_spotify_tracks(&lan, &rig.houses, &rig.coordinator, &[(owner, "Owner")])
                .unwrap();
        assert_eq!(at, Some(1));
        let pool = works_of(&shelf_items(1));
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 3);
        let started = feed
            .start(&rig.speakers(&lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        assert_eq!(
            started[0].first(),
            Some(2),
            "appended after the owner's item"
        );
        assert_eq!(rig.queue()[0], owner);
        assert_eq!(rig.position(), 2, "plays from the DJ's first work");
        let queue_len = rig.queue().len();

        let empty = WorkPool::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 3);
        let err = feed
            .start(&rig.speakers(&lan), plan(&empty, MIDNIGHT), &mut store)
            .unwrap_err();
        assert!(matches!(err, FeedError::EmptyPool), "{err}");
        assert!(
            !feed.is_active() && feed.snapshot().is_none(),
            "a start that queued nothing lets go"
        );
        // A library of explicit songs only, with explicit tracks off: not an
        // empty library, so the DJ says what keeps the works out.
        let explicit: Vec<_> = song_items().into_iter().filter(|i| i.explicit).collect();
        let kept_out = works_of(&explicit);
        assert!(!kept_out.is_empty());
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 3);
        let err = feed
            .start(&rig.speakers(&lan), plan(&kept_out, MIDNIGHT), &mut store)
            .unwrap_err();
        assert!(
            matches!(&err, FeedError::NothingAllowed(why) if why.contains("explicit")),
            "{err}"
        );

        // No favorite, cached template, or current native Spotify source.
        // A prior native queue can now provide usable renderer evidence.
        fsonos_proto::control::set_av_transport_uri(
            &lan,
            rig.host(),
            "http://example.invalid/no-spotify-template.flac",
            "",
        )
        .unwrap();
        let bare = Flaky {
            no_favorites: true,
            ..Flaky::new(lan.clone())
        };
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 3);
        let err = feed
            .start(
                &rig.speakers(&bare),
                plan(&pool, MIDNIGHT),
                &mut MemStore::default(),
            )
            .unwrap_err();
        assert!(matches!(err, FeedError::NoRenderParams), "{err}");
        assert!(err.to_string().contains("Sonos favorites"));
        assert!(!feed.is_active());
        assert_eq!(rig.queue().len(), queue_len, "dead ends queue nothing");

        // Once learned, the store's cached render parameters keep the DJ
        // working even if the household's Spotify track favorite is removed.
        let started = feed
            .start(&rig.speakers(&bare), plan(&pool, MIDNIGHT), &mut store)
            .unwrap();
        assert!(!started.is_empty());
    }
}
