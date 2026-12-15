//! The daemon's event stream: what changed in the house, as numbered events
//! a client can resume from (`GET /events`, server-sent events).
//!
//! One [`EventBus`] per daemon. The live model's changes are published to it
//! ([`EventBus::publish_live`]), and so is every logged action and every
//! change in what the DJ plays or picks. The bus keeps the last [`RING`]
//! events, so a client that reconnects with
//! `Last-Event-ID` (or `?since=<id>`) gets what it missed. One that has
//! fallen further behind gets an `events.reset` event first and should read
//! the state afresh (`GET /zones` and the affected zone states). A lost
//! publication inside the daemon invalidates the journal in the same way,
//! including when no further event arrives.
//!
//! | `event:` | `data:` |
//! |---|---|
//! | `zone.state` | `{player, room, transport?, transport_status?, track?, volume?, mute?, group_volume?, group_mute?, queue_length?, queue_changed?, metadata_changed?, source_changed?, shuffle?, repeat?, play_mode?, crossfade?}`: only what changed (`repeat`: `off`, `all` or `one`; `play_mode` as `set_play_mode` takes it) |
//! | `topology.changed` | `{households, rooms}` (read `GET /zones` for the new shape) |
//! | `player.health` | `{player, room, health}`: `healthy`, `degraded` or `offline` |
//! | `catalog.changed` | `{player, room?, household?, favorites, playlists}`: reread the indicated native household catalogs; no catalog contents or revision is implied |
//! | `action.logged` | the action as `GET /actions` shows it |
//! | `dj.status` | `{player, zone, running, now?, next, steering, problem?}` as `GET /zones/{room}/dj` shows it: what the DJ plays, the works it picked next and why, its steering, and what it last ran into feeding the queue (`problem`), sent when that changes (a pick, a new work, a start, skip, stop or steer, a top-up that fails) |
//! | `events.reset` | `{oldest}`: events before it are gone |
//!
//! `metadata_changed: true` asks clients to reread the zone's track details,
//! including for a radio song whose stream URI did not change. It does not
//! mean the queue advanced or authorize playback or artwork from another host.
//!
//! `queue_changed: true` invalidates the speaker queue even when its length,
//! current track and playback state stayed unchanged. Reread its revision and
//! ordered contents before acting on saved positions or selections.
//!
//! `source_changed: true` asks clients to reread playback when the active
//! AVTransport source changes, even if the current track and transport state
//! do not. It does not expose the source URI or imply that a track advanced.
//!
//! `transport_status` carries the speaker's status (`OK`, `ERROR_OCCURRED`,
//! or another wire value). An explicit `null` clears a previously reported
//! status to unknown. A status change can arrive without a transport change.
//!
//! While nothing happens the stream sends a `: heartbeat` comment every
//! [`HEARTBEAT`], so proxies and clients can tell a quiet house from a dead
//! connection.
//!
//! A client that can't read a stream (an agent's tool call, say) asks
//! `GET /events?wait=<secs>` instead, or calls the `events` tool
//! ([`Surface::events_after`]): one JSON answer with the events after `since`,
//! waiting up to `wait` seconds (at most [`MAX_WAIT`]) for one.
//!
//! The frames are written here: `fastapi_core::sse` exists in fastapi_rust's
//! source at the pinned revision but is not compiled into the crate (no
//! `mod sse`), so the stream goes out through the public streaming body
//! ([`fastapi::ResponseBody::stream`]) instead.

use fastapi::{JsonSchema, Response, ResponseBody, fastapi_openapi};
use fsonos_core::HouseholdState;
use fsonos_core::live::{Live, LiveEvent};
use fsonos_core::reconcile::Health;
use fsonos_types::PlayerId;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::failure::{ErrorCode, Failure};
use crate::surface::Surface;
use crate::zones::transport_state_name;
use fsonos_core::policy::Client;
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod content_tests;
mod delivery;
#[cfg(test)]
mod metadata_tests;
mod polling;
#[cfg(test)]
mod resync_tests;
#[cfg(test)]
mod source_tests;
mod wake;

pub use delivery::EventStream;
pub use wake::MAX_READERS as MAX_EVENT_READERS;

/// How many events the bus keeps for clients that reconnect.
pub const RING: usize = 1024;

/// How often a quiet stream sends a heartbeat comment.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// The longest a long poll (`GET /events?wait=`, the `events` tool) waits.
pub const MAX_WAIT: Duration = Duration::from_mins(1);

/// One event, as a long poll answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventDto {
    /// Increasing from 1: pass the newest you have as `since`.
    pub id: u64,
    /// What happened: `zone.state`, `topology.changed`, `player.health`,
    /// `action.logged`, `dj.status` or `catalog.changed` (see the event stream's table).
    pub event: String,
    /// The details: for `zone.state`, only what changed.
    pub data: Value,
}

/// The house's changes after `since`, in one answer (`GET /events?wait=`,
/// the `events` tool).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsDto {
    /// Oldest first.
    pub events: Vec<EventDto>,
    /// The newest event id: pass it as `since` next time.
    pub last_id: u64,
    /// Set when continuity after `since` was lost, either here or upstream:
    /// the oldest retained id (the next id when none remain). Read current
    /// zones, playback and DJ state again instead of replaying actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<u64>,
}

/// Journal cursors for a trusted in-process resource publisher, without
/// event payloads. External subscriptions and document reads still require
/// their own caller's authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceChanges {
    /// The newest cursor, including invalidations with no retained event.
    pub last_id: u64,
    /// Continuity was lost before this oldest retained cursor.
    pub reset: Option<u64>,
}

impl Surface {
    /// The house's changes after `since` (`events`, read-only; from now when
    /// `None`), waiting up to `wait` (at most [`MAX_WAIT`]) for one.
    ///
    /// # Errors
    /// `POLICY_DENIED`, or `NOT_IMPLEMENTED` off the daemon's live model.
    /// Blocks the calling thread for the wait: a server answers with
    /// [`poll_response`] instead.
    pub fn events_after(
        &self,
        client: &Client,
        since: Option<u64>,
        wait: Duration,
    ) -> Result<EventsDto, Failure> {
        let bus = self.events(client)?;
        let since = since.unwrap_or_else(|| bus.last_id());
        Ok(poll(&bus, since, wait))
    }
}

/// The events after `since`, waiting up to `wait` (at most [`MAX_WAIT`]).
fn poll(bus: &EventBus, since: u64, wait: Duration) -> EventsDto {
    let deadline = Instant::now() + wait.min(MAX_WAIT);
    let mut ring = bus.ring.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if since != ring.last || left.is_zero() {
            return ring.snapshot(since);
        }
        ring = bus
            .arrived
            .wait_timeout(ring, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn unavailable(error: &std::io::Error) -> Failure {
    Failure::new(
        ErrorCode::NotReady,
        format!("event delivery unavailable: {error}"),
    )
    .with_hint("Close an unused event connection, then reconnect.")
}

/// `GET /events?wait=`: one coherent JSON observation. Waiting HTTP bodies
/// share the SSE deadline worker and reader budget, not a thread per poll.
/// Ready and zero-wait reads need no reader slot, even at capacity.
#[must_use]
pub fn poll_response(bus: Arc<EventBus>, since: u64, wait: Duration) -> Response {
    let ready = {
        let ring = bus.ring.lock().unwrap_or_else(PoisonError::into_inner);
        (since != ring.last || wait.is_zero()).then(|| ring.snapshot(since))
    };
    if let Some(ready) = ready {
        return Response::json(&ready)
            .unwrap_or_else(|error| {
                Failure::new(ErrorCode::Internal, error.to_string()).http_response()
            })
            .header("cache-control", "no-cache");
    }
    match polling::PollStream::open(bus, since, wait) {
        Ok(stream) => Response::ok()
            .header("content-type", "application/json")
            .header("cache-control", "no-cache")
            .body(ResponseBody::stream(stream)),
        Err(failure) => failure.http_response().header("retry-after", "1"),
    }
}

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Increasing from 1; the SSE `id:`.
    pub id: u64,
    /// The SSE `event:` (see the module docs).
    pub kind: &'static str,
    pub data: Value,
}

impl Event {
    /// The SSE frame: `id:`, `event:` and one `data:` line per line.
    #[must_use]
    pub fn frame(&self) -> Vec<u8> {
        frame(Some(self.id), self.kind, &self.data.to_string())
    }
}

fn frame(id: Option<u64>, kind: &str, data: &str) -> Vec<u8> {
    let mut out = String::new();
    if let Some(id) = id {
        out.push_str("id: ");
        out.push_str(&id.to_string());
        out.push('\n');
    }
    out.push_str("event: ");
    out.push_str(kind);
    out.push('\n');
    for line in data.split('\n') {
        out.push_str("data: ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out.into_bytes()
}

/// `events.reset`: events before `oldest` are gone; read the state afresh.
fn reset(oldest: u64) -> Vec<u8> {
    frame(
        None,
        "events.reset",
        &json!({ "oldest": oldest }).to_string(),
    )
}

const HEARTBEAT_FRAME: &[u8] = b": heartbeat\n\n";

/// The daemon's event bus; see the module docs.
#[derive(Debug, Default)]
pub struct EventBus {
    ring: Mutex<Ring>,
    arrived: Condvar,
    wake: Arc<wake::WakeHub>,
}

#[derive(Debug, Default)]
struct Ring {
    /// The id the next event gets, less one.
    last: u64,
    events: VecDeque<Event>,
}

impl Ring {
    fn oldest(&self) -> u64 {
        self.events
            .front()
            .map_or(self.last.saturating_add(1), |event| event.id)
    }

    fn needs_reset(&self, after: u64) -> bool {
        after > self.last || after < self.oldest().saturating_sub(1)
    }

    /// Reset and cursor information from the same lock as the returned events.
    fn snapshot(&self, after: u64) -> EventsDto {
        let reset = self.needs_reset(after).then(|| self.oldest());
        let after = reset.map_or(after, |oldest| oldest.saturating_sub(1));
        let events: Vec<EventDto> = self
            .events
            .iter()
            .filter(|event| event.id > after)
            .map(|event| EventDto {
                id: event.id,
                event: event.kind.to_owned(),
                data: event.data.clone(),
            })
            .collect();
        EventsDto {
            last_id: events.last().map_or(after, |event| event.id),
            events,
            reset,
        }
    }

    /// The retained events after `after`, or the oldest retained id when
    /// some event after `after` has already been dropped.
    fn after(&self, after: u64) -> Result<Vec<Event>, u64> {
        let oldest = self.oldest();
        // Past the newest too: an id from before the daemon restarted.
        if self.needs_reset(after) {
            return Err(oldest);
        }
        Ok(self
            .events
            .iter()
            .filter(|e| e.id > after)
            .cloned()
            .collect())
    }
}

impl EventBus {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish an event; returns its id.
    pub fn publish(&self, kind: &'static str, data: Value) -> u64 {
        let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        ring.last += 1;
        let id = ring.last;
        ring.events.push_back(Event { id, kind, data });
        while ring.events.len() > RING {
            ring.events.pop_front();
        }
        drop(ring);
        self.arrived.notify_all();
        self.wake.notify();
        id
    }

    /// Fence all earlier cursors after upstream loss. Advancing the cursor
    /// without retaining a delta creates a detectable gap even for a reader
    /// that consumed the previously newest event. Existing SSE and JSON reset
    /// handling then works without another publication or a new wire format.
    fn invalidate(&self) {
        let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        ring.last += 1;
        ring.events.clear();
        drop(ring);
        self.arrived.notify_all();
        self.wake.notify();
    }

    /// The newest event or invalidation cursor (0 before any).
    #[must_use]
    pub fn last_id(&self) -> u64 {
        self.ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last
    }

    /// Wait for journal activity without copying any event data.
    pub(crate) fn resource_changes_after(
        &self,
        since: Option<u64>,
        wait: Duration,
    ) -> ResourceChanges {
        let deadline = Instant::now() + wait.min(MAX_WAIT);
        let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        let since = since.unwrap_or(ring.last);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if since != ring.last || left.is_zero() {
                return ResourceChanges {
                    last_id: ring.last,
                    reset: ring.needs_reset(since).then(|| ring.oldest()),
                };
            }
            ring = self
                .arrived
                .wait_timeout(ring, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The retained events after `after`; `Err(oldest)` when some of them
    /// have already left the ring.
    pub fn after(&self, after: u64) -> Result<Vec<Event>, u64> {
        self.ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .after(after)
    }

    /// Publish what the live model saw, naming rooms from `households`.
    pub fn publish_live(&self, event: &LiveEvent, households: &[HouseholdState]) {
        match event {
            LiveEvent::Resync => self.invalidate(),
            LiveEvent::Playback { player, changes } => {
                let mut data = player_fields(player, households);
                if let Some((_, now)) = changes.transport {
                    data.insert("transport".into(), json!(transport_state_name(now)));
                }
                if let Some((_, status)) = &changes.transport_status {
                    data.insert("transport_status".into(), json!(status));
                }
                if let Some((_, track)) = &changes.track {
                    data.insert("track".into(), json!(track));
                }
                if changes.media_uri.is_some() {
                    // A retained queue and a temporary source can name the same
                    // track. Invalidate views without exposing source addresses.
                    data.insert("source_changed".into(), json!(true));
                }
                if changes.metadata_changed {
                    // Details belong to the current state, not an inferred
                    // track transition or an arbitrary artwork URL to fetch.
                    data.insert("metadata_changed".into(), json!(true));
                }
                if let Some(volume) = changes.volume {
                    data.insert("volume".into(), json!(volume));
                }
                if let Some(mute) = changes.mute {
                    data.insert("mute".into(), json!(mute));
                }
                if let Some(volume) = changes.group_volume {
                    data.insert("group_volume".into(), json!(volume));
                }
                if let Some(mute) = changes.group_mute {
                    data.insert("group_mute".into(), json!(mute));
                }
                if let Some(enabled) = changes.crossfade {
                    data.insert("crossfade".into(), json!(enabled));
                }
                if let Some(length) = changes.queue_length {
                    data.insert("queue_length".into(), json!(length));
                }
                if let Some(mode) = changes
                    .play_mode
                    .as_deref()
                    .and_then(fsonos_types::PlayMode::from_wire)
                {
                    let (shuffle, repeat) = crate::zones::shuffle_and_repeat(mode);
                    data.insert("shuffle".into(), json!(shuffle));
                    data.insert("repeat".into(), json!(repeat));
                    data.insert("play_mode".into(), json!(mode.as_str()));
                }
                self.publish("zone.state", Value::Object(data));
            }
            LiveEvent::ContentChanged { player, changes } => {
                if changes.queue {
                    let mut data = player_fields(player, households);
                    data.insert("queue_changed".into(), json!(true));
                    self.publish("zone.state", Value::Object(data));
                }
                if changes.favorites || changes.playlists {
                    let mut data = player_fields(player, households);
                    let labels = fsonos_core::rooms::household_labels(households);
                    if let Some((_, label)) = households
                        .iter()
                        .zip(labels)
                        .find(|(household, _)| household.player(player).is_some())
                    {
                        data.insert("household".into(), json!(label));
                    }
                    data.insert("favorites".into(), json!(changes.favorites));
                    data.insert("playlists".into(), json!(changes.playlists));
                    self.publish("catalog.changed", Value::Object(data));
                }
            }
            LiveEvent::Topology => {
                let rooms: usize = households.iter().map(|h| h.rooms.len()).sum();
                self.publish(
                    "topology.changed",
                    json!({ "households": households.len(), "rooms": rooms }),
                );
            }
            LiveEvent::Health { player, health } => {
                let mut data = player_fields(player, households);
                let health = match health {
                    Health::Healthy => "healthy",
                    Health::Degraded => "degraded",
                    Health::Offline => "offline",
                };
                data.insert("health".into(), json!(health));
                self.publish("player.health", Value::Object(data));
            }
        }
    }
}

/// Publish every change `live` sees to `bus`, on a thread that ends with
/// the model.
pub fn feed(bus: &Arc<EventBus>, live: &Arc<Live>) {
    let changes = live.subscribe();
    let model: Weak<Live> = Arc::downgrade(live);
    let bus = Arc::clone(bus);
    let _ = std::thread::Builder::new()
        .name("fsonos-event-bus".into())
        .spawn(move || {
            while let Ok(change) = changes.recv() {
                let households = model.upgrade().map_or_default(|l| l.households());
                bus.publish_live(&change, &households);
            }
        });
}

/// `{player, room}` for `player` (`room` when the households know it).
fn player_fields(player: &PlayerId, households: &[HouseholdState]) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("player".into(), json!(player.0));
    let room = households
        .iter()
        .flat_map(|h| &h.rooms)
        .find(|r| r.players.contains(player) || r.missing.contains(player));
    if let Some(room) = room {
        data.insert("room".into(), json!(room.name));
    }
    data
}

/// `GET /events`: the server-sent events after `after`, as they happen.
/// Capacity or deadline-worker failure is reported before sending an SSE body.
#[must_use]
pub fn response(bus: Arc<EventBus>, after: u64) -> Response {
    match try_stream(bus, after) {
        Ok(stream) => Response::ok()
            .header("content-type", b"text/event-stream".to_vec())
            .header("cache-control", b"no-cache".to_vec())
            .header("x-accel-buffering", b"no".to_vec())
            .body(ResponseBody::stream(stream)),
        Err(failure) => failure.http_response().header("retry-after", "1"),
    }
}

/// Admit an SSE reader. Readers share the retained journal and one lazy
/// deadline worker; dropping a stream releases its capacity immediately.
/// SSE and waiting HTTP long polls share [`MAX_EVENT_READERS`] reader slots.
pub fn try_stream(bus: Arc<EventBus>, after: u64) -> Result<EventStream, Failure> {
    EventStream::open(bus, after)
}

/// The SSE frames after `after`, as the caller consumes them. A lagging
/// reader receives `events.reset` then the retained events, not a private
/// backlog. Admission failure yields one `events.unavailable` frame and ends;
/// use [`try_stream`] to handle it before beginning an HTTP response.
#[must_use]
pub fn stream(bus: Arc<EventBus>, after: u64) -> EventStream {
    try_stream(bus, after).unwrap_or_else(|failure| EventStream::unavailable(&failure))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(bus: &EventBus, n: usize) {
        for i in 0..n {
            bus.publish("zone.state", json!({ "n": i }));
        }
    }

    #[test]
    fn ids_increase_and_resume_returns_what_was_missed() {
        let bus = EventBus::new();
        assert_eq!(bus.last_id(), 0);
        assert_eq!(bus.after(0), Ok(Vec::new()));
        publish(&bus, 3);
        assert_eq!(bus.last_id(), 3);
        let missed = bus.after(1).unwrap();
        assert_eq!(missed.iter().map(|e| e.id).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(bus.after(3), Ok(Vec::new()));
    }

    #[test]
    fn an_id_from_before_a_restart_is_a_gap() {
        let bus = EventBus::new();
        assert_eq!(bus.after(5000), Err(1), "nothing yet: start over from 1");
        publish(&bus, 3);
        assert_eq!(bus.after(5000), Err(1));
        let answer = poll(&bus, 5000, Duration::ZERO);
        assert_eq!(answer.reset, Some(1));
        assert_eq!(answer.events.len(), 3);
        assert_eq!(answer.last_id, 3);
    }

    #[test]
    fn the_ring_keeps_the_last_thousand_and_reports_a_gap() {
        let bus = EventBus::new();
        publish(&bus, RING + 10);
        // Events 1..=10 are gone.
        assert_eq!(bus.after(0), Err(11));
        assert_eq!(bus.after(9), Err(11));
        // Resuming from just before the oldest kept one loses nothing.
        let all = bus.after(10).unwrap();
        assert_eq!(all.len(), RING);
        assert_eq!(all[0].id, 11);
    }

    #[test]
    fn frames_follow_the_sse_wire_format() {
        let event = Event {
            id: 7,
            kind: "zone.state",
            data: json!({ "volume": 30 }),
        };
        assert_eq!(
            String::from_utf8(event.frame()).unwrap(),
            "id: 7\nevent: zone.state\ndata: {\"volume\":30}\n\n"
        );
        assert_eq!(
            String::from_utf8(frame(None, "x", "a\nb")).unwrap(),
            "event: x\ndata: a\ndata: b\n\n"
        );
    }

    #[test]
    fn live_changes_name_the_room_and_only_what_changed() {
        let bus = EventBus::new();
        let households = crate::zones::fixtures::households();
        let player = crate::zones::fixtures::id("RINCON_DEN");
        let changes = fsonos_core::playback::Changes {
            volume: Some(30),
            ..Default::default()
        };
        bus.publish_live(&LiveEvent::Playback { player, changes }, &households);
        let event = &bus.after(0).unwrap()[0];
        assert_eq!(event.kind, "zone.state");
        assert_eq!(event.data["volume"], 30);
        assert!(event.data["room"].is_string(), "{}", event.data);
        assert!(event.data.get("transport").is_none());
    }

    #[test]
    fn renderer_status_only_events_report_failure_recovery_and_unknown() {
        let bus = EventBus::new();
        let households = crate::zones::fixtures::households();
        let player = crate::zones::fixtures::id("RINCON_DEN");
        let mut previous = None;
        for status in [Some("ERROR_OCCURRED"), Some("OK"), None] {
            let current = status.map(str::to_owned);
            let changes = fsonos_core::playback::Changes {
                transport_status: Some((previous, current.clone())),
                ..Default::default()
            };
            bus.publish_live(
                &LiveEvent::Playback {
                    player: player.clone(),
                    changes,
                },
                &households,
            );
            let events = bus.after(0).unwrap();
            let event = events.last().unwrap();
            assert_eq!(event.kind, "zone.state");
            assert_eq!(event.data.get("transport_status"), Some(&json!(status)));
            assert!(event.data.get("transport").is_none());
            assert!(event.data.get("track").is_none());
            previous = current;
        }
        assert_eq!(bus.after(0).unwrap().len(), 3);
    }

    #[test]
    fn group_mute_only_events_publish_both_mute_and_unmute() {
        let bus = EventBus::new();
        let households = crate::zones::fixtures::households();
        let player = crate::zones::fixtures::id("RINCON_DEN");
        for mute in [true, false] {
            bus.publish_live(
                &LiveEvent::Playback {
                    player: player.clone(),
                    changes: fsonos_core::playback::Changes {
                        group_mute: Some(mute),
                        ..Default::default()
                    },
                },
                &households,
            );
            let events = bus.after(0).unwrap();
            let event = events.last().unwrap();
            assert_eq!(event.kind, "zone.state");
            assert_eq!(event.data["group_mute"], json!(mute));
            assert_eq!(event.data["room"], "Den");
            for unrelated in ["mute", "volume", "group_volume", "transport", "track"] {
                assert!(event.data.get(unrelated).is_none(), "{unrelated}");
            }
        }
        assert_eq!(bus.after(0).unwrap().len(), 2);
    }

    #[test]
    fn crossfade_only_changes_publish_both_enabled_and_disabled() {
        let bus = EventBus::new();
        let households = crate::zones::fixtures::households();
        let player = crate::zones::fixtures::id("RINCON_DEN");
        for enabled in [true, false] {
            let changes = fsonos_core::playback::Changes {
                crossfade: Some(enabled),
                ..Default::default()
            };
            bus.publish_live(
                &LiveEvent::Playback {
                    player: player.clone(),
                    changes,
                },
                &households,
            );
            let events = bus.after(0).unwrap();
            let event = events.last().unwrap();
            assert_eq!(event.kind, "zone.state");
            assert_eq!(event.data["crossfade"], json!(enabled));
            assert!(event.data.get("shuffle").is_none());
            assert!(event.data.get("transport").is_none());
        }
        assert_eq!(bus.after(0).unwrap().len(), 2);
    }

    #[test]
    fn a_play_mode_change_says_shuffle_and_repeat() {
        let bus = EventBus::new();
        let households = crate::zones::fixtures::households();
        let player = crate::zones::fixtures::id("RINCON_DEN");
        let changes = fsonos_core::playback::Changes {
            play_mode: Some("REPEAT_ALL".into()),
            ..Default::default()
        };
        bus.publish_live(&LiveEvent::Playback { player, changes }, &households);
        let event = &bus.after(0).unwrap()[0];
        assert_eq!(event.data["shuffle"], json!(false), "{}", event.data);
        assert_eq!(event.data["repeat"], "all", "{}", event.data);
        assert_eq!(event.data["play_mode"], "REPEAT_ALL", "{}", event.data);
        assert!(event.data.get("volume").is_none());
    }
}
