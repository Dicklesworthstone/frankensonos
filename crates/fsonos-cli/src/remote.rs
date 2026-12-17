//! Through the daemon: when `fsonos serve` runs, a command asks its HTTP API,
//! which holds warm, event-driven state, instead of surveying the LAN.
//!
//! `fsonos serve` writes `<data-dir>/daemon.json`, readable only by its user:
//! the loopback address of its HTTP API and the token that makes the CLI's
//! requests the CLI's under the house policy
//! (`fsonos_api::identity::CLI_TOKEN`). A command finds the daemon through
//! that file (or `FSONOS_HTTP_ADDR` when set) and checks it with
//! `GET /health` within [`PROBE`]. If that probe fails while a daemon
//! holds the data directory's lock, the command reports NOT_READY instead
//! of starting a second controller. Startup without readable daemon metadata
//! follows the same rule. With no owner and no file or answer, the CLI runs
//! directly.
//! `--daemon` requires the daemon; `--direct` never asks it. From another
//! machine, `--daemon-url` (`FSONOS_DAEMON_URL`) names the daemon by URL,
//! Tailscale Serve's HTTPS one included: every command goes there, as the
//! caller the daemon sees (a tailnet login behind Serve). A command
//! confined to a simulator (`--routes`) asks only a daemon running under the
//! same routes file, and one without it never asks a simulator's daemon.
//! The DJ's reads (`fsonos dj status|why|moods`, see `crate::dj_cmd`), its
//! feedback and preferences (`fsonos dj like|dislike|prefs`) and
//! `fsonos scene apply` find it the same way; `fsonos events` streams
//! from its journal ([`Daemon::events_after`]) and has no direct mode.
//!
//! Through the daemon a command sends the same request body the HTTP API
//! documents and prints the same DTO the direct path prints, so `--json`
//! output is the same either way; `fsonos sleep` through the daemon gets
//! its fade, `fsonos play --search` searches the daemon's library and
//! favorites, and `fsonos dj start|skip|stop|steer` reach the DJ that keeps
//! the group's queue going. Scenes, schedules and `fsonos policy show` read
//! and change the daemon's, so they reach its store from another machine too.
//! `fsonos doctor` uses the daemon when --daemon or --daemon-url is explicit;
//! otherwise it diagnoses the local host. Commands with no route here
//! (`policy check`, ...) run directly.

use fsonos_api::surface::announce::{AnnounceDto, AnnounceRequest};
use fsonos_api::surface::players::DiscoverDto;
use fsonos_api::surface::queue::{QueueAddOutcome, QueueDto};
use fsonos_api::surface::schedules::{FadePauseRequest, SleepOutcome, SleepTimerDto};
use fsonos_api::surface::sonos_playlists::{self, PlaySonosPlaylistRequest, SonosPlaylistDto};
use fsonos_api::{
    ActionDto, ApiError, ErrorCode, Failure, FavoriteDto, GroupRequest, HitDto, LineInSourcesDto,
    MoveRequest, MuteRequest, OutcomeDto, PartyRequest, PlayDto, PlayFavoriteRequest,
    PlayLineInRequest, PlayRequest, RoomDto, SearchPlayRequest, SearchRequest, UndoDto, ZoneDto,
    ZoneRequest, ZoneStateDto,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::GlobalArgs;
use crate::dj_cmd::DjAction;
use crate::{Command, Switch, announce_cmd, direct, emit, schedule_cmd};

mod response;
mod transport;

#[cfg(test)]
use response::parse_response;

/// The daemon's address file in the data directory.
pub const DAEMON_FILE: &str = "daemon.json";

/// How long the `GET /health` probe may take before an unowned daemon is
/// considered unavailable.
pub const PROBE: Duration = Duration::from_millis(150);

/// How long a command through the daemon may take.
const CALL: Duration = Duration::from_secs(120);

/// Queue/playlist expansion, DJ preparation and whole-house scenes can take longer
/// than an ordinary transport command. Match the web remote's bounded budget.
const LONG_CALL: Duration = Duration::from_secs(600);

/// How long a daemon named by URL may take to answer its probe: a TLS
/// handshake across the tailnet, not a loopback connect.
const URL_PROBE: Duration = Duration::from_secs(10);

/// Synthesis and playback can each take minutes; allow the daemon's
/// twenty-minute request deadline to report its outcome first.
const ANNOUNCE_CALL: Duration =
    Duration::from_secs(fsonos_api::surface::announce::ANNOUNCE_TIMEOUT_SECS + 30);

fn command_timeout(path: &str) -> Duration {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    if path == "/announce" {
        return ANNOUNCE_CALL;
    }
    let scene_apply = path
        .strip_prefix("/scenes/")
        .and_then(|tail| tail.strip_suffix("/apply"))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'));
    if path == "/queue"
        || path == "/queue/tracks"
        || path == "/play/tracks"
        || path == "/sources/control"
        || path == "/sleep"
        || path == "/pause/fade"
        || path == "/sonos/playlists/play"
        || path == "/sonos/playlists/tracks"
        || path == "/queue/selection"
        || path == "/sonos/playlists/remove-tracks"
        || path == "/sonos/playlists/move-tracks"
        || path == "/sonos/playlists/append-tracks"
        || path == "/sonos/playlists/add-tracks"
        || path == "/sonos/playlists/create"
        || path.starts_with("/dj/")
        || scene_apply
    {
        LONG_CALL
    } else {
        CALL
    }
}

/// What `fsonos serve` leaves in the data directory for the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonFile {
    /// The loopback HTTP API.
    pub http: SocketAddr,
    /// The CLI's token (see the module docs).
    pub cli_token: String,
    pub pid: u32,
    /// The routes file it runs under (a simulator's, see `fsonos sim`), if
    /// any: a command asks it only when it runs under the same file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<PathBuf>,
    /// The listener settings it runs with (none from an older daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serve: Option<ServeSettings>,
}

/// The settings `fsonos serve` runs with that a command run elsewhere does
/// not see in its own environment: `fsonos doctor` checks a running daemon
/// by these, not by its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServeSettings {
    /// `--http` / `FSONOS_HTTP_ADDR`, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<SocketAddr>,
    /// `--mcp-http` / `FSONOS_MCP_HTTP_ADDR`, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_http: Option<SocketAddr>,
    /// `--tailscale-serve` / `FSONOS_TAILSCALE_SERVE`.
    #[serde(default)]
    pub tailscale_serve: bool,
    /// `--allow-unsafe-bind`.
    #[serde(default)]
    pub allow_unsafe_bind: bool,
    /// `--tailscale off` / `FSONOS_TAILSCALE=off`: no tailnet.
    #[serde(default)]
    pub tailscale_off: bool,
}

/// Write `daemon.json` (owner-only), replacing any earlier one whole.
pub fn write_daemon_file(dir: &Path, file: &DaemonFile) -> io::Result<()> {
    let path = dir.join(DAEMON_FILE);
    let partial = dir.join(format!("{DAEMON_FILE}.partial"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&partial)?;
    out.write_all(
        serde_json::to_string(file)
            .map_err(io::Error::other)?
            .as_bytes(),
    )?;
    out.sync_all()?;
    std::fs::rename(&partial, &path)
}

/// The data directory's daemon lock: `fsonos serve` holds it for its life,
/// and the OS lets go of it when the daemon exits, however it exits.
pub const DAEMON_LOCK: &str = "daemon.lock";

/// Whether this process may serve a data directory.
#[derive(Debug)]
pub enum DirLock {
    /// The lock, held for as long as the file stays open.
    Held(std::fs::File),
    /// Another daemon serves it; its daemon.json, once it has written one.
    Busy(Option<DaemonFile>),
}

/// Take `dir`'s daemon lock for this process, or say which daemon holds it.
/// A lock, not a probe of daemon.json: two daemons starting together cannot
/// both pass, and a file a dead daemon left behind does not count.
pub fn lock_data_dir(dir: &Path) -> io::Result<DirLock> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(DAEMON_LOCK))?;
    match file.try_lock() {
        Ok(()) => Ok(DirLock::Held(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(DirLock::Busy(read_daemon_file(dir))),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Remove `daemon.json` if it is the one `pid` wrote.
pub fn remove_daemon_file(dir: &Path, pid: u32) {
    if read_daemon_file(dir).is_some_and(|f| f.pid == pid) {
        let _ = std::fs::remove_file(dir.join(DAEMON_FILE));
    }
}

pub(crate) fn read_daemon_file(dir: &Path) -> Option<DaemonFile> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(DAEMON_FILE)).ok()?).ok()
}

/// Where a daemon answers: its loopback socket (from daemon.json or
/// `FSONOS_HTTP_ADDR`), or a URL (`--daemon-url`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Endpoint {
    Socket(SocketAddr),
    Url(String),
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socket(addr) => write!(f, "{addr}"),
            Self::Url(url) => f.write_str(url),
        }
    }
}

/// A running daemon that answered the probe.
#[derive(Debug, Clone)]
pub struct Daemon {
    addr: Endpoint,
    token: Option<String>,
    /// The local client the calls come from when not the CLI
    /// ([`Daemon::for_stdio_mcp`]).
    claim: Option<&'static str>,
}

impl Daemon {
    /// The daemon to send commands to: `None` to run directly (`--direct`,
    /// no daemon known, or an unowned daemon not answering), or, when the
    /// caller `require`s one, why there is none. A live data-directory owner
    /// prevents automatic fallback to direct control.
    pub fn find(global: &GlobalArgs, require: bool) -> Result<Option<Self>, Failure> {
        if global.direct {
            return Ok(None);
        }
        if let Some(url) = &global.daemon_url {
            return Self::at_url(url).map(Some);
        }
        let Some(daemon) = Self::local(global, require)? else {
            return Ok(None);
        };
        match daemon.healthy() {
            Ok(()) => Ok(Some(daemon)),
            Err(why) => direct_fallback(
                global,
                require,
                &format!("no daemon answered at {}: {why}", daemon.addr),
            ),
        }
    }

    /// Resolve the local address and caller token without a network probe.
    /// Every resolution retains the same simulator-route confinement as find.
    fn local(global: &GlobalArgs, require: bool) -> Result<Option<Self>, Failure> {
        let file = global.data_dir().as_deref().and_then(read_daemon_file);
        // `FSONOS_HTTP_ADDR` is also serve's bind address: a wildcard or port 0
        // there says where to listen, not where to connect.
        let explicit = std::env::var("FSONOS_HTTP_ADDR")
            .ok()
            .and_then(|a| a.trim().parse::<SocketAddr>().ok())
            .filter(|a| a.port() != 0 && !a.ip().is_unspecified());
        let Some(addr) = explicit.or(file.as_ref().map(|f| f.http)) else {
            return direct_fallback(
                global,
                require,
                "no daemon is known: `fsonos serve` writes daemon.json when it starts",
            );
        };
        let vouched = file.filter(|f| f.http == addr);
        // A routes file confines a command to the simulator it names: such a
        // command asks only a daemon running under the same file, and one
        // without it never asks a simulator's daemon.
        let daemon_routes = vouched.as_ref().and_then(|f| f.routes.as_deref());
        if !same_routes(daemon_routes, global.routes.as_deref()) {
            if !require {
                return Ok(None);
            }
            let under = |r: Option<&Path>| {
                r.map_or_else(
                    || "no routes file".to_string(),
                    |r| format!("routes file {}", r.display()),
                )
            };
            return Err(Failure::new(
                ErrorCode::NotReady,
                format!(
                    "the daemon at {addr} runs under {}, this command under {}",
                    under(daemon_routes),
                    under(global.routes.as_deref())
                ),
            )
            .with_hint("Start fsonos serve with the same --routes, or drop --daemon."));
        }
        let token = vouched.map(|f| f.cli_token);
        if token.is_none() && !require {
            // Without the token its answers would be a local process's, not
            // the CLI's. Only an unowned data directory permits direct control.
            return direct_fallback(
                global,
                false,
                "the daemon address has no matching local caller token",
            );
        }
        Ok(Some(Self {
            addr: Endpoint::Socket(addr),
            token,
            claim: None,
        }))
    }

    /// The daemon at `url` (`--daemon-url`), which must answer: a remote
    /// caller never runs directly against the LAN it is not on.
    fn at_url(url: &str) -> Result<Self, Failure> {
        let url = url.trim().trim_end_matches('/');
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(Failure::invalid(format!(
                "--daemon-url wants an http:// or https:// URL, got {url:?}"
            ))
            .with_hint("e.g. https://<mac>.<tailnet>.ts.net behind Tailscale Serve."));
        }
        let daemon = Self {
            addr: Endpoint::Url(url.to_owned()),
            token: None,
            claim: None,
        };
        daemon.healthy().map_err(|why| {
            Failure::new(
                ErrorCode::NotReady,
                format!("no daemon answered at {url}: {why}"),
            )
            .with_hint(
                "Check the URL, that fsonos serve runs there, and that this machine is on \
                 the tailnet.",
            )
        })?;
        Ok(daemon)
    }

    /// Call as the stdio MCP server (`fsonos mcp`) rather than the CLI, so
    /// the house policy's rules for that client apply on the daemon too.
    #[must_use]
    pub fn for_stdio_mcp(mut self) -> Self {
        self.claim = Some("mcp-stdio");
        self
    }

    fn healthy(&self) -> Result<(), String> {
        let (status, body) = self
            .exchange("GET", "/health", None, PROBE)
            .map_err(|e| e.to_string())?;
        let ok = status == 200
            && serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|v| v["status"] == "ok");
        if ok {
            Ok(())
        } else {
            Err(format!("GET /health answered {status}"))
        }
    }

    /// `GET path`: the answer as `T`, or the daemon's failure.
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Failure> {
        self.call("GET", path, None, CALL)
    }

    /// Refresh a long-lived local reader after daemon restarts. Returns whether
    /// its socket or caller token changed after route confinement succeeded.
    /// URL readers keep their endpoint and never acquire local rights.
    pub fn refresh_local(&mut self, global: &GlobalArgs) -> Result<bool, Failure> {
        if matches!(self.addr, Endpoint::Socket(_)) {
            let mut refreshed = Self::local(global, true)?
                .ok_or_else(|| Failure::new(ErrorCode::NotReady, "no local daemon is known"))?;
            let changed = self.addr != refreshed.addr || self.token != refreshed.token;
            refreshed.claim = self.claim;
            *self = refreshed;
            return Ok(changed);
        }
        Ok(false)
    }

    /// Read the journal after one cursor, with a finite network deadline.
    /// Every retry remains a GET; no control request is repeated.
    pub fn events_after(
        &self,
        since: Option<u64>,
        wait: Duration,
    ) -> Result<fsonos_api::events::EventsDto, Failure> {
        let wait = wait.min(fsonos_api::events::MAX_WAIT);
        let mut path = format!("/events?wait={}", wait.as_secs());
        if let Some(since) = since {
            let _ = write!(path, "&since={since}");
        }
        self.call("GET", &path, None, wait + URL_PROBE)
    }

    /// `DELETE path`: the answer as `T`, or the daemon's failure.
    pub fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T, Failure> {
        self.call("DELETE", path, None, CALL)
    }

    /// `DELETE path` with a reviewed request body, without dropping its proof.
    pub fn delete_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, Failure> {
        let body = serde_json::to_string(body)
            .map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))?;
        self.call("DELETE", path, Some(&body), CALL)
    }

    /// `PUT path` with no body: the answer as `T`, or the daemon's failure.
    pub fn put<T: DeserializeOwned>(&self, path: &str) -> Result<T, Failure> {
        self.call("PUT", path, None, CALL)
    }

    /// `PUT path` with `body` as JSON.
    pub fn put_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, Failure> {
        let body = serde_json::to_string(body)
            .map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))?;
        self.call("PUT", path, Some(&body), CALL)
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, Failure> {
        self.post_with_timeout(path, body, command_timeout(path))
    }

    /// The announcement response arrives after synthesis, playback, and restore.
    pub fn announce(&self, req: &AnnounceRequest) -> Result<AnnounceDto, Failure> {
        self.post_with_timeout("/announce", req, ANNOUNCE_CALL)
    }

    /// `POST /announce` with an announcement's body as JSON (the stdio MCP
    /// server's), waiting as long as [`Self::announce`] does.
    pub fn announce_json(&self, body: &serde_json::Value) -> Result<serde_json::Value, Failure> {
        self.post_with_timeout("/announce", body, ANNOUNCE_CALL)
    }

    /// `method path` with `body`, as the stdio MCP server forwards a tool's
    /// call. A method this client does not send is refused, never sent as
    /// another one.
    pub fn forward(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, Failure> {
        let empty = serde_json::json!({});
        match (method, body) {
            ("GET", _) => self.get(path),
            ("PUT", None) => self.put(path),
            ("PUT", Some(body)) => self.put_json(path, body),
            ("DELETE", None) => self.delete(path),
            ("DELETE", Some(body)) => self.delete_json(path, body),
            // An announcement answers once it has played and the music is back.
            ("POST", _) if path == "/announce" => self.announce_json(body.unwrap_or(&empty)),
            ("POST", _) => self.post(path, body.unwrap_or(&empty)),
            _ => Err(Failure::new(
                ErrorCode::Internal,
                format!("the daemon client does not send {method} {path}"),
            )),
        }
    }

    fn post_with_timeout<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<T, Failure> {
        let body = serde_json::to_string(body)
            .map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))?;
        self.call("POST", path, Some(&body), timeout)
    }

    fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        timeout: Duration,
    ) -> Result<T, Failure> {
        let response = self.exchange(method, path, body, timeout);
        let (status, text) = response.map_err(|e| {
            let detail = format!(
                "the daemon at {} did not answer {method} {path}: {e}",
                self.addr
            );
            unconfirmed(method, path, ErrorCode::NotReady, detail)
        })?;
        if (200..300).contains(&status) {
            return serde_json::from_str(&text).map_err(|e| {
                unconfirmed(
                    method,
                    path,
                    ErrorCode::Internal,
                    format!("the daemon's answer to {method} {path} is unreadable: {e}"),
                )
            });
        }
        Err(refused(method, path, status, &text))
    }

    /// One HTTP/1.1 exchange over a fresh loopback connection (or through
    /// the HTTP client, to a daemon named by URL): the status and the body.
    fn exchange(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        timeout: Duration,
    ) -> io::Result<(u16, String)> {
        let addr = match &self.addr {
            Endpoint::Socket(addr) => addr,
            Endpoint::Url(url) => {
                return exchange_url(url, method, path, body, timeout.max(URL_PROBE));
            }
        };
        let request = self.request(method, path, body.unwrap_or_default(), "application/json");
        transport::exchange(*addr, request.as_bytes(), timeout, PROBE)
    }

    /// The HTTP/1.1 request: its head, as the CLI (or the stdio MCP
    /// server), then `body`.
    fn request(&self, method: &str, path: &str, body: &str, accept: &str) -> String {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: {accept}\r\nContent-Length: {}\r\n",
            self.addr,
            body.len()
        );
        if method != "GET" {
            request.push_str("Content-Type: application/json\r\n");
        }
        if let Some(token) = &self.token {
            let _ = write!(request, "{}: {token}\r\n", fsonos_api::identity::CLI_TOKEN);
            if let Some(claim) = self.claim {
                let _ = write!(
                    request,
                    "{}: {claim}\r\n",
                    fsonos_api::identity::LOCAL_CLIENT
                );
            }
        }
        request.push_str("\r\n");
        request.push_str(body);
        request
    }
}

/// One request to the daemon at `url` through asupersync's HTTP client (TLS
/// for https, as Tailscale Serve answers): the status and the body.
fn exchange_url(
    url: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
) -> io::Result<(u16, String)> {
    let (target, method, body) = (
        format!("{url}{path}"),
        method.to_owned(),
        body.map(str::to_owned),
    );
    let runtime = crate::runtime().map_err(|e| io::Error::other(e.to_string()))?;
    runtime.block_on(async move {
        let cx = asupersync::Cx::current().ok_or_else(|| io::Error::other("no ambient Cx"))?;
        let client = asupersync::http::Client::default_for_runtime(&cx);
        let request = match method.as_str() {
            "POST" => client.post(target),
            "PUT" => client.put(target),
            "DELETE" => client.delete(target),
            _ => client.get(target),
        };
        let mut request = request
            .header("Accept", "application/json")
            .timeout(timeout);
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(body);
        }
        let response = request
            .send(&cx)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok((
            response.status,
            String::from_utf8(response.body)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        ))
    })
}

/// The daemon's refusal of `method path` (`status`, body `text`) as the
/// failure it reported.
fn refused(method: &str, path: &str, status: u16, text: &str) -> Failure {
    match serde_json::from_str::<ApiError>(text) {
        Ok(api) => {
            let mut failure = Failure::new(api.code, api.detail)
                .with_hint(api.hint)
                .with_suggestions(api.suggestions);
            failure.upnp_code = api.upnp_code;
            failure.batch = api.batch.map(Box::new);
            failure
        }
        Err(_) => unconfirmed(
            method,
            path,
            ErrorCode::Internal,
            format!("the daemon answered {method} {path} with {status}: {text}"),
        ),
    }
}

/// A missing or unreadable result cannot establish whether a mutation ran.
/// This includes untyped proxy errors: an upstream timeout can arrive after
/// the daemon committed a change. Only a complete typed refusal is authoritative.
fn unconfirmed(method: &str, path: &str, read_code: ErrorCode, detail: String) -> Failure {
    if matches!(method, "POST" | "PUT" | "DELETE") && path != "/discovery/refresh" {
        let hint = if method == "POST" && path == "/announce" {
            "The announcement may still be running. Check playback and the action log before sending it again."
        } else {
            "The command may have completed or may still be running. Check the current state and action log before another action; do not automatically replay it or switch to --direct."
        };
        Failure::new(ErrorCode::OutcomeUncertain, detail).with_hint(hint)
    } else if read_code == ErrorCode::NotReady {
        Failure::new(read_code, detail)
            .with_hint("Check that fsonos serve is reachable, then retry the read.")
    } else {
        Failure::new(read_code, detail)
    }
}

/// A routes file as daemon.json records it: canonical, so the same file
/// named another way matches.
pub fn canonical(routes: &Path) -> PathBuf {
    std::fs::canonicalize(routes).unwrap_or_else(|_| routes.to_path_buf())
}

/// Whether a daemon under routes file `daemon` and a command under
/// `command` are confined alike: both to the same file, or neither.
fn same_routes(daemon: Option<&Path>, command: Option<&Path>) -> bool {
    match (daemon, command) {
        (None, None) => true,
        (Some(d), Some(c)) => canonical(d) == canonical(c),
        _ => false,
    }
}

/// Observe ownership without creating a directory or rewriting its lock file.
/// The short-lived probe lock is released before returning; this is not a
/// reservation for a later direct command.
fn daemon_owns_data_dir(global: &GlobalArgs) -> Result<bool, Failure> {
    let Some(dir) = global.data_dir() else {
        return Ok(false);
    };
    let inspect = || -> io::Result<bool> {
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(DAEMON_LOCK))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    };
    inspect().map_err(|error| {
        Failure::new(
            ErrorCode::NotReady,
            format!("cannot check the daemon's data-directory lock: {error}"),
        )
        .with_hint(
            "Check access to the data directory before retrying. No direct command was sent.",
        )
    })
}

/// A missing endpoint or token can be the owner's startup/shutdown window,
/// not permission to open a second controller against the same house.
fn direct_fallback(
    global: &GlobalArgs,
    require: bool,
    why: &str,
) -> Result<Option<Daemon>, Failure> {
    if daemon_owns_data_dir(global)? {
        return Err(Failure::new(
            ErrorCode::NotReady,
            format!("{why}; a daemon still owns this data directory"),
        )
        .with_hint(
            "Wait for the daemon to finish starting or stopping, then retry. \
             No direct command was sent.",
        ));
    }
    refuse(require, why)
}

/// `Ok(None)` (run directly), or the failure a caller requiring the daemon
/// gets.
fn refuse(require: bool, why: &str) -> Result<Option<Daemon>, Failure> {
    if require {
        Err(Failure::new(ErrorCode::NotReady, why.to_string())
            .with_hint("Start the daemon (fsonos serve)."))
    } else {
        Ok(None)
    }
}

/// Percent-encode a path segment or query value.
pub fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Whether `command` has a route through the daemon.
fn routable(command: &Command) -> bool {
    matches!(
        command,
        Command::Discover
            | Command::Zones { .. }
            | Command::Search { .. }
            | Command::NowPlaying
            | Command::Status { .. }
            | Command::Rooms { alias: None }
            | Command::Favorites { .. }
            | Command::Playlists { .. }
            | Command::LineIn { .. }
            | Command::Queue { .. }
            | Command::Eq(_)
            | Command::History { .. }
            | Command::Log { .. }
            | Command::Undo { .. }
            | Command::Play { .. }
            | Command::Pause { .. }
            | Command::Resume(_)
            | Command::Next(_)
            | Command::Previous(_)
            | Command::Seek { .. }
            | Command::Volume { .. }
            | Command::Mute { .. }
            | Command::Group { .. }
            | Command::Ungroup { .. }
            | Command::Move { .. }
            | Command::Party { .. }
            | Command::Sleep(_)
            | Command::Say(_)
            | Command::Chime(_)
            | Command::Announce(_)
    ) || matches!(command, Command::Dj { action } if action.daemon_request().is_some())
}

/// Carry out `command` through the daemon when one runs and the command has
/// a route; `Ok(false)` to run it directly.
pub fn run(global: &GlobalArgs, command: &Command) -> anyhow::Result<bool> {
    if !routable(command) {
        return Ok(false);
    }
    let Some(daemon) = Daemon::find(global, global.daemon)? else {
        warn_direct(command);
        return Ok(false);
    };
    let json = global.json;
    match command {
        Command::Search { query, zone, limit } => crate::search(
            global,
            &crate::search_request(query, zone.as_deref(), *limit),
            &daemon,
        )?,
        Command::Discover
        | Command::Zones { .. }
        | Command::NowPlaying
        | Command::Status { .. }
        | Command::Rooms { alias: None }
        | Command::Favorites { .. }
        | Command::Playlists { .. }
        | Command::LineIn { .. }
        | Command::Queue { .. }
        | Command::History { .. }
        | Command::Log { .. } => read(&daemon, global, command)?,
        Command::Undo { preview: true, .. } => {
            let next: Option<ActionDto> = daemon.get("/undo/preview")?;
            emit(json, &next, |a: &Option<ActionDto>| {
                crate::direct::undo_preview_text(a.as_ref())
            })?;
        }
        Command::Undo { id: Some(id), .. } => {
            let undone: UndoDto =
                daemon.post("/undo/checked", &serde_json::json!({ "expected_id": id }))?;
            crate::emit_undo_outcome(json, &undone)?;
        }
        Command::Undo { mine, force, .. } => {
            // `force` goes only when asked, so a plain undo still reaches a
            // daemon that predates it.
            let mut body = serde_json::json!({ "own_only": mine });
            if *force {
                body["force"] = serde_json::Value::Bool(true);
            }
            let undone: UndoDto = daemon.post("/undo", &body)?;
            crate::emit_undo_outcome(json, &undone)?;
        }
        Command::Play {
            zone,
            search: Some(query),
            pick,
            ..
        } => crate::play_search(global, zone.clone(), query.clone(), *pick, &daemon)?,
        Command::Sleep(args) => sleep(&daemon, json, args)?,
        Command::Eq(args) => crate::eq_cmd::through(&daemon, json, args)?,
        Command::Say(args) => {
            announce_cmd::through(&daemon, json, &args.request(), args.at.background)?
        }
        Command::Chime(args) => {
            announce_cmd::through(&daemon, json, &args.request(), args.at.background)?
        }
        Command::Announce(args) => {
            announce_cmd::through(&daemon, json, &args.request()?, args.at.background)?
        }
        Command::Play {
            zone,
            favorite: Some(favorite),
            next: false,
            queue: false,
            ..
        } => {
            let req = PlayFavoriteRequest {
                zone: zone.clone(),
                favorite: favorite.clone(),
            };
            let outcome: OutcomeDto = daemon.post("/play/favorite", &req)?;
            crate::emit_control_outcome(json, &outcome)?;
        }
        Command::Play {
            zone,
            playlist: Some(playlist),
            next: false,
            queue: false,
            ..
        } => {
            let req = PlaySonosPlaylistRequest {
                zone: zone.clone(),
                playlist: playlist.clone(),
            };
            req.validate()?;
            let outcome: OutcomeDto = daemon.post("/sonos/playlists/play", &req)?;
            crate::emit_control_outcome(json, &outcome)?;
        }
        command => {
            if let Some(req) = crate::queue_request(command) {
                let added: QueueAddOutcome = daemon.post("/queue", &req)?;
                crate::emit_queue_outcome(json, &added)?;
                return Ok(true);
            }
            let (path, body) = control_request(&daemon, command)?;
            let outcome: OutcomeDto = daemon.post(path, &body)?;
            crate::emit_control_outcome(json, &outcome)?;
        }
    }
    Ok(true)
}

/// The house's reads through the daemon: the players, zones and rooms, a
/// room's state, favorites, saved Sonos playlists, queue and history, and the action log.
fn read(daemon: &Daemon, global: &GlobalArgs, command: &Command) -> anyhow::Result<()> {
    let json = global.json;
    match command {
        Command::Discover => {
            let found: DiscoverDto = daemon.post("/discovery/refresh", &serde_json::json!({}))?;
            remember_rooms(global, found.players.iter().map(|p| p.room.clone()));
            crate::emit_discovery(json, &found)?;
        }
        Command::Zones { zone: Some(room) } => {
            let zone: ZoneDto = daemon.get(&format!("/zones/{}", pct(room)))?;
            emit(json, &zone, |z| direct::zones_text(std::slice::from_ref(z)))?;
        }
        Command::Zones { zone: None } => {
            let zones: Vec<ZoneDto> = daemon.get("/zones")?;
            remember_rooms(global, zones.iter().flat_map(|z| z.members.iter().cloned()));
            emit(json, &zones, |z| direct::zones_text(z))?;
        }
        Command::NowPlaying => {
            let report: fsonos_api::NowPlayingDto = daemon.get("/now-playing")?;
            emit(json, &report, fsonos_api::NowPlayingDto::summary)?;
        }
        Command::Status { zone } => {
            let state: ZoneStateDto = daemon.get(&format!("/zones/{}/state", pct(zone)))?;
            emit(json, &state, direct::status_text)?;
        }
        Command::Rooms { alias: None } => {
            let rooms: Vec<RoomDto> = daemon.get("/rooms")?;
            remember_rooms(global, rooms.iter().map(|r| r.name.clone()));
            emit(json, &rooms, |r| direct::rooms_text(r))?;
        }
        Command::Favorites { zone } => {
            let favorites: Vec<FavoriteDto> =
                daemon.get(&format!("/favorites?zone={}", pct(zone)))?;
            emit(json, &favorites, |f| direct::favorites_text(f))?;
        }
        Command::Playlists { zone } => {
            let playlists: Vec<SonosPlaylistDto> =
                daemon.get(&format!("/sonos/playlists?zone={}", pct(zone)))?;
            emit(json, &playlists, |p| sonos_playlists::text(p))?;
        }
        Command::LineIn { zone } => {
            let request = ZoneRequest { zone: zone.clone() };
            let zone = request.zone()?;
            let sources: LineInSourcesDto = daemon.get(&format!("/line-in?zone={}", pct(zone)))?;
            emit(json, &sources, LineInSourcesDto::text)?;
        }
        Command::Queue {
            zone,
            offset,
            limit,
        } => {
            let queue: QueueDto = daemon.get(&format!(
                "/zones/{}/queue?offset={offset}&limit={limit}",
                pct(zone)
            ))?;
            emit(json, &queue, QueueDto::text)?;
        }
        Command::History {
            zone,
            limit,
            page,
            query,
            before,
        } => {
            let paged = *page || before.is_some() || query.is_some();
            let query = fsonos_api::reads::history_search_query(query.as_deref())?;
            let route = if paged { "/history/page" } else { "/history" };
            let mut path = format!("{route}?limit={limit}");
            if let Some(zone) = zone {
                let _ = write!(path, "&zone={}", pct(zone));
            }
            if let Some(cursor) = before {
                let _ = write!(path, "&before={cursor}");
            }
            if let Some(query) = query {
                let _ = write!(path, "&query={}", pct(query));
            }
            if paged {
                let archive: fsonos_api::PlayPageDto = daemon.get(&path)?;
                emit(json, &archive, direct::history_page_text)?;
            } else {
                let plays: Vec<PlayDto> = daemon.get(&path)?;
                emit(json, &plays, |p| direct::history_text(p))?;
            }
        }
        Command::Log {
            client,
            since,
            limit,
        } => {
            let mut query = format!("/actions?limit={limit}");
            if let Some(client) = client {
                let _ = write!(query, "&client={}", pct(client));
            }
            if let Some(since) = since.as_deref().map(crate::seconds_ago).transpose()? {
                let _ = write!(query, "&since={since}");
            }
            let actions: Vec<ActionDto> = daemon.get(&query)?;
            emit(json, &actions, |a| direct::actions_text(a))?;
        }
        _ => unreachable!("not a read through the daemon"),
    }
    Ok(())
}

/// What a command with a route loses run directly: a DJ started from here
/// plays the works it queues, with no daemon to queue more.
fn warn_direct(command: &Command) {
    if let Command::Dj {
        action: DjAction::Start(_),
    } = command
    {
        tracing::warn!(
            "the DJ runs in fsonos serve: started without it, it plays \
             the works it queues now and no more"
        );
    }
}

/// `fsonos sleep` through the daemon: set, extend or cancel its fading
/// timer, or show the group's.
fn sleep(daemon: &Daemon, json: bool, args: &schedule_cmd::SleepArgs) -> anyhow::Result<()> {
    match schedule_cmd::sleep_request(args)? {
        None => {
            let path = args.zone.as_deref().map_or_else(
                || "/sleep".to_owned(),
                |z| format!("/sleep?zone={}", pct(z)),
            );
            let timers: Vec<SleepTimerDto> = daemon.get(&path)?;
            emit(json, &timers, |t| {
                schedule_cmd::timers_text(args.zone.as_deref(), t)
            })
        }
        Some(req) => {
            let timers: SleepOutcome = daemon.post("/sleep", &req)?;
            schedule_cmd::emit_sleep_outcome(json, &timers)
        }
    }
}

impl crate::SearchAndPlay for Daemon {
    fn search(&self, req: &SearchRequest) -> Result<Vec<HitDto>, Failure> {
        let mut path = format!("/library/search?q={}", pct(&req.query));
        if let Some(zone) = &req.zone {
            let _ = write!(path, "&zone={}", pct(zone));
        }
        if let Some(limit) = req.limit {
            let _ = write!(path, "&limit={limit}");
        }
        self.get(&path)
    }

    fn search_and_play(&self, req: &SearchPlayRequest) -> Result<OutcomeDto, Failure> {
        self.post("/library/play", req)
    }
}

/// Refresh the room cache completions read (see `crate::completions`).
fn remember_rooms(global: &GlobalArgs, rooms: impl IntoIterator<Item = String>) {
    if let Some(dir) = global.data_dir() {
        crate::completions::remember_rooms(&dir, rooms);
    }
}

/// The route and body of a `--fade` pause or volume, which have routes of
/// their own; `None` for anything else.
fn fade_request(command: &Command) -> Result<Option<(&'static str, serde_json::Value)>, Failure> {
    let (path, body) = match command {
        Command::Pause {
            target,
            fade: Some(secs),
        } => (
            "/pause/fade",
            serde_json::to_value(FadePauseRequest {
                zone: target.zone.clone(),
                fade_secs: *secs,
                expected_revision: target.expected_revision.clone(),
            }),
        ),
        Command::Volume {
            zone,
            level,
            group,
            fade: Some(secs),
        } => (
            "/volume/fade",
            serde_json::to_value(crate::fade_volume_request(zone, level, *group, *secs)?),
        ),
        _ => return Ok(None),
    };
    let body = body.map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))?;
    Ok(Some((path, body)))
}

/// The route and body a control subcommand sends, as `plan_for` plans it
/// directly.
fn control_request(
    daemon: &Daemon,
    command: &Command,
) -> Result<(&'static str, serde_json::Value), Failure> {
    let value = |v: Result<serde_json::Value, serde_json::Error>| {
        v.map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))
    };
    let zone = |zone: &String| value(serde_json::to_value(ZoneRequest { zone: zone.clone() }));
    if let Some(fade) = fade_request(command)? {
        return Ok(fade);
    }
    if let Some((path, request, _)) = crate::transport_request(command) {
        return Ok((path, value(serde_json::to_value(request))?));
    }
    Ok(match command {
        Command::Play { zone, tv: true, .. } => {
            let request = ZoneRequest { zone: zone.clone() };
            request.zone()?;
            ("/tv-input", value(serde_json::to_value(request))?)
        }
        Command::Play {
            zone,
            line_in: Some(source),
            ..
        } => {
            let request = PlayLineInRequest {
                zone: zone.clone(),
                source: source.clone(),
            };
            request.validate()?;
            ("/line-in/play", value(serde_json::to_value(request))?)
        }
        Command::Play {
            zone,
            source_uri,
            title,
            ..
        } => {
            let source_uri = source_uri.clone().ok_or_else(|| {
                Failure::invalid("nothing to play")
                    .with_hint("Give a source URI, --favorite <name> or --playlist <name>; see fsonos favorites and fsonos playlists.")
            })?;
            (
                "/play",
                value(serde_json::to_value(PlayRequest {
                    zone: zone.clone(),
                    source_uri,
                    title: title.clone(),
                }))?,
            )
        }
        Command::Seek { zone, position } => (
            "/seek",
            value(serde_json::to_value(crate::seek_request(zone, position)?))?,
        ),
        Command::Ungroup { zone: z } => ("/ungroup", zone(z)?),
        Command::Volume {
            zone, level, group, ..
        } => (
            "/volume",
            value(serde_json::to_value(crate::volume_request(
                zone, level, *group,
            )?))?,
        ),
        Command::Mute { zone, state } => (
            "/mute",
            value(serde_json::to_value(MuteRequest {
                zone: zone.clone(),
                mute: *state == Switch::On,
            }))?,
        ),
        Command::Group { zone, to } => (
            "/group",
            value(serde_json::to_value(GroupRequest {
                zone: zone.clone(),
                to: to.clone(),
            }))?,
        ),
        Command::Move { zone, to, copy } => (
            "/move",
            value(serde_json::to_value(MoveRequest {
                zone: zone.clone(),
                to: to.clone(),
                copy: *copy,
            }))?,
        ),
        Command::Party { target } => {
            // A household label names the household, as `party_request` decides.
            let zones: Vec<ZoneDto> = daemon.get("/zones")?;
            let req = match target.as_deref() {
                Some(t)
                    if zones
                        .iter()
                        .any(|z| z.household.eq_ignore_ascii_case(t.trim())) =>
                {
                    PartyRequest {
                        zone: None,
                        household: Some(t.to_owned()),
                    }
                }
                Some(t) => PartyRequest {
                    zone: Some(t.to_owned()),
                    household: None,
                },
                None => PartyRequest::default(),
            };
            ("/party", value(serde_json::to_value(req))?)
        }
        Command::Dj { action } => match action.daemon_request() {
            Some((path, body)) => (path, value(body)?),
            None => return Err(Failure::new(ErrorCode::Internal, "not a DJ control")),
        },
        _ => {
            return Err(Failure::new(ErrorCode::Internal, "not a control command"));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};

    #[test]
    fn long_running_commands_share_the_web_remotes_response_budget() {
        for path in [
            "/queue",
            "/queue?trace=1",
            "/queue/tracks",
            "/queue/tracks?trace=1",
            "/queue/selection",
            "/queue/selection?trace=1",
            "/sonos/playlists/play",
            "/sonos/playlists/play?trace=1",
            "/sonos/playlists/tracks",
            "/sonos/playlists/tracks?trace=1",
            "/sonos/playlists/remove-tracks",
            "/sonos/playlists/remove-tracks?trace=1",
            "/sonos/playlists/move-tracks",
            "/sonos/playlists/move-tracks?trace=1",
            "/sonos/playlists/append-tracks",
            "/sonos/playlists/append-tracks?trace=1",
            "/sonos/playlists/add-tracks",
            "/sonos/playlists/add-tracks?trace=1",
            "/sonos/playlists/create",
            "/sonos/playlists/create?trace=1",
            "/play/tracks",
            "/play/tracks?trace=1",
            "/sources/control",
            "/sources/control?trace=1",
            "/sleep",
            "/sleep?trace=1",
            "/pause/fade",
            "/pause/fade?trace=1",
            "/dj/start",
            "/dj/skip",
            "/dj/rehearse",
            "/scenes/Dinner/apply",
            "/scenes/Evening%20music/apply?trace=1",
            "/scenes/Evening%2Fquiet/apply?trace=1",
        ] {
            assert_eq!(command_timeout(path), LONG_CALL, "{path}");
        }
        for path in [
            "/play",
            "/pause",
            "/volume",
            "/queue/play",
            "/queue/remove",
            "/scenes/save",
            "/scenes/Dinner",
            "/scenes/Dinner/nested/apply",
            "/scenes/Dinner/apply/extra",
            "/scenes//apply",
            "/dj",
            "/djs/start",
            "/sources/control/extra",
            "/sleep/extra",
            "/pause/fade/extra",
        ] {
            assert_eq!(command_timeout(path), CALL, "{path}");
        }
        for path in ["/announce", "/announce?trace=1"] {
            assert_eq!(command_timeout(path), ANNOUNCE_CALL, "{path}");
        }
    }

    /// A directory of this test's own: the pid alone recurs across runs on a
    /// worker (and across jobs in other pid namespaces sharing its temp dir).
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("fsonos-{name}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn every_announcement_command_has_a_daemon_route() {
        use clap::Parser;
        for args in [
            vec!["fsonos", "say", "hello"],
            vec!["fsonos", "chime", "bell"],
            vec!["fsonos", "announce", "--file", "clip.wav"],
        ] {
            assert!(routable(&crate::Cli::try_parse_from(args).unwrap().command));
        }
    }

    #[test]
    fn line_in_commands_route_to_the_daemon_without_constructing_renderer_uris() {
        use clap::Parser;
        let daemon = Daemon {
            addr: Endpoint::Socket("127.0.0.1:1".parse().unwrap()),
            token: None,
            claim: None,
        };
        let read = crate::Cli::try_parse_from(["fsonos", "line-in", "Den & Study@S2"])
            .unwrap()
            .command;
        assert!(routable(&read));
        for flag in ["--tv", "--spdif"] {
            let tv = crate::Cli::try_parse_from(["fsonos", "play", "Den & Study@S2", flag])
                .unwrap()
                .command;
            assert!(routable(&tv));
            assert_eq!(
                control_request(&daemon, &tv).unwrap(),
                ("/tv-input", serde_json::json!({"zone":"Den & Study@S2"}))
            );
        }
        for source in ["RINCON_INPUT_RIGHT", "Music Room@S2", "turntable"] {
            let command = crate::Cli::try_parse_from([
                "fsonos",
                "play",
                "Den & Study@S2",
                "--line-in",
                source,
            ])
            .unwrap()
            .command;
            assert!(routable(&command));
            assert_eq!(
                control_request(&daemon, &command).unwrap(),
                (
                    "/line-in/play",
                    serde_json::json!({"zone":"Den & Study@S2", "source":source})
                )
            );
        }
        for (zone, source) in [(" ", "RINCON_INPUT"), ("Den", " "), ("Den", "bad\nsource")] {
            let command = crate::Cli::try_parse_from(["fsonos", "play", zone, "--line-in", source])
                .unwrap()
                .command;
            assert!(control_request(&daemon, &command).is_err());
        }
    }

    #[test]
    fn a_lost_announcement_response_never_suggests_replaying_it() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: None,
            claim: None,
        };
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut line = String::new();
            let mut body_len = 0;
            loop {
                use std::io::BufRead as _;
                line.clear();
                assert!(
                    reader.read_line(&mut line).unwrap() > 0,
                    "request headers ended early"
                );
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    body_len = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; body_len];
            reader.read_exact(&mut body).unwrap();
            let request: AnnounceRequest = serde_json::from_slice(&body).unwrap();
            assert_eq!(request.chime.as_deref(), Some("bell"));
            // The command was received, but no response reached its caller.
        });
        let failure = daemon
            .announce(&AnnounceRequest {
                chime: Some("bell".into()),
                ..AnnounceRequest::default()
            })
            .unwrap_err();
        worker.join().unwrap();
        assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
        assert!(!failure.retryable());
        assert!(failure.hint.contains("may still be running"));
        assert!(!failure.hint.contains("--direct"));
    }

    /// Receive the complete request, then answer once (or drop its reply).
    /// Retain the listener so a second queued request cannot go unnoticed.
    fn daemon_reply(method: &str, response: &[u8]) -> Result<serde_json::Value, Failure> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: None,
            claim: None,
        };
        let response = response.to_vec();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(&response).unwrap();
            (listener, first)
        });
        let result = daemon.call(method, "/example", Some("{}"), Duration::from_secs(5));
        let (listener, first) = worker.join().unwrap();
        assert!(first.starts_with(&format!("{method} /example ")), "{first}");
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "a command must be sent only once"
        );
        result
    }

    fn json_response(status: u16, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn unconfirmed_mutations_are_not_retryable_after_lost_or_unreadable_replies() {
        let replies = [
            Vec::new(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}".to_vec(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n\"\xff\"".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 16777217\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n".to_vec(),
            json_response(200, "{\"incomplete\":"),
            json_response(502, "upstream connection closed"),
        ];
        for method in ["POST", "PUT", "DELETE"] {
            for reply in &replies {
                let failure = daemon_reply(method, reply).unwrap_err();
                assert_eq!(
                    failure.code,
                    ErrorCode::OutcomeUncertain,
                    "{method}: {failure}"
                );
                assert!(!failure.retryable(), "{method}: {failure}");
                assert!(failure.hint.contains("action log"), "{method}: {failure}");
                assert!(!failure.hint.starts_with("Retry"), "{method}: {failure}");
            }
        }
    }

    #[test]
    fn reads_keep_their_failure_classification_and_typed_refusals_are_preserved() {
        assert_eq!(
            daemon_reply("GET", &[]).unwrap_err().code,
            ErrorCode::NotReady
        );
        assert!(daemon_reply("GET", &[]).unwrap_err().retryable());
        assert_eq!(
            daemon_reply("GET", &json_response(200, "{"))
                .unwrap_err()
                .code,
            ErrorCode::Internal
        );
        for (code, status) in [(ErrorCode::PolicyDenied, 403), (ErrorCode::NotReady, 503)] {
            let body = serde_json::json!({
                "code": code, "detail": "request refused before dispatch", "hint": "daemon hint",
                "suggestions": [], "upnp_code": null, "retryable": code.retryable(),
            })
            .to_string();
            for method in ["GET", "POST", "PUT", "DELETE"] {
                let failure = daemon_reply(method, &json_response(status, &body)).unwrap_err();
                assert_eq!(failure.code, code, "{method}: {failure}");
                assert_eq!(failure.hint, "daemon hint");
                assert_eq!(failure.retryable(), code.retryable());
                assert_eq!(
                    daemon_reply(method, &json_response(200, "{}")),
                    Ok(serde_json::json!({}))
                );
            }
        }
    }

    #[test]
    fn daemon_errors_retain_all_targets_and_cannot_become_retryable() {
        let body = serde_json::json!({
            "code": "PLAYER_UNREACHABLE", "detail": "neither target completed",
            "hint": "Inspect each target; do not replay the batch.",
            "suggestions": [], "retryable": false,
            "batch": {"complete": false, "results": [
                {"household": "S1", "target": "FIRST", "zone": "Kitchen",
                 "result": {"status": "failed", "error": {
                     "code": "PLAYER_UNREACHABLE", "detail": "no answer",
                     "hint": "Check power.", "suggestions": [], "retryable": true
                 }}},
                {"household": "S2", "target": "SECOND", "zone": "Study",
                 "result": {"status": "not_attempted"}}
            ]}
        });
        let failure = daemon_reply("POST", &json_response(503, &body.to_string())).unwrap_err();
        assert_eq!(failure.status(), 503);
        assert!(!failure.retryable());
        assert_eq!(serde_json::to_value(failure.body()).unwrap(), body);
        assert!(failure.cli_text().contains("SECOND"));
    }

    /// What a daemon at a fresh listener receives for `forward(method, ...)`:
    /// its request line and body. It answers nothing.
    fn forwarded(method: &str, body: Option<&serde_json::Value>) -> (String, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: None,
            claim: None,
        };
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut sent = vec![0; length];
            reader.read_exact(&mut sent).unwrap();
            (
                first.trim_end().to_owned(),
                String::from_utf8(sent).unwrap(),
            )
        });
        let failure = daemon.forward(method, "/scenes/evening", body).unwrap_err();
        assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
        assert!(!failure.retryable());
        worker.join().unwrap()
    }

    #[test]
    fn stdio_deletion_retains_its_reviewed_scene_revision_on_the_wire() {
        let request = serde_json::json!({"expected_revision": "scene-v1:reviewed"});
        let (line, body) = forwarded("DELETE", Some(&request));
        assert!(line.starts_with("DELETE /scenes/evening "), "{line}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            request
        );
    }

    #[test]
    fn the_stdio_server_forwards_each_method_as_itself() {
        let (line, _) = forwarded("DELETE", None);
        assert!(line.starts_with("DELETE /scenes/evening "), "{line}");
        let levels = serde_json::json!({ "volume": 12 });
        let (line, body) = forwarded("PUT", Some(&levels));
        assert!(line.starts_with("PUT /scenes/evening "), "{line}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            levels
        );
        let (line, body) = forwarded("POST", None);
        assert!(line.starts_with("POST /scenes/evening "), "{line}");
        assert_eq!(body, "{}");

        // A method the client does not send is refused, with no request.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: None,
            claim: None,
        };
        let refused = daemon
            .forward("PATCH", "/scenes/evening", None)
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Internal);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "nothing was sent");
    }

    #[test]
    fn the_stdio_server_names_itself_only_alongside_the_token() {
        let headers = |daemon: Daemon, listener: std::net::TcpListener| {
            let worker = std::thread::spawn(move || {
                use std::io::BufRead as _;
                let (stream, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(stream);
                let mut seen = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    seen.push(line.trim_end().to_lowercase());
                }
                seen
            });
            // No answer comes back; only the request matters here.
            let _ = daemon.get::<serde_json::Value>("/zones");
            worker.join().unwrap()
        };
        let bind = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listener = bind();
        let with_token = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: Some("secret".into()),
            claim: None,
        }
        .for_stdio_mcp();
        let sent = headers(with_token, listener);
        assert!(
            sent.contains(&"x-fsonos-client: mcp-stdio".to_string()),
            "{sent:?}"
        );
        // Without the token there is nothing to claim with.
        let listener = bind();
        let without = Daemon {
            addr: Endpoint::Socket(listener.local_addr().unwrap()),
            token: None,
            claim: None,
        }
        .for_stdio_mcp();
        let sent = headers(without, listener);
        assert!(
            !sent.iter().any(|h| h.starts_with("x-fsonos-client")),
            "{sent:?}"
        );
    }

    #[test]
    fn responses_parse_with_a_length_or_in_chunks() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]";
        assert_eq!(parse_response(plain).unwrap(), (200, "[]".to_string()));
        let chunked =
            b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=y\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(chunked).unwrap(),
            (404, "{\"a\":1}".to_string())
        );
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n").is_err());
    }

    #[test]
    fn responses_require_complete_and_consistent_http_framing() {
        for raw in [
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nContent-Length: invalid\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]xx0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\n",
        ] {
            assert!(parse_response(raw.as_bytes()).is_err(), "{raw:?}");
        }
        for raw in [
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\ncontent-length: 2\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\nTrailer: value\r\n\r\n",
        ] {
            assert_eq!(parse_response(raw.as_bytes()).unwrap(), (200, "[]".into()));
        }
    }

    #[test]
    fn path_segments_are_percent_encoded() {
        assert_eq!(pct("Living Room"), "Living%20Room");
        assert_eq!(pct("Kitchen@S1/x"), "Kitchen%40S1%2Fx");
        assert_eq!(pct("Wohnzimmer-ü"), "Wohnzimmer-%C3%BC");
    }

    #[test]
    fn the_daemon_file_round_trips_owner_only_and_is_removed_only_by_its_writer() {
        let dir = scratch_dir("daemon-file");
        std::fs::create_dir_all(&dir).unwrap();
        let file = DaemonFile {
            http: "127.0.0.1:8099".parse().unwrap(),
            cli_token: "0123456789abcdef0123456789abcdef".into(),
            pid: 42,
            routes: None,
            serve: None,
        };
        write_daemon_file(&dir, &file).unwrap();
        assert_eq!(read_daemon_file(&dir), Some(file));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(DAEMON_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        remove_daemon_file(&dir, 7);
        assert!(
            read_daemon_file(&dir).is_some(),
            "another daemon's file stays"
        );
        remove_daemon_file(&dir, 42);
        assert!(read_daemon_file(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn local_args(dir: &Path) -> GlobalArgs {
        use clap::Parser;
        crate::Cli::try_parse_from(["fsonos", "--data-dir", dir.to_str().unwrap(), "zones"])
            .unwrap()
            .global
    }

    #[test]
    fn a_failed_probe_cannot_bypass_the_owner_and_a_later_healthy_command_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let DirLock::Held(_owner) = lock_data_dir(dir.path()).unwrap() else {
            panic!("the daemon owns its data directory");
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let file = DaemonFile {
            http: listener.local_addr().unwrap(),
            cli_token: "test-local-daemon-token".into(),
            pid: std::process::id(),
            routes: None,
            serve: None,
        };
        write_daemon_file(dir.path(), &file).unwrap();
        let worker = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in [
                json_response(503, r#"{"status":"busy"}"#),
                json_response(200, r#"{"status":"ok"}"#),
                json_response(200, r#"{"done":"paused","changed":true,"notes":[]}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut headers = Vec::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    headers.push(line.trim_end().to_lowercase());
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let _ = stream.write_all(&response);
                requests.push((first, headers, body));
            }
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "the command was not replayed");
            requests
        });
        let global = local_args(dir.path());
        let refused = Daemon::find(&global, false).unwrap_err();
        assert_eq!(refused.code, ErrorCode::NotReady);
        assert!(refused.detail.contains("still owns this data directory"));
        // An explicit retry starts with another read-only probe. The failed
        // selection sent no speaker command to the daemon or to a direct path.
        let daemon = Daemon::find(&global, false)
            .unwrap()
            .expect("the recovered daemon receives the requested command");
        let request = serde_json::json!({"zone": "Room@S1"});
        let outcome: serde_json::Value = daemon.post("/pause", &request).unwrap();
        assert_eq!(outcome["done"], "paused");
        let requests = worker.join().unwrap();
        assert!(requests[0].0.starts_with("GET /health "));
        assert!(requests[1].0.starts_with("GET /health "));
        assert!(requests[2].0.starts_with("POST /pause "));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&requests[2].2).unwrap(),
            request
        );
        let token_header = format!("{}: {}", fsonos_api::identity::CLI_TOKEN, file.cli_token);
        assert!(requests[2].1.contains(&token_header.to_lowercase()));
    }

    #[test]
    fn startup_ownership_without_usable_metadata_prevents_automatic_direct_control() {
        let dir = tempfile::tempdir().unwrap();
        let DirLock::Held(_owner) = lock_data_dir(dir.path()).unwrap() else {
            panic!("the daemon owns its data directory");
        };
        let global = local_args(dir.path());
        for metadata in [None, Some("{partial")] {
            if let Some(contents) = metadata {
                std::fs::write(dir.path().join(DAEMON_FILE), contents).unwrap();
            }
            for require in [false, true] {
                let failure = Daemon::find(&global, require).unwrap_err();
                assert_eq!(failure.code, ErrorCode::NotReady);
                assert!(failure.detail.contains("still owns this data directory"));
                assert!(failure.hint.contains("No direct command was sent"));
            }
        }
        let mut direct = global;
        direct.direct = true;
        assert!(Daemon::find(&direct, false).unwrap().is_none());
    }

    #[test]
    fn a_new_owner_with_stale_daemon_metadata_cannot_select_direct_control() {
        let dir = tempfile::tempdir().unwrap();
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let file = DaemonFile {
            http: unused.local_addr().unwrap(),
            cli_token: "stale-test-daemon-token".into(),
            pid: 42,
            routes: None,
            serve: None,
        };
        drop(unused);
        write_daemon_file(dir.path(), &file).unwrap();
        let DirLock::Held(_owner) = lock_data_dir(dir.path()).unwrap() else {
            panic!("a new daemon is starting with the previous daemon's metadata");
        };
        let failure = Daemon::find(&local_args(dir.path()), false).unwrap_err();
        assert_eq!(failure.code, ErrorCode::NotReady);
        assert!(failure.detail.contains("still owns this data directory"));
        assert!(failure.hint.contains("No direct command was sent"));
    }

    #[test]
    fn unowned_stale_metadata_keeps_the_existing_dead_daemon_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let file = DaemonFile {
            http: unused.local_addr().unwrap(),
            cli_token: "stale-test-daemon-token".into(),
            pid: 42,
            routes: None,
            serve: None,
        };
        drop(unused);
        write_daemon_file(dir.path(), &file).unwrap();
        let global = local_args(dir.path());
        assert!(!daemon_owns_data_dir(&global).unwrap());
        assert!(Daemon::find(&global, false).unwrap().is_none());
        assert_eq!(
            Daemon::find(&global, true).unwrap_err().code,
            ErrorCode::NotReady
        );
        assert!(!dir.path().join(DAEMON_LOCK).exists());
    }

    #[test]
    fn ownership_checks_never_create_paths_or_turn_inspection_errors_into_direct_control() {
        let parent = tempfile::tempdir().unwrap();
        let absent = parent.path().join("not-created");
        let global = local_args(&absent);
        assert!(Daemon::find(&global, false).unwrap().is_none());
        assert!(!absent.exists());

        // An unusable existing lock must not be treated as an absent owner.
        std::fs::create_dir(parent.path().join(DAEMON_LOCK)).unwrap();
        let failure = Daemon::find(&local_args(parent.path()), false).unwrap_err();
        assert_eq!(failure.code, ErrorCode::NotReady);
        assert!(failure.detail.contains("cannot check"));
        assert!(failure.hint.contains("No direct command was sent"));
    }

    #[test]
    fn a_dead_daemon_is_noticed_within_the_probe() {
        // A port nothing listens on: the probe fails fast, never hangs.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = free.local_addr().unwrap();
        drop(free);
        let daemon = Daemon {
            addr: Endpoint::Socket(addr),
            token: None,
            claim: None,
        };
        let started = std::time::Instant::now();
        assert!(daemon.healthy().is_err());
        assert!(started.elapsed() < PROBE * 4, "{:?}", started.elapsed());
    }

    #[test]
    fn event_readers_refresh_local_credentials_without_crossing_route_boundaries() {
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let routes = dir.path().join("routes.toml");
        std::fs::write(&routes, "[routes]\n").unwrap();
        let global = crate::Cli::try_parse_from([
            "fsonos",
            "--data-dir",
            dir.path().to_str().unwrap(),
            "--routes",
            routes.to_str().unwrap(),
            "events",
        ])
        .unwrap()
        .global;
        let mut file = DaemonFile {
            http: "127.0.0.1:1".parse().unwrap(),
            cli_token: "old-local-token".into(),
            pid: 1,
            routes: Some(routes),
            serve: None,
        };
        write_daemon_file(dir.path(), &file).unwrap();
        let mut daemon = Daemon::local(&global, true)
            .unwrap()
            .unwrap()
            .for_stdio_mcp();
        file.http.set_port(2);
        file.cli_token = "replacement-local-token".into();
        write_daemon_file(dir.path(), &file).unwrap();
        assert!(daemon.refresh_local(&global).unwrap());
        assert!(!daemon.refresh_local(&global).unwrap());
        assert_eq!(daemon.addr.to_string(), "127.0.0.1:2");
        assert_eq!(daemon.token.as_deref(), Some("replacement-local-token"));
        assert_eq!(daemon.claim, Some("mcp-stdio"));

        file.routes = None;
        file.http.set_port(3);
        write_daemon_file(dir.path(), &file).unwrap();
        assert_eq!(
            daemon.refresh_local(&global).unwrap_err().code,
            ErrorCode::NotReady
        );
        assert_eq!(daemon.addr.to_string(), "127.0.0.1:2");

        let mut remote = Daemon {
            addr: Endpoint::Url("https://example.test".into()),
            token: None,
            claim: None,
        };
        assert!(!remote.refresh_local(&global).unwrap());
        assert_eq!(remote.addr.to_string(), "https://example.test");
        assert!(remote.token.is_none());
    }

    /// A daemon that answers `GET /health` (and nothing else), for `n`
    /// connections.
    fn healthy_daemon(n: usize) -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(n) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = r#"{"status":"ok"}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        addr
    }

    #[test]
    fn the_data_directory_lock_admits_one_daemon() {
        let dir = scratch_dir("lock");
        let DirLock::Held(held) = lock_data_dir(&dir).unwrap() else {
            panic!("the first take holds the lock");
        };
        // While it is held, another take is refused and names the daemon
        // its daemon.json records.
        let file = DaemonFile {
            http: "127.0.0.1:8099".parse().unwrap(),
            cli_token: "0123456789abcdef0123456789abcdef".into(),
            pid: 42,
            routes: None,
            serve: None,
        };
        write_daemon_file(&dir, &file).unwrap();
        assert!(
            matches!(lock_data_dir(&dir).unwrap(), DirLock::Busy(Some(f)) if f.pid == 42),
            "a second daemon is refused"
        );
        // Once the holder is gone, the next daemon takes it, whatever
        // daemon.json says.
        drop(held);
        // A child another test forks in this window shares the lock's file
        // description until it execs, so the lock can outlive the drop for
        // a moment: try again briefly, as a restarting daemon would.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let retaken = loop {
            match lock_data_dir(&dir).unwrap() {
                DirLock::Held(_) => break true,
                DirLock::Busy(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                DirLock::Busy(_) => break false,
            }
        };
        assert!(retaken, "once the holder is gone, the next daemon takes it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_simulator_command_asks_only_a_daemon_under_the_same_routes_file() {
        use clap::Parser;
        let dir = scratch_dir("confined");
        let DirLock::Held(_owner) = lock_data_dir(&dir).unwrap() else {
            panic!("the daemon owns its data directory");
        };
        let routes = dir.join("routes.toml");
        std::fs::write(&routes, "[routes]\n").unwrap();
        let (dir_s, routes_s) = (dir.to_str().unwrap(), routes.to_str().unwrap());
        let global = |args: &[&str]| {
            let mut all = vec!["fsonos", "--data-dir", dir_s];
            all.extend_from_slice(args);
            all.push("zones");
            crate::Cli::try_parse_from(all).unwrap().global
        };
        let daemon_file = |http: SocketAddr, routes: Option<&Path>| {
            let file = DaemonFile {
                http,
                cli_token: "0123456789abcdef0123456789abcdef".into(),
                pid: 42,
                routes: routes.map(Path::to_path_buf),
                serve: None,
            };
            write_daemon_file(&dir, &file).unwrap();
        };

        // The real house's daemon (no routes file).
        daemon_file(healthy_daemon(1), None);
        assert!(
            Daemon::find(&global(&[]), false).unwrap().is_some(),
            "a plain command asks it"
        );
        assert!(
            Daemon::find(&global(&["--routes", routes_s]), false)
                .unwrap()
                .is_none(),
            "a simulator command runs directly instead"
        );
        let refused = Daemon::find(&global(&["--routes", routes_s, "--daemon"]), true).unwrap_err();
        assert!(
            refused.detail.contains("runs under no routes file"),
            "{}",
            refused.detail
        );

        // A daemon of the simulator's own: only its commands ask it.
        daemon_file(healthy_daemon(1), Some(&routes));
        assert!(
            Daemon::find(&global(&["--routes", routes_s]), false)
                .unwrap()
                .is_some()
        );
        assert!(Daemon::find(&global(&[]), false).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
