//! The real LAN transport over asupersync: SOAP POST and HTTP GET to players,
//! the SSDP `M-SEARCH`, GENA SUBSCRIBE / renew / UNSUBSCRIBE, and the
//! [`EventSink`] that receives the players' NOTIFY callbacks (and can serve
//! them announcement clips, see [`MediaFiles`]).
//!
//! Requests run on lanes: one per address a request goes to (each player),
//! one for discovery and one for route lookups. Each lane is a worker thread
//! that owns a current-thread asupersync runtime and runs its requests to
//! completion, in order, so one player's requests keep their order while a
//! player that doesn't answer (each request waits out its timeout) or a
//! survey's listening window holds up only its own lane, never control of
//! the other players. An HTTP request's deadline includes admission and
//! waiting in its lane: an expired queued request is never sent. Lanes start
//! on first use. Callers are ordinary
//! synchronous code (the protocol and core logic stay pure), and because
//! they never run on a lane's thread they may call in from anywhere,
//! including from inside another asupersync runtime such as the MCP
//! server's, without nesting `block_on`. A discovery is one request: its
//! SSDP and mDNS searches listen side by side, so a survey waits once for
//! both.
//! Device-description batches admit at most [`MAX_DESCRIPTION_READS`] reads
//! at once through those same lanes. Slow players no longer serialize a survey;
//! the results keep discovery order and cancellation stops further admissions.
//! SOAP, GENA and device-description reads stay on the requested endpoint:
//! redirects cannot substitute another speaker's identity or receive a write.
//! Byte reads for artwork retain their ordinary redirect support.

use crate::gena::{self, Notify, Subscription};
use crate::mdns;
use crate::ssdp::{self, Advert};
use crate::{Discovered, HttpBody, MAX_BODY_BYTES, ProtoError, Transport};
use asupersync::Cx;
use asupersync::http::Client;
use asupersync::http::h1::server::HostPolicy;
use asupersync::http::h1::types::{Method, Request, Response};
use asupersync::http::h1::{Http1Config, Http1Listener, Http1ListenerConfig};
use asupersync::net::UdpSocket;
use asupersync::runtime::{Runtime, RuntimeBuilder, reactor::create_reactor};
use asupersync::server::shutdown::ShutdownSignal;
use asupersync::time::{timeout, wall_now};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, mpsc};
use std::task::Poll;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod inbox;
pub use inbox::{CallbackEvent, EVENT_BACKLOG, EVENT_BACKLOG_BYTES};
mod media;

#[cfg(test)]
mod deadline_tests;
#[cfg(test)]
mod description_tests;
#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod redirect_tests;

/// The port every player serves its UPnP control and description on.
pub const PLAYER_PORT: u16 = 1400;

/// How long one HTTP request, including its wait in a lane, may take before
/// it fails as [`ProtoError::Network`]. Discovery uses its own listening window.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum concurrent description reads in one discovery pass. The existing
/// address lanes still serialize requests to the same player and bound deadlines.
pub const MAX_DESCRIPTION_READS: usize = 8;

/// The most lanes a [`Lan`] runs; requests to further addresses share them.
const MAX_LANES: usize = 64;

/// The lane discovery runs on.
const DISCOVERY: &str = "discovery";

/// The lane route lookups run on.
const ROUTE: &str = "route";

/// One HTTP exchange of a [`Lan`] (SOAP, a description GET, GENA), as a
/// [`Lan::tap`] sees it: raw, with the players' addresses, ids and replies
/// as they were sent.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub request: String,
    /// The reply, or why there was none.
    pub reply: Result<Answer, String>,
    pub elapsed: Duration,
}

/// A player's reply in an [`Exchange`].
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Sees each exchange once it is answered (see [`Lan::tap`]).
pub type Tap = Box<dyn Fn(&Exchange) + Send + Sync>;

/// A handle to the LAN workers. Cheap to share by reference; dropping it
/// stops every lane after any request in flight.
pub struct Lan {
    lanes: Mutex<HashMap<String, Lane>>,
    /// Sees every HTTP exchange, while set ([`Lan::tap`]).
    tap: Mutex<Option<Tap>>,
    timeout: Duration,
    routes: Vec<(IpAddr, SocketAddr)>,
    ssdp_target: SocketAddr,
    ssdp_target_set: bool,
    mdns_target: SocketAddr,
    mdns_target_set: bool,
}

enum Job {
    Http {
        method: Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        follow_redirects: bool,
        deadline: Instant,
        reply: mpsc::Sender<Result<Reply, ProtoError>>,
    },
    Search {
        target: SocketAddr,
        mx_secs: u8,
        wait: Duration,
        reply: mpsc::Sender<Result<Vec<Advert>, ProtoError>>,
    },
    MdnsSearch {
        target: SocketAddr,
        wait: Duration,
        reply: mpsc::Sender<Result<Vec<mdns::SonosAdvert>, ProtoError>>,
    },
    /// Both searches at once (see [`Transport::discover`]).
    Discover {
        ssdp_target: SocketAddr,
        mdns_target: SocketAddr,
        mx_secs: u8,
        wait: Duration,
        reply: mpsc::Sender<Result<Discovered, ProtoError>>,
    },
    Route {
        toward: SocketAddr,
        reply: mpsc::Sender<Result<IpAddr, ProtoError>>,
    },
}

/// A worker thread and its queue of requests.
struct Lane {
    jobs: mpsc::Sender<Job>,
    worker: JoinHandle<()>,
}

impl Lane {
    fn start(name: &str, deadline: Option<Instant>) -> Result<Self, ProtoError> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let worker = thread::Builder::new()
            .name(format!("fsonos-lan {name}"))
            .spawn(move || {
                let runtime = match new_runtime() {
                    Ok(rt) => {
                        let _ = ready_tx.send(Ok(()));
                        rt
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // Keep endpoint-bound connections pooled within this lane.
                // The runtime's default client remains available for artwork.
                let endpoint_client = Client::builder().no_redirects().build();
                for job in inbox {
                    runtime.block_on(run(job, &endpoint_client));
                }
            })
            .map_err(|e| network("LAN worker", e))?;
        match receive(&ready_rx, deadline) {
            Ok(Ok(())) => Ok(Self { jobs, worker }),
            Ok(Err(e)) => Err(network("asupersync runtime", e)),
            Err(e) => Err(e),
        }
    }
}

/// A deadline applies before admission, before dispatch and while waiting
/// for the result. Timing out the caller alone would leave a stale write
/// waiting to reach the speaker after the caller gave up.
fn remaining(deadline: Instant) -> Result<Duration, ProtoError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| network("LAN request", "deadline elapsed"))
}

fn receive<T>(receiver: &mpsc::Receiver<T>, deadline: Option<Instant>) -> Result<T, ProtoError> {
    match deadline {
        Some(deadline) => receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => network("LAN request", "deadline elapsed"),
                mpsc::RecvTimeoutError::Disconnected => network("LAN worker", e),
            }),
        None => receiver.recv().map_err(|e| network("LAN worker", e)),
    }
}

/// The lane for a request to `url`: its authority (`ip:port`).
fn lane_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    &rest[..rest.find('/').unwrap_or(rest.len())]
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    /// The body as text (SOAP, descriptions): invalid UTF-8 is replaced.
    fn text(self) -> String {
        match String::from_utf8(self.body) {
            Ok(text) => text,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    }

    /// A header's value (names ignore case).
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl Lan {
    /// Start the worker with the [`DEFAULT_TIMEOUT`] per request.
    pub fn start() -> Result<Self, ProtoError> {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    /// Start the workers; every HTTP request has one `timeout` budget for
    /// admission, waiting in its lane and the network exchange. A write
    /// already in flight may have taken effect when its deadline expires;
    /// one still queued is discarded without sending it. The
    /// discovery lane starts now, so a runtime that can't start fails here;
    /// the others start on first use.
    pub fn with_timeout(timeout: Duration) -> Result<Self, ProtoError> {
        let discovery = Lane::start(DISCOVERY, None)?;
        Ok(Self {
            lanes: Mutex::new(HashMap::from([(DISCOVERY.to_owned(), discovery)])),
            tap: Mutex::new(None),
            timeout,
            routes: Vec::new(),
            ssdp_target: SocketAddr::from(([239, 255, 255, 250], 1900)),
            ssdp_target_set: false,
            mdns_target: mdns::MDNS_ADDR.parse().expect("literal group"),
            mdns_target_set: false,
        })
    }

    /// Send traffic for these player addresses to other socket addresses
    /// instead of `ip:1400`: SOAP, description GETs, GENA, and the callback
    /// route. Test plumbing for a separate process (the real `fsonos` binary
    /// under test) to reach a simulated household whose players listen on
    /// loopback ports; real players always answer on `ip:1400`.
    #[must_use]
    pub fn with_routes(mut self, routes: Vec<(IpAddr, SocketAddr)>) -> Self {
        self.routes = routes;
        self
    }

    /// Send the SSDP `M-SEARCH` to `target` (e.g. a simulator's unicast
    /// responder) instead of the multicast group.
    #[must_use]
    pub fn with_ssdp_target(mut self, target: SocketAddr) -> Self {
        self.ssdp_target = target;
        self.ssdp_target_set = true;
        self
    }

    /// Send the mDNS query to `target` (e.g. a simulator's unicast
    /// responder) instead of the multicast group. Test plumbing, the
    /// counterpart of [`Self::with_ssdp_target`].
    #[must_use]
    pub fn with_mdns_target(mut self, target: SocketAddr) -> Self {
        self.mdns_target = target;
        self.mdns_target_set = true;
        self
    }

    /// Where requests for the player at `host` go.
    fn endpoint(&self, host: IpAddr) -> SocketAddr {
        self.routes
            .iter()
            .find(|(ip, _)| *ip == host)
            .map_or(SocketAddr::new(host, PLAYER_PORT), |(_, to)| *to)
    }

    /// `url` with a routed player's `ip:1400` authority replaced.
    fn route_url(&self, url: &str) -> String {
        let Some(rest) = url.strip_prefix("http://") else {
            return url.to_string();
        };
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        match authority.parse::<SocketAddr>() {
            Ok(addr) if addr.port() == PLAYER_PORT => {
                format!("http://{}{path}", self.endpoint(addr.ip()))
            }
            _ => url.to_string(),
        }
    }

    fn event_url(&self, host: IpAddr, event_path: &str) -> String {
        format!("http://{}{event_path}", self.endpoint(host))
    }

    /// Run a job on lane `lane` (started if need be) and wait for its
    /// answer. Past [`MAX_LANES`], a new address shares an existing lane.
    fn submit<T>(
        &self,
        lane: &str,
        deadline: Option<Instant>,
        make: impl FnOnce(mpsc::Sender<Result<T, ProtoError>>) -> Job,
    ) -> Result<T, ProtoError> {
        let (reply, answer) = mpsc::channel();
        {
            let mut lanes = self.admit(deadline)?;
            let name = if lanes.contains_key(lane) || lanes.len() < MAX_LANES {
                lane.to_owned()
            } else {
                // Never a survey's or the route lookups' lane.
                let players: Vec<&String> = lanes
                    .keys()
                    .filter(|k| *k != DISCOVERY && *k != ROUTE)
                    .collect();
                let shared = lane.bytes().map(usize::from).sum::<usize>() % players.len();
                players[shared].clone()
            };
            if !lanes.contains_key(&name) {
                let started = Lane::start(&name, deadline)?;
                lanes.insert(name.clone(), started);
            }
            let Some(lane) = lanes.get(&name) else {
                return Err(network("LAN worker", "stopped"));
            };
            if let Some(deadline) = deadline {
                remaining(deadline)?;
            }
            if let Err(e) = lane.jobs.send(make(reply)) {
                // A lane whose worker died is started afresh next time.
                lanes.remove(&name);
                return Err(network("LAN worker", e));
            }
        }
        receive(&answer, deadline)?
    }

    /// Starting another address's lane may hold the admission lock. An
    /// expired caller must not wait for it and enqueue a late request.
    fn admit(
        &self,
        deadline: Option<Instant>,
    ) -> Result<MutexGuard<'_, HashMap<String, Lane>>, ProtoError> {
        let Some(deadline) = deadline else {
            return Ok(self.lanes.lock().unwrap_or_else(PoisonError::into_inner));
        };
        loop {
            let left = remaining(deadline)?;
            match self.lanes.try_lock() {
                Ok(lanes) => return Ok(lanes),
                Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(left.min(Duration::from_millis(1)));
                }
            }
        }
    }

    /// Show every HTTP exchange from now on to `tap`, until [`Self::untap`]
    /// (`fsonos selftest --transcript`). Without one, nothing is copied.
    pub fn tap(&self, tap: Tap) {
        *self.tap.lock().unwrap_or_else(PoisonError::into_inner) = Some(tap);
    }

    /// Stop showing exchanges; the tap is dropped.
    pub fn untap(&self) {
        *self.tap.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn http(
        &self,
        method: Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<Reply, ProtoError> {
        self.http_with_redirects(method, url, headers, body, false)
    }

    fn http_with_redirects(
        &self,
        method: Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        follow_redirects: bool,
    ) -> Result<Reply, ProtoError> {
        let started = Instant::now();
        let deadline = started
            .checked_add(self.timeout)
            .ok_or_else(|| network("LAN request", "timeout is too large"))?;
        let lane = lane_of(&url).to_owned();
        let tapped = self
            .tap
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        let asked = tapped.then(|| {
            (
                method.as_str().to_owned(),
                url.clone(),
                headers.clone(),
                String::from_utf8_lossy(&body).into_owned(),
                started,
            )
        });
        let reply = self.submit(&lane, Some(deadline), |reply| Job::Http {
            method,
            url,
            headers,
            body,
            follow_redirects,
            deadline,
            reply,
        });
        if let Some((method, url, headers, request, started)) = asked
            && let Some(tap) = &*self.tap.lock().unwrap_or_else(PoisonError::into_inner)
        {
            tap(&Exchange {
                method,
                url,
                headers,
                request,
                reply: match &reply {
                    Ok(r) => Ok(Answer {
                        status: r.status,
                        headers: r.headers.clone(),
                        body: String::from_utf8_lossy(&r.body).into_owned(),
                    }),
                    Err(e) => Err(e.to_string()),
                },
                elapsed: started.elapsed(),
            });
        }
        reply
    }

    /// The local address this host uses to reach `player`: the address to
    /// give players as a GENA callback. Sends nothing.
    pub fn local_address_toward(&self, player: IpAddr) -> Result<IpAddr, ProtoError> {
        let toward = self.endpoint(player);
        self.submit(ROUTE, None, |reply| Job::Route { toward, reply })
    }

    /// SUBSCRIBE to the events `event_path` on the player at `host` publishes,
    /// delivered to `callback_url` (an [`EventSink`]'s). The player sends a
    /// full-state NOTIFY right away.
    pub fn subscribe(
        &self,
        host: IpAddr,
        event_path: &str,
        callback_url: &str,
        timeout_secs: u32,
    ) -> Result<Subscription, ProtoError> {
        self.subscribe_at(
            &self.event_url(host, event_path),
            callback_url,
            timeout_secs,
        )
    }

    /// Renew subscription `sid` before it times out. A player that rebooted
    /// answers 412: subscribe afresh.
    pub fn renew(
        &self,
        host: IpAddr,
        event_path: &str,
        sid: &str,
        timeout_secs: u32,
    ) -> Result<Subscription, ProtoError> {
        self.renew_at(&self.event_url(host, event_path), sid, timeout_secs)
    }

    /// End subscription `sid`.
    pub fn unsubscribe(&self, host: IpAddr, event_path: &str, sid: &str) -> Result<(), ProtoError> {
        self.unsubscribe_at(&self.event_url(host, event_path), sid)
    }

    /// [`Lan::subscribe`] against a full event URL.
    pub fn subscribe_at(
        &self,
        event_url: &str,
        callback_url: &str,
        timeout_secs: u32,
    ) -> Result<Subscription, ProtoError> {
        self.gena(
            "SUBSCRIBE",
            event_url,
            gena::subscribe_headers(callback_url, timeout_secs),
        )
    }

    /// [`Lan::renew`] against a full event URL.
    pub fn renew_at(
        &self,
        event_url: &str,
        sid: &str,
        timeout_secs: u32,
    ) -> Result<Subscription, ProtoError> {
        self.gena(
            "SUBSCRIBE",
            event_url,
            gena::renew_headers(sid, timeout_secs),
        )
    }

    /// [`Lan::unsubscribe`] against a full event URL.
    pub fn unsubscribe_at(&self, event_url: &str, sid: &str) -> Result<(), ProtoError> {
        let reply = self.http(
            Method::Extension("UNSUBSCRIBE".into()),
            self.route_url(event_url),
            vec![("SID".into(), sid.into())],
            Vec::new(),
        )?;
        match reply.status {
            200 => Ok(()),
            status => Err(network(event_url, format!("UNSUBSCRIBE: HTTP {status}"))),
        }
    }

    fn gena(
        &self,
        method: &str,
        event_url: &str,
        headers: Vec<(String, String)>,
    ) -> Result<Subscription, ProtoError> {
        let reply = self.http(
            Method::Extension(method.into()),
            self.route_url(event_url),
            headers,
            Vec::new(),
        )?;
        match reply.status {
            200 => gena::subscription_from_headers(&reply.headers),
            status => Err(network(event_url, format!("{method}: HTTP {status}"))),
        }
    }
}

impl Drop for Lan {
    fn drop(&mut self) {
        let lanes = std::mem::take(self.lanes.get_mut().unwrap_or_else(PoisonError::into_inner));
        // Close every queue first, ending each worker's loop after its
        // request in flight, then wait for them all.
        let workers: Vec<JoinHandle<()>> = lanes.into_values().map(|l| l.worker).collect();
        for worker in workers {
            let _ = worker.join();
        }
    }
}

impl Transport for Lan {
    fn soap_post(
        &self,
        host: IpAddr,
        control_path: &str,
        soap_action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let url = format!("http://{}{control_path}", self.endpoint(host));
        let reply = self.http(
            Method::Post,
            url.clone(),
            vec![
                ("Content-Type".into(), "text/xml; charset=\"utf-8\"".into()),
                ("SOAPACTION".into(), soap_action.into()),
            ],
            body.as_bytes().to_vec(),
        )?;
        match reply.status {
            // Sonos reports UPnP faults as HTTP 500 with a SOAP Fault body,
            // which soap::parse_response turns into ProtoError::SoapFault.
            200 | 500 => Ok(reply.text()),
            status => Err(network(url, format!("HTTP {status}"))),
        }
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        let reply = self.http(Method::Get, self.route_url(url), Vec::new(), Vec::new())?;
        if reply.status == 200 {
            Ok(reply.text())
        } else {
            Err(network(url, format!("HTTP {}", reply.status)))
        }
    }

    fn http_get_many(
        &self,
        urls: &[String],
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<Result<String, ProtoError>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let next = AtomicUsize::new(0);
        let (finished, answers) = mpsc::channel();
        let read = || {
            while !cancelled() {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(url) = urls.get(index) else { break };
                if cancelled() {
                    break;
                }
                // Reuse routing, per-address ordering, deadlines and transcript
                // taps. A batch never sends around the normal HTTP transport.
                let result = self.http_get(url);
                let result = if cancelled() {
                    Err(ProtoError::NotWired("description read cancelled"))
                } else {
                    result
                };
                let _ = finished.send((index, result));
            }
        };
        thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 1..urls.len().min(MAX_DESCRIPTION_READS) {
                match thread::Builder::new()
                    .name("fsonos-descriptions".into())
                    .spawn_scoped(scope, read)
                {
                    Ok(worker) => workers.push(worker),
                    // Fewer workers still finish the same batch. Thread pressure
                    // must not panic the inventory worker or lose URLs.
                    Err(_) => break,
                }
            }
            read();
            for worker in workers {
                let _ = worker.join();
            }
        });
        let mut ordered: Vec<_> = (0..urls.len()).map(|_| None).collect();
        for (index, result) in answers.try_iter() {
            ordered[index] = Some(result);
        }
        ordered
            .into_iter()
            .map(|answer| {
                answer.unwrap_or_else(|| {
                    Err(ProtoError::NotWired(if cancelled() {
                        "description read cancelled"
                    } else {
                        "description read worker failed"
                    }))
                })
            })
            .collect()
    }

    /// Routed like [`Self::http_get`], but artwork may follow redirects;
    /// a body over [`MAX_BODY_BYTES`] is an error.
    fn http_get_bytes(&self, url: &str) -> Result<HttpBody, ProtoError> {
        let reply = self.http_with_redirects(
            Method::Get,
            self.route_url(url),
            Vec::new(),
            Vec::new(),
            true,
        )?;
        if reply.status != 200 {
            return Err(network(url, format!("HTTP {}", reply.status)));
        }
        if reply.body.len() > MAX_BODY_BYTES {
            return Err(network(
                url,
                format!(
                    "the body is {} bytes, over the {MAX_BODY_BYTES}-byte limit",
                    reply.body.len()
                ),
            ));
        }
        Ok(HttpBody {
            content_type: reply.header("content-type").map(str::to_owned),
            body: reply.body,
        })
    }

    fn ssdp_search(&self, mx_secs: u8, wait: Duration) -> Result<Vec<Advert>, ProtoError> {
        // The same confinement as `mdns_search`: a routed Lan without an
        // explicit SSDP target must not multicast the real group either —
        // routes mean nothing outside them is contacted, on either channel.
        if !self.routes.is_empty() && !self.ssdp_target_set {
            return Ok(Vec::new());
        }
        let target = self.ssdp_target;
        self.submit(DISCOVERY, None, |reply| Job::Search {
            target,
            mx_secs,
            wait,
            reply,
        })
    }

    fn mdns_search(&self, wait: Duration) -> Result<Vec<mdns::SonosAdvert>, ProtoError> {
        // Routes confine every contact to what they name; without an
        // explicit mDNS target that means no query to the real group either
        // (a routed simulator must not see the host's real players — before
        // multi-interface multicast worked, broken egress hid them by
        // accident).
        if !self.routes.is_empty() && !self.mdns_target_set {
            return Ok(Vec::new());
        }
        let target = self.mdns_target;
        self.submit(DISCOVERY, None, |reply| Job::MdnsSearch {
            target,
            wait,
            reply,
        })
    }

    fn discover(&self, mx_secs: u8, wait: Duration) -> Discovered {
        // Both halves confined the same way: a routed Lan discovers only
        // through the targets it was given, so nothing outside its routes
        // is contacted on either channel. With one target given, only that
        // half runs; with both (or with no routes at all) the halves listen
        // side by side for a single wait.
        let confined_ssdp = !self.routes.is_empty() && !self.ssdp_target_set;
        let confined_mdns = !self.routes.is_empty() && !self.mdns_target_set;
        if confined_ssdp || confined_mdns {
            return Discovered {
                ssdp: if confined_ssdp {
                    Ok(Vec::new())
                } else {
                    self.ssdp_search(mx_secs, wait)
                },
                mdns: if confined_mdns {
                    Ok(Vec::new())
                } else {
                    self.mdns_search(wait)
                },
            };
        }
        let (ssdp_target, mdns_target) = (self.ssdp_target, self.mdns_target);
        self.submit(DISCOVERY, None, |reply| Job::Discover {
            ssdp_target,
            mdns_target,
            mx_secs,
            wait,
            reply,
        })
        .unwrap_or_else(|e| Discovered {
            ssdp: Err(network("SSDP", &e)),
            mdns: Err(e),
        })
    }
}

async fn run(job: Job, endpoint_client: &Client) {
    match job {
        Job::Http {
            method,
            url,
            headers,
            body,
            follow_redirects,
            deadline,
            reply,
        } => {
            let _ = reply.send(
                http(
                    method,
                    url,
                    headers,
                    body,
                    follow_redirects,
                    deadline,
                    endpoint_client,
                )
                .await,
            );
        }
        Job::Search {
            target,
            mx_secs,
            wait,
            reply,
        } => {
            let _ = reply.send(search(target, mx_secs, wait).await);
        }
        Job::MdnsSearch {
            target,
            wait,
            reply,
        } => {
            let _ = reply.send(mdns_search(target, wait).await);
        }
        Job::Discover {
            ssdp_target,
            mdns_target,
            mx_secs,
            wait,
            reply,
        } => {
            let (ssdp, mdns) = both(
                search(ssdp_target, mx_secs, wait),
                mdns_search(mdns_target, wait),
            )
            .await;
            let _ = reply.send(Ok(Discovered { ssdp, mdns }));
        }
        Job::Route { toward, reply } => {
            let _ = reply.send(route(toward).await);
        }
    }
}

fn new_runtime() -> Result<Runtime, String> {
    let reactor = create_reactor().map_err(|e| e.to_string())?;
    RuntimeBuilder::current_thread()
        .with_reactor(reactor)
        .build()
        .map_err(|e| e.to_string())
}

/// A connected UDP socket's local address is the one the routing table picks
/// for `toward`; connecting a UDP socket sends nothing.
async fn route(toward: SocketAddr) -> Result<IpAddr, ProtoError> {
    let unspecified: SocketAddr = if toward.is_ipv4() {
        "0.0.0.0:0".parse().expect("literal")
    } else {
        "[::]:0".parse().expect("literal")
    };
    let socket = UdpSocket::bind(unspecified)
        .await
        .map_err(|e| network("route", e))?;
    socket
        .connect(toward)
        .await
        .map_err(|e| network("route", e))?;
    Ok(socket.local_addr().map_err(|e| network("route", e))?.ip())
}

async fn http(
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    follow_redirects: bool,
    deadline: Instant,
    endpoint_client: &Client,
) -> Result<Reply, ProtoError> {
    remaining(deadline)?;
    let cx = Cx::current().ok_or_else(|| network(&url, "no asupersync context"))?;
    let client = if follow_redirects {
        Client::default_for_runtime(&cx)
    } else {
        endpoint_client.clone()
    };
    let mut request = client.request_builder(method, url.clone());
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if !body.is_empty() {
        request = request.body(body);
    }
    let response = request
        .timeout(remaining(deadline)?)
        .send(&cx)
        .await
        .map_err(|e| network(&url, e))?;
    Ok(Reply {
        status: response.status,
        headers: response.headers,
        body: response.body,
    })
}

/// Every IPv4 LAN address this host answers on: not loopback, not
/// link-local, not unspecified. Discovery must query out of each one: the
/// kernel sends multicast by the routing table's single multicast route, so a
/// multi-homed host (speaker VLAN + main LAN + a tunnel) otherwise asks only
/// one network and misses the players on the others.
fn lan_ipv4s() -> Vec<Ipv4Addr> {
    lan_ipv4s_from(
        if_addrs::get_if_addrs().map(|ifs| ifs.iter().map(if_addrs::Interface::ip).collect()),
    )
}

/// The pure filter behind [`lan_ipv4s`], testable without real interfaces.
fn lan_ipv4s_from(addrs: Result<Vec<IpAddr>, std::io::Error>) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = addrs
        .unwrap_or_default()
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .filter(|v4| !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// A nonblocking UDP socket whose multicast egress is pinned to `iface`
/// (the wildcard route when `None`), ready for the asupersync runtime.
fn query_socket(iface: Option<Ipv4Addr>) -> Result<UdpSocket, ProtoError> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(|e| network("multicast query", e))?;
    socket
        .set_reuse_address(true)
        .map_err(|e| network("multicast query", e))?;
    if let Some(ip) = iface {
        socket
            .set_multicast_if_v4(&ip)
            .map_err(|e| network("multicast query", e))?;
    }
    socket
        .bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0).into())
        .map_err(|e| network("multicast query", e))?;
    socket
        .set_nonblocking(true)
        .map_err(|e| network("multicast query", e))?;
    UdpSocket::from_std(socket.into()).map_err(|e| network("multicast query", e))
}

/// Responses retained on one query socket, including optional follow-up queries
/// and the next timer the pure discovery state needs.
trait QueryReplies: Default {
    fn receive(&mut self, datagram: &[u8], elapsed: Duration) -> Vec<Vec<u8>>;

    /// Retain independent replies by default when a receive operation fails.
    /// A protocol with link-scoped state can discard that state instead.
    fn receive_failed(&mut self) {}

    fn poll(&mut self, _elapsed: Duration) -> Vec<Vec<u8>> {
        Vec::new()
    }

    fn next_deadline(&self) -> Option<Duration> {
        None
    }
}

impl QueryReplies for Vec<Advert> {
    fn receive(&mut self, datagram: &[u8], _elapsed: Duration) -> Vec<Vec<u8>> {
        if let Some(advert) = ssdp::parse_response(datagram)
            && advert.st.eq_ignore_ascii_case(ssdp::SONOS_ST)
            && !self.iter().any(|found| found.location == advert.location)
        {
            self.push(advert);
        }
        Vec::new()
    }
}

impl QueryReplies for mdns::Discovery {
    fn receive(&mut self, datagram: &[u8], elapsed: Duration) -> Vec<Vec<u8>> {
        mdns::Discovery::receive(self, datagram, elapsed)
    }

    fn receive_failed(&mut self) {
        *self = Self::default();
    }

    fn poll(&mut self, elapsed: Duration) -> Vec<Vec<u8>> {
        mdns::Discovery::poll(self, elapsed)
    }

    fn next_deadline(&self) -> Option<Duration> {
        mdns::Discovery::next_deadline(self)
    }
}

async fn send_queries(
    socket: &mut UdpSocket,
    target: SocketAddr,
    started: Instant,
    wait: Duration,
    queries: Vec<Vec<u8>>,
) {
    for query in queries {
        let left = wait.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        let _ = timeout(wall_now(), left, socket.send_to(&query, target)).await;
    }
}

/// Drive one query link within its finite survey budget, using the same socket
/// for initial responses, missing-record questions and scheduled refreshes.
async fn collect_replies<T: QueryReplies>(
    mut socket: UdpSocket,
    target: SocketAddr,
    started: Instant,
    wait: Duration,
) -> (T, Duration) {
    // Receive whole datagrams: mDNS responses carrying many additional
    // records legitimately exceed 4096 octets (UDP over IPv4 allows payloads
    // up to 65507), and a smaller buffer silently truncates them.
    let mut buf = vec![0u8; 65535];
    let mut collected = T::default();
    loop {
        let left = wait.saturating_sub(started.elapsed());
        if left.is_zero() {
            return (collected, started.elapsed());
        }
        let queries = collected.poll(started.elapsed());
        send_queries(&mut socket, target, started, wait, queries).await;
        let deadline = collected.next_deadline().unwrap_or(wait).min(wait);
        let left = deadline.saturating_sub(started.elapsed());
        if left.is_zero() {
            continue;
        }
        match timeout(wall_now(), left, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, _from))) => {
                let queries = collected.receive(&buf[..n], started.elapsed());
                send_queries(&mut socket, target, started, wait, queries).await;
            }
            // mDNS retires this failed socket's observations; independent
            // SSDP locations remain usable. Other query sockets continue.
            Ok(Err(_)) => {
                collected.receive_failed();
                return (collected, started.elapsed());
            }
            Err(_) => {}
        }
    }
}

/// Every future's output, all polled side by side in this one task (the
/// N-way [`both`]): each wakes it when its socket or timer is ready.
async fn all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut pending: Vec<_> = futures.into_iter().map(|f| (Box::pin(f), false)).collect();
    let mut out: Vec<Option<F::Output>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(move |cx| {
        let mut done = true;
        for (i, (f, finished)) in pending.iter_mut().enumerate() {
            if !*finished {
                if let Poll::Ready(v) = f.as_mut().poll(cx) {
                    out[i] = Some(v);
                    *finished = true;
                } else {
                    done = false;
                }
            }
        }
        if done {
            Poll::Ready(
                std::mem::take(&mut out)
                    .into_iter()
                    .map(Option::unwrap)
                    .collect(),
            )
        } else {
            Poll::Pending
        }
    })
    .await
}

/// Send a multicast query out of every LAN interface (twice each: UDP may
/// drop one) and reduce every reply datagram until `wait` has
/// passed. A host with one interface behaves exactly as before; one with a
/// speaker VLAN plus a main LAN asks both. Reduce packets as they arrive
/// and keep each socket's results separate: mDNS names are link-local.
async fn multicast_query<T: QueryReplies>(
    target: SocketAddr,
    message: &[u8],
    wait: Duration,
) -> Result<Vec<(T, Duration)>, ProtoError> {
    let mut sockets: Vec<UdpSocket> = Vec::new();
    for ip in lan_ipv4s() {
        if let Ok(socket) = query_socket(Some(ip)) {
            sockets.push(socket);
        }
    }
    if sockets.is_empty() {
        // No interface list (or every one refused the pin): the wildcard
        // socket still reaches hosts where the multicast route is right.
        sockets.push(query_socket(None)?);
    }
    let mut sent = 0;
    for socket in &mut sockets {
        for _ in 0..2 {
            // Best effort per interface: a tunnel whose route vanished, a
            // link that dropped mid-survey — the others still ask. Only a
            // survey that reached no interface at all is an error.
            if socket.send_to(message, target).await.is_ok() {
                sent += 1;
            }
        }
    }
    if sent == 0 {
        return Err(network(
            "multicast query",
            "no interface accepted the query",
        ));
    }
    let started = Instant::now();
    let collections: Vec<_> = sockets
        .into_iter()
        .map(|socket| collect_replies::<T>(socket, target, started, wait))
        .collect();
    Ok(all(collections).await)
}

/// Send the `M-SEARCH` out of every LAN interface and collect distinct Sonos
/// replies until `wait` has passed.
async fn search(
    target: SocketAddr,
    mx_secs: u8,
    wait: Duration,
) -> Result<Vec<Advert>, ProtoError> {
    let message = ssdp::m_search(mx_secs);
    let scopes = multicast_query::<Vec<Advert>>(target, message.as_bytes(), wait).await?;
    let mut locations = std::collections::HashSet::new();
    Ok(scopes
        .into_iter()
        .flat_map(|(adverts, _elapsed)| adverts)
        .filter(|advert| locations.insert(advert.location.clone()))
        .collect())
}

/// DNS-SD records may span packets. Each query link has an independent bounded
/// browser, with duplicate refresh, exact goodbyes and elapsed TTL expiry.
async fn mdns_search(
    target: SocketAddr,
    wait: Duration,
) -> Result<Vec<mdns::SonosAdvert>, ProtoError> {
    let scopes = multicast_query::<mdns::Discovery>(target, &mdns::query(), wait).await?;
    Ok(finish_mdns_scopes(scopes))
}

fn finish_mdns_scopes(scopes: Vec<(mdns::Discovery, Duration)>) -> Vec<mdns::SonosAdvert> {
    // Every link uses the same survey clock. Age all surviving observations
    // to the completed survey's time, even when a socket stopped earlier.
    let finished = scopes
        .iter()
        .map(|(_, elapsed)| *elapsed)
        .max()
        .unwrap_or_default();
    mdns_adverts_by_link(
        scopes
            .into_iter()
            .map(|(discovery, _)| discovery.finish(finished))
            .collect(),
    )
}

fn mdns_adverts_by_link(scopes: Vec<Vec<mdns::SonosAdvert>>) -> Vec<mdns::SonosAdvert> {
    let mut found = Vec::new();
    for adverts in scopes {
        for advert in adverts {
            if !found.contains(&advert) {
                found.push(advert);
            }
        }
    }
    found
}

/// Both futures' outputs, the two polled side by side in this one task:
/// each wakes it when its socket or timer is ready.
async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    let (mut first, mut second) = (None, None);
    std::future::poll_fn(move |cx| {
        if first.is_none()
            && let Poll::Ready(out) = a.as_mut().poll(cx)
        {
            first = Some(out);
        }
        if second.is_none()
            && let Poll::Ready(out) = b.as_mut().poll(cx)
        {
            second = Some(out);
        }
        match (first.take(), second.take()) {
            (Some(x), Some(y)) => Poll::Ready((x, y)),
            pending => {
                (first, second) = pending;
                Poll::Pending
            }
        }
    })
    .await
}

fn network(target: impl Into<String>, detail: impl std::fmt::Display) -> ProtoError {
    ProtoError::Network {
        target: target.into(),
        detail: detail.to_string(),
    }
}

/// Files an [`EventSink`] serves read-only at `GET`/`HEAD /media/<name>`: the file
/// `name` (one path segment) stands for, or `None` for a 404. The lookup
/// decides what may be served; the sink only reads what it names.
pub type MediaFiles = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Receives the players' GENA NOTIFY callbacks.
///
/// It listens on an address the players can reach (this host's LAN address,
/// see [`Lan::local_address_toward`]; not loopback) and, like every listener
/// here, accepts only requests whose Host is that address. Accepted NOTIFYs
/// are answered 200; overload is answered 503 and reported by
/// [`EventSink::recv_event`] after the retained prefix. Bind a specific
/// address, not the wildcard: it is also the Host the players will send.
/// Event identity/type headers and a decimal sequence are required; malformed
/// headers or UTF-8 cannot become a queued initial-state notification.
///
/// Started with [`MediaFiles`] ([`EventSink::start_serving`]), it also
/// answers `GET`/`HEAD /media/<name>`, including single byte ranges, so players
/// can inspect or resume announcement clips from their existing callback address.
pub struct EventSink {
    addr: SocketAddr,
    events: inbox::Receiver,
    shutdown: ShutdownSignal,
    server: Option<JoinHandle<()>>,
}

impl EventSink {
    /// Listen on `bind`; port 0 picks a free one.
    pub fn start(bind: SocketAddr) -> Result<Self, ProtoError> {
        Self::start_serving(bind, None)
    }

    /// [`Self::start`], also serving `media` at `GET`/`HEAD /media/<name>` when
    /// given. Without it, a GET is refused (405) like any other non-NOTIFY.
    pub fn start_serving(bind: SocketAddr, media: Option<MediaFiles>) -> Result<Self, ProtoError> {
        Self::start_with_limits(bind, media, EVENT_BACKLOG, EVENT_BACKLOG_BYTES)
    }

    fn start_with_limits(
        bind: SocketAddr,
        media: Option<MediaFiles>,
        count_limit: usize,
        byte_limit: usize,
    ) -> Result<Self, ProtoError> {
        let (queue, events) = inbox::channel(count_limit, byte_limit);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(SocketAddr, ShutdownSignal), String>>();
        let server = thread::Builder::new()
            .name("fsonos-gena-sink".into())
            .spawn(move || {
                let runtime = match new_runtime() {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let handle = runtime.handle();
                runtime.block_on(async move {
                    let config = Http1ListenerConfig::default().http_config(
                        Http1Config::default()
                            .host_policy(HostPolicy::allow_list(vec![bind.ip().to_string()])),
                    );
                    let handler = move |req: Request| {
                        let queue = queue.clone();
                        let media = media.clone();
                        async move {
                            match &media {
                                Some(files) if matches!(req.method, Method::Get | Method::Head) => {
                                    media::serve(files, &req)
                                }
                                _ => accept_notify(&req, &queue),
                            }
                        }
                    };
                    let listener =
                        match Http1Listener::bind_with_config(bind, handler, config).await {
                            Ok(listener) => listener,
                            Err(e) => {
                                let _ = ready_tx.send(Err(e.to_string()));
                                return;
                            }
                        };
                    let ready = listener
                        .local_addr()
                        .map(|addr| (addr, listener.shutdown_signal()))
                        .map_err(|e| e.to_string());
                    let ok = ready.is_ok();
                    let _ = ready_tx.send(ready);
                    if ok {
                        let _ = listener.run(&handle).await;
                    }
                });
            })
            .map_err(|e| network("GENA sink", e))?;
        match ready_rx.recv() {
            Ok(Ok((addr, shutdown))) => Ok(Self {
                addr,
                events,
                shutdown,
                server: Some(server),
            }),
            Ok(Err(e)) => Err(network(format!("GENA sink on {bind}"), e)),
            Err(e) => Err(network("GENA sink", e)),
        }
    }

    /// The address the sink listens on.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The CALLBACK URL to subscribe with. `tag` (e.g. the service name)
    /// comes back as [`Notify::path`], so one sink can serve every service.
    #[must_use]
    pub fn callback_url(&self, tag: &str) -> String {
        format!("http://{}/{}", self.addr, tag.trim_start_matches('/'))
    }

    /// The next NOTIFY, waiting up to `wait`. Like a closed listener, overflow
    /// returns `None`; stateful consumers should use [`Self::recv_event`].
    #[must_use]
    pub fn recv_timeout(&self, wait: Duration) -> Option<Notify> {
        self.recv_or_closed(wait).ok().flatten()
    }

    /// The next NOTIFY within `wait` (`Ok(None)`: none came). A stopped
    /// listener or overflow is an error; overflow requires full-state recovery.
    /// Use [`Self::recv_event`] to distinguish loss without closing the sink.
    pub fn recv_or_closed(&self, wait: Duration) -> Result<Option<Notify>, ProtoError> {
        match self.recv_event(wait)? {
            Some(CallbackEvent::Notify(notify)) => Ok(Some(notify)),
            Some(CallbackEvent::ResyncRequired) => Err(network(
                "GENA sink",
                "notification backlog overflow; full-state recovery required",
            )),
            None => Ok(None),
        }
    }

    /// Receive a notification or an ordered loss marker. The marker does not
    /// close the listener and requires no subsequent network event to arrive.
    /// Intake is bounded by [`EVENT_BACKLOG`] and [`EVENT_BACKLOG_BYTES`].
    pub fn recv_event(&self, wait: Duration) -> Result<Option<CallbackEvent>, ProtoError> {
        match self.events.recv_timeout(wait) {
            Ok(n) => Ok(Some(n)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProtoError::Network {
                target: format!("event listener {}", self.addr),
                detail: "stopped".into(),
            }),
        }
    }

    /// The callback prefix currently waiting for this listener's consumer,
    /// including an ordered loss marker. A captured count lets the consumer
    /// drain a finite prefix before publishing a completed read, even while
    /// new notifications continue to arrive.
    #[must_use]
    pub fn pending_events(&self) -> usize {
        self.events.pending_events()
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        self.shutdown.trigger_immediate();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

fn accept_notify(req: &Request, queue: &inbox::Sender) -> Response {
    if !matches!(&req.method, Method::Extension(m) if m.eq_ignore_ascii_case("NOTIFY")) {
        return Response::new(405, "Method Not Allowed", Vec::new());
    }
    // Each event has exactly one subscription, type and sequence. Taking the
    // first of conflicting headers could turn a delta into an initial event.
    let mut headers = [None; 4];
    for (name, value) in &req.headers {
        if let Some(index) = ["SID", "NT", "NTS", "SEQ"]
            .iter()
            .position(|key| name.eq_ignore_ascii_case(key))
            && headers[index].replace(value.trim()).is_some()
        {
            return Response::new(400, "Bad Request", Vec::new());
        }
    }
    let [sid, nt, nts, seq] = headers;
    // UPnP Device Architecture: missing SID is 412; missing NT/NTS is 400,
    // while a supplied type other than the event/property-change pair is 412.
    let Some(sid) = sid.filter(|s| !s.is_empty()) else {
        return Response::new(412, "Precondition Failed", Vec::new());
    };
    let (Some(nt), Some(nts)) = (nt, nts) else {
        return Response::new(400, "Bad Request", Vec::new());
    };
    if nt != "upnp:event" || nts != "upnp:propchange" {
        return Response::new(412, "Precondition Failed", Vec::new());
    }
    let Some(seq) = seq
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<u32>().ok())
    else {
        return Response::new(400, "Bad Request", Vec::new());
    };
    let Ok(body) = std::str::from_utf8(&req.body) else {
        return Response::new(400, "Bad Request", Vec::new());
    };
    match gena::parse_propertyset(body) {
        Ok(properties) => match queue.send(Notify {
            sid: sid.to_string(),
            seq,
            path: req.uri.clone(),
            properties,
        }) {
            Ok(()) => Response::new(200, "OK", Vec::new()),
            Err(_) => Response::new(503, "Service Unavailable", Vec::new())
                .with_header("Retry-After", "1"),
        },
        Err(_) => Response::new(400, "Bad Request", Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn runtime() -> Runtime {
        RuntimeBuilder::current_thread()
            .with_reactor(create_reactor().expect("reactor"))
            .build()
            .expect("runtime")
    }

    /// A loopback HTTP server that answers SOAP-ish POSTs with a fixed status
    /// and echoes the SOAPACTION header, and GETs with "desc <path>" (but
    /// `/getaa` with [`ART`], and `/huge` with one byte over the limit).
    fn serve(status: u16) -> (SocketAddr, impl FnOnce()) {
        let config = Http1ListenerConfig::default().http_config(
            Http1Config::default().host_policy(HostPolicy::allow_list(vec!["127.0.0.1".into()])),
        );
        let (ready_tx, ready_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let rt = runtime();
            let handle = rt.handle();
            rt.block_on(async move {
                let listener = Http1Listener::bind_with_config(
                    "127.0.0.1:0",
                    move |req: Request| async move {
                        let action = req
                            .headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("SOAPACTION"))
                            .map(|(_, v)| v.clone());
                        let body = match action {
                            Some(a) => format!("{a} {}", String::from_utf8_lossy(&req.body)),
                            None if req.uri.starts_with("/getaa") => {
                                return Response::new(status, "X", ART.to_vec())
                                    .with_header("Content-Type", "image/png");
                            }
                            None if req.uri == "/huge" => {
                                return Response::new(status, "X", vec![0; MAX_BODY_BYTES + 1]);
                            }
                            None => format!("desc {}", req.uri),
                        };
                        Response::new(status, "X", body.into_bytes())
                    },
                    config,
                )
                .await
                .expect("bind");
                ready_tx
                    .send((
                        listener.local_addr().expect("addr"),
                        listener.shutdown_signal(),
                    ))
                    .expect("ready");
                listener.run(&handle).await.expect("run");
            });
        });
        let (addr, shutdown) = ready_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("ready");
        (addr, move || {
            shutdown.trigger_immediate();
            server.join().expect("server thread");
        })
    }

    #[test]
    fn get_and_post_reach_a_loopback_server() {
        let (addr, stop) = serve(200);
        let lan = Lan::start().expect("lan");
        let body = lan
            .http_get(&format!("http://{addr}/xml/device_description.xml"))
            .expect("get");
        assert_eq!(body, "desc /xml/device_description.xml");

        let reply = lan
            .http(
                Method::Post,
                format!("http://{addr}/MediaRenderer/AVTransport/Control"),
                vec![("SOAPACTION".into(), "\"urn:x#Play\"".into())],
                b"<env/>".to_vec(),
            )
            .expect("post");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.text(), "\"urn:x#Play\" <env/>");
        drop(lan);
        stop();
    }

    /// Bytes that are not UTF-8, as images are.
    const ART: &[u8] = &[0x89, b'P', b'N', b'G', 0xff, 0x00, 0xfe];

    #[test]
    fn bytes_arrive_intact_routed_and_capped() {
        let (addr, stop) = serve(200);
        let player: IpAddr = "192.0.2.10".parse().unwrap();
        let lan = Lan::start().expect("lan").with_routes(vec![(player, addr)]);
        let art = lan
            .http_get_bytes("http://192.0.2.10:1400/getaa?s=1&u=x")
            .expect("art");
        assert_eq!(art.body, ART);
        assert_eq!(art.content_type.as_deref(), Some("image/png"));
        match lan.http_get_bytes(&format!("http://{addr}/huge")) {
            Err(ProtoError::Network { detail, .. }) => {
                assert!(detail.contains("over the"), "{detail}");
            }
            other => panic!("expected the size limit, got {other:?}"),
        }
        // Text callers still read text.
        assert_eq!(
            lan.http_get("http://192.0.2.10:1400/xml/device_description.xml")
                .expect("get"),
            "desc /xml/device_description.xml"
        );
        drop(lan);
        stop();
    }

    /// A transport that does not fetch bytes refuses rather than guessing.
    #[test]
    fn bytes_are_not_wired_by_default() {
        struct SoapOnly;
        impl Transport for SoapOnly {
            fn soap_post(
                &self,
                _: IpAddr,
                _: &str,
                _: &str,
                _: &str,
            ) -> Result<String, ProtoError> {
                Ok(String::new())
            }
        }
        assert!(matches!(
            SoapOnly.http_get_bytes("http://192.0.2.10:1400/getaa"),
            Err(ProtoError::NotWired("http_get_bytes"))
        ));
    }

    #[test]
    fn non_200_get_and_refused_connection_are_network_errors() {
        let (addr, stop) = serve(404);
        let lan = Lan::with_timeout(Duration::from_secs(2)).expect("lan");
        match lan.http_get(&format!("http://{addr}/missing")) {
            Err(ProtoError::Network { detail, .. }) => assert_eq!(detail, "HTTP 404"),
            other => panic!("expected a network error, got {other:?}"),
        }
        stop();
        // The listener is gone: nothing answers on that port any more.
        assert!(matches!(
            lan.http_get(&format!("http://{addr}/x")),
            Err(ProtoError::Network { .. })
        ));
    }

    /// How long `lan.http_get` of a healthy player at `addr` takes while
    /// `busy` (run first, on another thread) occupies the transport.
    fn while_busy<R: Send>(
        lan: &Lan,
        addr: SocketAddr,
        busy: impl FnOnce() -> R + Send,
    ) -> (Duration, R) {
        thread::scope(|s| {
            let busy = s.spawn(busy);
            // The busy request is in flight.
            thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            let body = lan.http_get(&format!("http://{addr}/x")).expect("get");
            let took = started.elapsed();
            assert_eq!(body, "desc /x");
            (took, busy.join().expect("busy thread"))
        })
    }

    #[test]
    fn a_player_that_never_answers_holds_up_only_its_own_requests() {
        let (addr, stop) = serve(200);
        // The kernel completes the connection; nothing ever answers it.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let dead = silent.local_addr().expect("addr");
        let lan = Lan::with_timeout(Duration::from_secs(3)).expect("lan");
        let (took, stuck) = while_busy(&lan, addr, || {
            lan.http_get(&format!("http://{dead}/xml/device_description.xml"))
        });
        assert!(
            took < Duration::from_secs(1),
            "waited {took:?} behind a dead player"
        );
        assert!(
            matches!(stuck, Err(ProtoError::Network { .. })),
            "{stuck:?}"
        );
        drop(lan);
        stop();
    }

    #[test]
    fn a_survey_listening_does_not_hold_up_requests() {
        let (addr, stop) = serve(200);
        // An SSDP responder that never responds: the search listens for its
        // whole window.
        let quiet = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let lan = Lan::start()
            .expect("lan")
            .with_ssdp_target(quiet.local_addr().expect("addr"));
        let (took, found) = while_busy(&lan, addr, || lan.ssdp_search(1, Duration::from_secs(3)));
        assert!(
            took < Duration::from_secs(1),
            "waited {took:?} behind a survey"
        );
        assert!(found.expect("search").is_empty());
        drop(lan);
        stop();
    }

    #[test]
    fn calls_from_inside_another_runtime_do_not_deadlock() {
        let (addr, stop) = serve(200);
        let lan = Lan::start().expect("lan");
        let body = runtime()
            .block_on(async { lan.http_get(&format!("http://{addr}/inside")).expect("get") });
        assert_eq!(body, "desc /inside");
        stop();
    }

    const RCS_VOLUME: &str = include_str!("../tests/fixtures/gena_notify_rcs_volume_s1.xml");

    /// Send one raw HTTP request and return the status line.
    fn raw(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        reply.lines().next().unwrap_or_default().to_string()
    }

    fn notify_request(addr: SocketAddr, host: &str, sid: Option<&str>, body: &str) -> String {
        let sid = sid.map_or_default(|s| format!("SID: {s}\r\n"));
        format!(
            "NOTIFY /RenderingControl HTTP/1.1\r\nHost: {host}\r\n\
             Content-Type: text/xml; charset=\"utf-8\"\r\nNT: upnp:event\r\nNTS: upnp:propchange\r\n\
             {sid}SEQ: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .replace("{addr}", &addr.to_string())
    }

    #[test]
    fn event_sink_queues_notifies_and_refuses_everything_else() {
        let sink = EventSink::start("127.0.0.1:0".parse().unwrap()).expect("sink");
        let addr = sink.local_addr();
        let host = addr.to_string();
        assert_eq!(
            sink.callback_url("/RenderingControl"),
            format!("http://{addr}/RenderingControl")
        );

        let status = raw(
            addr,
            &notify_request(addr, &host, Some("uuid:RINCON_X_sub7"), RCS_VOLUME),
        );
        assert!(status.contains(" 200"), "{status}");
        let n = sink.recv_timeout(Duration::from_secs(5)).expect("a NOTIFY");
        assert_eq!(
            (n.sid.as_str(), n.seq, n.path.as_str()),
            ("uuid:RINCON_X_sub7", 1, "/RenderingControl")
        );
        assert_eq!(n.last_change().unwrap().unwrap().volume(), Some(19));

        let missing_sid = raw(addr, &notify_request(addr, &host, None, RCS_VOLUME));
        assert!(missing_sid.contains(" 412"), "{missing_sid}");
        let foreign = raw(
            addr,
            &notify_request(addr, "player.example", Some("uuid:x"), RCS_VOLUME),
        );
        assert!(
            foreign.contains(" 421"),
            "a foreign Host is refused: {foreign}"
        );
        let get = raw(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        );
        assert!(get.contains(" 405"), "{get}");
        assert!(
            sink.recv_timeout(Duration::from_millis(50)).is_none(),
            "only the good NOTIFY queued"
        );
    }

    /// The whole reply to `request`.
    fn raw_reply(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        String::from_utf8_lossy(&reply).into_owned()
    }

    #[test]
    fn event_sink_serves_media_and_still_takes_notifies() {
        let dir = std::env::temp_dir().join(format!("fsonos-sink-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("0123abcd.wav");
        std::fs::write(&clip, b"RIFF-a-test-clip").unwrap();
        let served = clip.clone();
        let files: MediaFiles =
            Arc::new(move |name| (name == "0123abcd.wav").then(|| served.clone()));
        let sink =
            EventSink::start_serving("127.0.0.1:0".parse().unwrap(), Some(files)).expect("sink");
        let addr = sink.local_addr();
        let host = addr.to_string();
        let get = |path: &str| {
            raw_reply(
                addr,
                &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
            )
        };

        let reply = get("/media/0123abcd.wav");
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(
            reply
                .to_ascii_lowercase()
                .contains("content-type: audio/wav"),
            "{reply}"
        );
        assert!(reply.ends_with("RIFF-a-test-clip"), "{reply}");
        assert!(get("/media/0123abcd.wav?x=1").starts_with("HTTP/1.1 200"));
        for missing in [
            "/media/ffff.wav",
            "/media/",
            "/media/../0123abcd.wav",
            "/0123abcd.wav",
            "/",
        ] {
            let reply = get(missing);
            assert!(reply.starts_with("HTTP/1.1 404"), "{missing}: {reply}");
        }
        let foreign = raw_reply(
            addr,
            "GET /media/0123abcd.wav HTTP/1.1\r\nHost: player.example\r\nConnection: close\r\n\r\n",
        );
        assert!(
            foreign.contains(" 421"),
            "a foreign Host is refused: {foreign}"
        );

        let status = raw(
            addr,
            &notify_request(addr, &host, Some("uuid:RINCON_X_sub8"), RCS_VOLUME),
        );
        assert!(status.contains(" 200"), "{status}");
        assert!(sink.recv_timeout(Duration::from_secs(5)).is_some());
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each request a fake player saw: its method and GENA headers.
    type Seen = mpsc::Receiver<(String, Vec<(String, String)>)>;

    /// A stand-in player that answers SUBSCRIBE and UNSUBSCRIBE and reports
    /// each request's method and GENA headers.
    fn fake_player() -> (SocketAddr, Seen, impl FnOnce()) {
        let config = Http1ListenerConfig::default().http_config(
            Http1Config::default().host_policy(HostPolicy::allow_list(vec!["127.0.0.1".into()])),
        );
        let (seen_tx, seen_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let rt = runtime();
            let handle = rt.handle();
            rt.block_on(async move {
                let handler = move |req: Request| {
                    let seen = seen_tx.clone();
                    async move {
                        let gena: Vec<(String, String)> = req
                            .headers
                            .iter()
                            .filter(|(k, _)| {
                                ["SID", "CALLBACK", "NT", "TIMEOUT"]
                                    .iter()
                                    .any(|h| k.eq_ignore_ascii_case(h))
                            })
                            .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
                            .collect();
                        let method = req.method.as_str().to_string();
                        let _ = seen.send((method.clone(), gena));
                        match method.as_str() {
                            "SUBSCRIBE" => Response::new(200, "OK", Vec::new())
                                .with_header("SID", "uuid:RINCON_000E58A0000401400_sub0000000042")
                                .with_header("TIMEOUT", "Second-300"),
                            "UNSUBSCRIBE" => Response::new(200, "OK", Vec::new()),
                            _ => Response::new(405, "X", Vec::new()),
                        }
                    }
                };
                let listener = Http1Listener::bind_with_config("127.0.0.1:0", handler, config)
                    .await
                    .expect("bind");
                ready_tx
                    .send((
                        listener.local_addr().expect("addr"),
                        listener.shutdown_signal(),
                    ))
                    .expect("ready");
                listener.run(&handle).await.expect("run");
            });
        });
        let (addr, shutdown) = ready_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("ready");
        (addr, seen_rx, move || {
            shutdown.trigger_immediate();
            server.join().expect("player thread");
        })
    }

    #[test]
    fn subscribe_renew_unsubscribe_send_the_gena_headers() {
        let (addr, seen, stop) = fake_player();
        let lan = Lan::start().expect("lan");
        let url = format!("http://{addr}/MediaRenderer/RenderingControl/Event");

        let sub = lan
            .subscribe_at(&url, "http://192.0.2.1:3400/RenderingControl", 300)
            .expect("subscribe");
        assert_eq!(sub.sid, "uuid:RINCON_000E58A0000401400_sub0000000042");
        assert_eq!(sub.timeout_secs, 300);
        let (method, headers) = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(method, "SUBSCRIBE");
        assert!(headers.contains(&(
            "CALLBACK".into(),
            "<http://192.0.2.1:3400/RenderingControl>".into()
        )));
        assert!(headers.contains(&("NT".into(), "upnp:event".into())));

        lan.renew_at(&url, &sub.sid, 600).expect("renew");
        let (method, headers) = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(method, "SUBSCRIBE");
        assert!(headers.contains(&("SID".into(), sub.sid.clone())));
        assert!(
            !headers.iter().any(|(k, _)| k == "CALLBACK" || k == "NT"),
            "renewals carry neither"
        );

        lan.unsubscribe_at(&url, &sub.sid).expect("unsubscribe");
        let (method, headers) = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(method, "UNSUBSCRIBE");
        assert_eq!(headers, [("SID".into(), sub.sid.clone())]);
        drop(lan);
        stop();
    }

    #[test]
    fn route_toward_loopback_is_loopback() {
        let lan = Lan::start().expect("lan");
        let local = lan
            .local_address_toward("127.0.0.1".parse().unwrap())
            .expect("route");
        assert!(local.is_loopback(), "{local}");
    }

    #[test]
    fn routes_send_a_players_traffic_to_its_socket() {
        let (addr, stop) = serve(200);
        let player: IpAddr = "192.0.2.77".parse().unwrap();
        let lan = Lan::start().expect("lan").with_routes(vec![(player, addr)]);

        let body = lan
            .soap_post(
                player,
                "/MediaRenderer/AVTransport/Control",
                "\"urn:x#Play\"",
                "<env/>",
            )
            .expect("routed SOAP");
        assert_eq!(body, "\"urn:x#Play\" <env/>");
        let desc = lan
            .http_get(&ssdp::description_url(player))
            .expect("routed GET");
        assert_eq!(desc, "desc /xml/device_description.xml");
        assert!(
            lan.local_address_toward(player)
                .expect("route")
                .is_loopback()
        );

        // Unrouted players and other ports are left alone.
        assert_eq!(
            lan.route_url("http://192.0.2.88:1400/x"),
            "http://192.0.2.88:1400/x"
        );
        assert_eq!(
            lan.route_url("http://192.0.2.77:8080/x"),
            "http://192.0.2.77:8080/x"
        );
        assert_eq!(
            lan.route_url("http://192.0.2.77:1400/x"),
            format!("http://{addr}/x")
        );
        drop(lan);
        stop();
    }

    #[test]
    fn ssdp_target_sends_the_search_to_a_unicast_responder() {
        let responder = std::net::UdpSocket::bind("127.0.0.1:0").expect("responder");
        let target = responder.local_addr().expect("addr");
        responder
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let answering = thread::spawn(move || {
            let mut buf = [0u8; 1024];
            // Answer both copies of the M-SEARCH; the client dedupes them.
            for _ in 0..2 {
                let Ok((n, from)) = responder.recv_from(&mut buf) else {
                    return;
                };
                assert!(String::from_utf8_lossy(&buf[..n]).starts_with("M-SEARCH * HTTP/1.1"));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nLOCATION: http://192.0.2.77:1400/xml/device_description.xml\r\n\
                     ST: {}\r\n\r\n",
                    ssdp::SONOS_ST
                );
                responder.send_to(reply.as_bytes(), from).expect("reply");
            }
        });
        let lan = Lan::start().expect("lan").with_ssdp_target(target);
        let found = lan.ssdp_search(1, Duration::from_secs(1)).expect("search");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].location,
            "http://192.0.2.77:1400/xml/device_description.xml"
        );
        answering.join().expect("responder thread");
    }
}

#[test]
fn mdns_target_sends_the_query_and_parses_the_fixture_reply() {
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
    let responder = std::net::UdpSocket::bind("127.0.0.1:0").expect("responder");
    let target = responder.local_addr().expect("addr");
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let answering = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        for _ in 0..2 {
            let Ok((n, from)) = responder.recv_from(&mut buf) else {
                return;
            };
            // The QU question, byte for byte.
            assert_eq!(&buf[..n], mdns::query().as_slice());
            responder.send_to(fixture, from).expect("reply");
        }
    });
    let lan = Lan::start().expect("lan").with_mdns_target(target);
    let found = lan
        .mdns_search(Duration::from_secs(1))
        .expect("mdns search");
    assert_eq!(found.len(), 1, "the duplicated reply dedupes");
    let advert = &found[0];
    assert!(advert.instance.contains("RINCON_"), "{advert:?}");
    assert!(
        advert
            .household
            .as_deref()
            .unwrap_or("")
            .starts_with("Sonos_")
    );
    assert!(advert.addr.is_some());
    answering.join().expect("responder thread");
}

#[test]
fn mdns_target_sends_the_query_and_parses_the_fixture_reply_s1() {
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s1.bin");
    let responder = std::net::UdpSocket::bind("127.0.0.1:0").expect("responder");
    let target = responder.local_addr().expect("addr");
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let answering = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        for _ in 0..2 {
            let Ok((n, from)) = responder.recv_from(&mut buf) else {
                return;
            };
            assert_eq!(&buf[..n], mdns::query().as_slice());
            responder.send_to(fixture, from).expect("reply");
        }
    });
    let lan = Lan::start().expect("lan").with_mdns_target(target);
    let found = lan
        .mdns_search(Duration::from_secs(1))
        .expect("mdns search");
    assert_eq!(found.len(), 1, "the duplicated reply dedupes");
    let advert = &found[0];
    assert!(advert.instance.starts_with("Sonos-"), "{advert:?}");
    assert!(advert.uuid.is_some(), "parsed from the instance name");
    answering.join().expect("responder thread");
}

#[test]
fn mdns_target_resolves_ptr_only_answers_with_follow_up_questions() {
    let records: Vec<_> =
        franken_dns::decode(include_bytes!("../tests/fixtures/mdns_response_s2.bin"))
            .unwrap()
            .records()
            .cloned()
            .collect();
    let responder = std::net::UdpSocket::bind("127.0.0.1:0").expect("responder");
    let target = responder.local_addr().expect("address");
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let answering = thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut asked = std::collections::BTreeSet::new();
        loop {
            let Ok((n, from)) = responder.recv_from(&mut buf) else {
                break;
            };
            let query = franken_dns::decode(&buf[..n]).expect("valid DNS question");
            let mut answers = Vec::new();
            for question in query.questions {
                asked.insert(question.qtype);
                answers.extend(
                    records
                        .iter()
                        .filter(|record| {
                            record.name == question.name && record.rr_type() == question.qtype
                        })
                        .cloned(),
                );
            }
            if !answers.is_empty() {
                let has_address = answers
                    .iter()
                    .any(|record| record.rr_type() == franken_dns::TYPE_A);
                let packet = franken_dns::encode(&franken_dns::Message {
                    flags: 0x8400,
                    answers,
                    ..franken_dns::Message::default()
                })
                .unwrap();
                responder.send_to(&packet, from).expect("reply");
                if has_address {
                    break;
                }
            }
        }
        asked
    });
    let lan = Lan::start().expect("lan").with_mdns_target(target);
    let found = lan.mdns_search(Duration::from_secs(2)).expect("discovery");
    let resolved = found
        .iter()
        .find(|advert| advert.addr.is_some())
        .expect("the A lookup must complete the PTR-only answer");
    assert_eq!(resolved.port, Some(1443));
    assert!(
        resolved.household.is_some(),
        "the TXT lookup must complete the player"
    );
    let asked = answering.join().expect("responder thread");
    for rr_type in [
        franken_dns::TYPE_PTR,
        franken_dns::TYPE_SRV,
        franken_dns::TYPE_TXT,
        franken_dns::TYPE_A,
    ] {
        assert!(asked.contains(&rr_type), "missing question type {rr_type}");
    }
}

#[test]
fn mdns_early_link_completion_ages_records_until_the_survey_finishes() {
    let fixture =
        franken_dns::decode(include_bytes!("../tests/fixtures/mdns_response_s2.bin")).unwrap();
    for (ttl, expected) in [(2, 0), (5, 1)] {
        let mut packet = fixture.clone();
        for record in packet
            .answers
            .iter_mut()
            .chain(&mut packet.authorities)
            .chain(&mut packet.additionals)
        {
            record.ttl = ttl;
        }
        let mut early = mdns::Discovery::default();
        early.receive(&franken_dns::encode(&packet).unwrap(), Duration::ZERO);
        early.poll(Duration::from_secs(1));
        // This link stopped at one second, but the other link kept the survey
        // open until three seconds. Only records still valid then survive.
        let found = finish_mdns_scopes(vec![
            (early, Duration::from_secs(1)),
            (mdns::Discovery::default(), Duration::from_secs(3)),
        ]);
        assert_eq!(found.len(), expected, "record TTL {ttl} seconds");
    }
}

#[test]
fn mdns_goodbyes_and_addresses_are_local_to_the_query_link() {
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
    let first = franken_dns::decode(fixture).unwrap();
    let mut other = first.clone();
    for rr in other
        .answers
        .iter_mut()
        .chain(&mut other.authorities)
        .chain(&mut other.additionals)
    {
        if let franken_dns::RecordData::A(addr) = &mut rr.data {
            *addr = Ipv4Addr::new(198, 51, 100, 99);
        }
    }
    let collect = |packets: &[franken_dns::Message]| {
        let mut discovery = mdns::Discovery::default();
        for packet in packets {
            discovery.receive(&franken_dns::encode(packet).unwrap(), Duration::ZERO);
        }
        discovery.finish(Duration::from_secs(2))
    };
    let expected = collect(std::slice::from_ref(&first));
    let on_other = collect(std::slice::from_ref(&other));
    assert_ne!(expected[0].addr, on_other[0].addr);
    let found = mdns_adverts_by_link(vec![expected.clone(), expected.clone(), on_other.clone()]);
    assert_eq!(found, [expected[0].clone(), on_other[0].clone()]);

    let mut goodbye = other.clone();
    for rr in goodbye
        .answers
        .iter_mut()
        .chain(&mut goodbye.authorities)
        .chain(&mut goodbye.additionals)
    {
        rr.ttl = 0;
    }
    assert_eq!(
        mdns_adverts_by_link(vec![expected.clone(), collect(&[other, goodbye])]),
        expected
    );
}

#[test]
fn receive_errors_withdraw_mdns_scope_but_preserve_ssdp_replies() {
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
    let mut message = franken_dns::decode(fixture).unwrap();
    for record in message
        .answers
        .iter_mut()
        .chain(&mut message.authorities)
        .chain(&mut message.additionals)
    {
        if let franken_dns::RecordData::A(address) = &mut record.data {
            *address = Ipv4Addr::new(198, 51, 100, 99);
        }
    }
    let other = franken_dns::encode(&message).unwrap();
    let scope = |packet: &[u8]| {
        let mut discovery = mdns::Discovery::default();
        QueryReplies::receive(&mut discovery, packet, Duration::ZERO);
        discovery
    };
    let completed = Duration::from_secs(2);
    let expected = scope(fixture).finish(completed);
    let on_other = scope(&other).finish(completed);
    assert_eq!(expected.len(), 1);
    assert_ne!(expected[0].addr, on_other[0].addr);

    let mut failed = scope(&other);
    assert!(QueryReplies::next_deadline(&failed).is_some());
    QueryReplies::poll(&mut failed, Duration::from_secs(1));
    QueryReplies::receive_failed(&mut failed);
    assert_eq!(
        finish_mdns_scopes(vec![
            (scope(fixture), completed),
            (failed, Duration::from_secs(1)),
        ]),
        expected
    );
    let mut failed = scope(fixture);
    QueryReplies::receive_failed(&mut failed);
    assert!(finish_mdns_scopes(vec![(failed, completed)]).is_empty());

    let reply = format!(
        "HTTP/1.1 200 OK\r\nLOCATION: http://192.0.2.77:1400/xml/device_description.xml\r\nST: {}\r\n\r\n",
        ssdp::SONOS_ST
    );
    let mut adverts = Vec::<Advert>::new();
    QueryReplies::receive(&mut adverts, reply.as_bytes(), Duration::ZERO);
    assert_eq!(adverts.len(), 1);
    let location = adverts[0].location.clone();
    QueryReplies::receive_failed(&mut adverts);
    assert_eq!(adverts.len(), 1);
    assert_eq!(adverts[0].location, location);
}

#[test]
fn discovery_listens_for_ssdp_and_mdns_at_once() {
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
    let ssdp_side = std::net::UdpSocket::bind("127.0.0.1:0").expect("ssdp responder");
    let mdns_side = std::net::UdpSocket::bind("127.0.0.1:0").expect("mdns responder");
    let (ssdp_target, mdns_target) = (
        ssdp_side.local_addr().expect("addr"),
        mdns_side.local_addr().expect("addr"),
    );
    for s in [&ssdp_side, &mdns_side] {
        s.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
    }
    // Each answers both copies of its query; the client dedupes them.
    let answering_ssdp = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        for _ in 0..2 {
            let Ok((_, from)) = ssdp_side.recv_from(&mut buf) else {
                return;
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nLOCATION: http://192.0.2.77:1400/xml/device_description.xml\r\n\
             ST: {}\r\n\r\n",
                ssdp::SONOS_ST
            );
            ssdp_side.send_to(reply.as_bytes(), from).expect("reply");
        }
    });
    let answering_mdns = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        for _ in 0..2 {
            let Ok((_, from)) = mdns_side.recv_from(&mut buf) else {
                return;
            };
            mdns_side.send_to(fixture, from).expect("reply");
        }
    });
    let lan = Lan::start()
        .expect("lan")
        .with_ssdp_target(ssdp_target)
        .with_mdns_target(mdns_target);
    let wait = Duration::from_secs(1);
    let started = Instant::now();
    let found = lan.discover(1, wait);
    let took = started.elapsed();
    assert_eq!(found.ssdp.expect("ssdp").len(), 1);
    assert_eq!(found.mdns.expect("mdns").len(), 1);
    // Each search listens for the whole `wait`: one after the other would
    // take two.
    assert!(took >= wait && took < wait * 7 / 4, "{took:?}");
    answering_ssdp.join().expect("ssdp responder thread");
    answering_mdns.join().expect("mdns responder thread");
}

#[test]
fn lan_ipv4s_keep_real_lan_addresses_only() {
    let addrs: Vec<IpAddr> = vec![
        "198.51.100.7".parse().unwrap(),      // speaker VLAN
        "192.0.2.24".parse().unwrap(),        // main LAN
        "127.0.0.1".parse().unwrap(),         // loopback: no players here
        "169.254.1.1".parse().unwrap(),       // link-local: unroutable to players
        "0.0.0.0".parse().unwrap(),           // unspecified
        "198.51.100.7".parse().unwrap(),      // duplicate interfaces collapse
        "fd7a:115c:a1e0::1".parse().unwrap(), // the players speak v4 here
    ];
    let kept = lan_ipv4s_from(Ok(addrs));
    assert_eq!(
        kept,
        vec![Ipv4Addr::new(192, 0, 2, 24), Ipv4Addr::new(198, 51, 100, 7)]
    );
}

#[test]
fn lan_ipv4s_survive_a_failed_scan() {
    // A host whose getifaddrs fails still gets discovery's wildcard
    // fallback, never an error that ends the survey.
    assert!(lan_ipv4s_from(Err(std::io::Error::other("down"))).is_empty());
}

#[test]
fn a_query_socket_pins_egress_to_one_interface() {
    // The pin must accept at least this host's LAN addresses and the
    // wildcard; a refusal here is what silently single-homed discovery
    // looked like.
    query_socket(None).expect("wildcard query socket");
    for ip in lan_ipv4s() {
        query_socket(Some(ip)).unwrap_or_else(|e| panic!("pin {ip}: {e}"));
    }
}

#[test]
fn all_waits_for_every_future() {
    #[derive(Default)]
    struct PacketCount(usize);

    impl QueryReplies for PacketCount {
        fn receive(&mut self, _: &[u8], _: Duration) -> Vec<Vec<u8>> {
            self.0 += 1;
            Vec::new()
        }
    }

    let rt = RuntimeBuilder::current_thread()
        .with_reactor(create_reactor().expect("reactor"))
        .build()
        .expect("runtime");
    rt.block_on(async {
        let surveys = (0..3)
            .map(|_| {
                collect_replies::<PacketCount>(
                    query_socket(None).expect("socket"),
                    SocketAddr::from(([127, 0, 0, 1], 9)),
                    Instant::now(),
                    Duration::from_millis(1),
                )
            })
            .collect();
        let counts: Vec<_> = all(surveys)
            .await
            .into_iter()
            .map(|(count, _)| count.0)
            .collect();
        assert_eq!(counts, vec![0; 3]);
    });
}

#[test]
fn a_multicast_query_reaches_a_listener_on_the_same_host() {
    #[derive(Default)]
    struct Packets(Vec<Vec<u8>>);

    impl QueryReplies for Packets {
        fn receive(&mut self, datagram: &[u8], _: Duration) -> Vec<Vec<u8>> {
            self.0.push(datagram.to_vec());
            Vec::new()
        }
    }

    // One responder, one survey: the query leaves every interface and the
    // loopback-bound listener answers them all; the survey merges the
    // replies into one find per answering socket path.
    let listener = std::net::UdpSocket::bind("127.0.0.1:0").expect("listener bind");
    let target = listener.local_addr().expect("listener addr");
    let heard = Arc::new(std::sync::Mutex::new(0usize));
    let heard_thread = Arc::clone(&heard);
    let answering = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        listener
            .set_read_timeout(Some(Duration::from_secs(4)))
            .expect("timeout");
        while let Ok((n, from)) = listener.recv_from(&mut buf) {
            *heard_thread.lock().expect("heard") += 1;
            let _ = n;
            listener.send_to(b"reply", from).expect("reply");
        }
    });
    let rt = RuntimeBuilder::current_thread()
        .with_reactor(create_reactor().expect("reactor"))
        .build()
        .expect("runtime");
    let got = rt.block_on(async {
        multicast_query::<Packets>(target, b"query", Duration::from_millis(300))
            .await
            .expect("query")
            .into_iter()
            .flat_map(|(packets, _)| packets.0)
            .collect::<Vec<_>>()
    });
    answering.join().expect("responder thread");
    let heard = *heard.lock().expect("heard");
    assert!(heard >= 1, "the listener heard no query at all");
    assert!(
        !got.is_empty() && got.iter().all(|d| d == b"reply"),
        "every reply is the responder's: {got:?}"
    );
}

#[test]
fn routes_confine_both_discovery_channels_without_explicit_targets() {
    // A routed Lan (the sim harness) must not query the real mDNS or SSDP
    // groups: once multi-interface multicast worked, real players started
    // answering and leaking into routed tests. Confined discovery is empty,
    // instantly — no packet is sent at all, on either channel.
    let player: IpAddr = "192.0.2.10".parse().unwrap();
    let sink = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let lan = Lan::start()
        .expect("lan")
        .with_routes(vec![(player, sink.local_addr().unwrap())]);
    let started = Instant::now();
    let found = lan
        .mdns_search(Duration::from_secs(5))
        .expect("confined mDNS");
    assert!(found.is_empty());
    let adverts = lan
        .ssdp_search(1, Duration::from_secs(5))
        .expect("confined ssdp");
    assert!(adverts.is_empty());
    let both = lan.discover(1, Duration::from_secs(5));
    assert!(both.mdns.expect("confined half").is_empty());
    assert!(both.ssdp.expect("confined ssdp half").is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a confined search returns at once, not after the window: {:?}",
        started.elapsed()
    );
}

#[test]
fn an_explicit_mdns_target_overrides_the_confinement() {
    let answering = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let target = answering.local_addr().unwrap();
    let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
    let thread = std::thread::spawn(move || {
        let mut buf = [0u8; 1024];
        answering
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        for _ in 0..2 {
            let Ok((_, from)) = answering.recv_from(&mut buf) else {
                return;
            };
            answering.send_to(fixture, from).expect("reply");
        }
    });
    let player: IpAddr = "192.0.2.10".parse().unwrap();
    let lan = Lan::start()
        .expect("lan")
        .with_routes(vec![(player, "127.0.0.1:9".parse().unwrap())])
        .with_mdns_target(target);
    let found = lan.mdns_search(Duration::from_secs(2)).expect("mDNS");
    thread.join().expect("responder");
    assert!(
        found.iter().any(|a| a.instance.contains("Kitchen")),
        "the explicit target answered: {found:?}"
    );
}
