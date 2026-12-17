//! `fsonos serve`: the long-lived daemon.
//!
//! One shared [`Surface`] (the LAN, the house policy, and the live model)
//! backs both control surfaces: the HTTP API and the MCP server over
//! streamable HTTP (`/mcp`). Each listens on its own thread and runtime.
//! Once both are bound, a ready line on stderr names the actual addresses (so
//! ephemeral `:0` ports are usable), then the daemon runs until SIGINT,
//! SIGTERM, or an essential worker stops. A worker failure drains pending
//! work and exits unsuccessfully so the service manager can restart it.
//! It keeps running when discovery finds nothing: calls answer
//! `NOT_READY` until the speakers do (TN3179: macOS shows the Local Network
//! prompt only to a process that stays alive).
//!
//! The live model ([`Live`]) surveys in the background and keeps the zones
//! current from the players' GENA events, which arrive on the events port
//! (`--events-port`). A second line, `fsonos serve: live ...`, says when its
//! first inventory and initial playback read attempts have finished, and
//! where events arrive. Stopping the daemon withdraws local subscriptions
//! and starts best-effort network cleanup.
//!
//! Unconfigured, HTTP and MCP listen on loopback plus this host's tailnet
//! addresses (ts-autobind); a third line,
//! `fsonos serve: listening (...)`, and the connect URLs follow the ready
//! line.
//!
//! HTTP and MCP callers are identified for each request. A loopback
//! listener's callers are local processes (`loopback-http`). With
//! `--tailscale-serve`, Serve's login header names a tailnet user on loopback;
//! tagged devices without that header stay `loopback-http`. On other binds
//! (the tailnet), Tailscale names each caller by its
//! address (WhoIs: a login, `tag:<name>` or node name, which the house
//! policy's `[clients]` tables apply to), and a caller it can't name is
//! `unknown`, which the default policy keeps read-only.
//!
//! Each HTTP listener admits browser requests only from its own origins
//! (its bound address and names); loopback ones also from the Tailscale
//! Serve origin the daemon learns while it runs ([`serve_origin`]).

use anyhow::Context as _;
use fastapi::{ServerConfig, TcpServer};
use fsonos_api::web::ServeOrigin;
use fsonos_api::{Failure, Identity, Surface, WebPolicy};
use fsonos_core::clock::SystemClock;
use fsonos_core::live::{Live, LiveConfig};
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::SqliteStore;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{self, GlobalArgs, ServeArgs};
use crate::dj::sync::LibrarySync;
use crate::schedule_cmd::SchedulerArgs;

mod announcement_recovery;
mod bridge_compat;
mod spotify_auth;

mod serve_origin;
mod supervision;
mod tailnet;
mod warning_file;

/// The data directory, or `INVALID_ARGUMENT` when none can be determined.
pub fn data_dir(global: &GlobalArgs) -> Result<PathBuf, Failure> {
    global.data_dir().ok_or_else(|| {
        Failure::invalid("no data directory is configured and HOME is unset")
            .with_hint("Set FSONOS_DATA_DIR (or HOME) and start again.")
    })
}

/// Take up the sleep timers of the daemon's last run, where the speakers
/// still keep their own, once the house is known: until the live model's
/// first survey finds it every group looks gone, and the timers would be
/// dropped. Off the main thread.
fn take_up_sleep_timers(surface: &Arc<Surface>) {
    let surface = Arc::clone(surface);
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline
            && !surface
                .households()
                .is_ok_and(|houses| houses.iter().any(|h| !h.rooms.is_empty()))
        {
            thread::sleep(Duration::from_millis(500));
        }
        let adopted = surface.adopt_sleep_timers();
        if adopted > 0 {
            tracing::info!("took up {adopted} sleep timer(s) from before the restart");
        }
    });
}

/// The house policy from `policy.toml` in `data_dir` (defaults when absent).
pub fn policy(data_dir: &Path) -> Result<Policy, Failure> {
    Policy::load(data_dir).map_err(|e| {
        Failure::invalid(e.to_string()).with_hint("Fix policy.toml in the data directory.")
    })
}

/// The surface the control servers share: the LAN (with any `--routes`),
/// surveyed with the global seeds and SSDP wait.
pub fn surface(global: &GlobalArgs, policy: Policy) -> Result<Surface, Failure> {
    // Stdio may forward every call. Read this host's seed file only when
    // a survey actually runs here, and use its current contents.
    let known = global.data_dir().map(crate::known_players::Cache::new);
    let discover_config = global.clone();
    let discover_known = known.clone();
    let discovery: fsonos_api::surface::DiscoverySurvey = Box::new(move |transport| {
        let seeds = discover_config.seed_addrs()?;
        let players = discover_known
            .as_ref()
            .map_or_else(Vec::new, crate::known_players::Cache::remembered_households);
        let found = fsonos_core::inventory::discover_with_diagnostics(
            transport,
            &seeds,
            &players,
            discover_config.wait(),
        )?;
        if let Some(cache) = &discover_known {
            cache.remember_survey(&found);
        }
        Ok(found)
    });
    let survey_config = global.clone();
    let survey_known = known;
    let survey: fsonos_api::surface::Survey = Box::new(move |transport| {
        let seeds = survey_config.seed_addrs()?;
        let found = fsonos_core::inventory::survey_known_first(
            transport,
            &seeds,
            || {
                survey_known
                    .as_ref()
                    .map_or_else(Vec::new, crate::known_players::Cache::remembered)
            },
            survey_config.wait(),
        )?;
        Ok(found.households)
    });
    let mut surface = Surface::new(global.lan()?, survey, policy, Box::new(SystemClock))
        .with_discovery(discovery)
        .with_dj(Box::new(crate::dj::SpotifyDj::new(
            global.data_dir().map(|d| d.join(crate::dj::MOODS_FILE)),
        )));
    if let Some(dir) = global.data_dir() {
        surface = crate::spotify_sources::install(surface, &dir, None);
    }
    Ok(surface)
}

/// The daemon's surface over a live model of the speakers: surveys and
/// reads through the (confined) transport, events through the LAN on
/// `events_port`. The caller owns the model: dropping the returned `Arc`
/// ends every subscription. With `library`, the DJ can refresh its
/// library from Spotify (`dj_sync`).
pub fn live_surface(
    global: &GlobalArgs,
    events_port: u16,
    policy: Policy,
    library: Option<Arc<LibrarySync>>,
) -> Result<(Surface, Arc<Live>), Failure> {
    let seeds = global.seed_addrs()?;
    let known = global.data_dir().map(crate::known_players::Cache::new);
    let known_for_remembered = known.clone();
    let remembered = move || {
        known_for_remembered
            .as_ref()
            .map_or_else(Vec::new, crate::known_players::Cache::remembered)
    };
    let wait = global.wait();
    let network = global.network()?;
    // The players fetch announcement clips from the event listener.
    let (media, files) = crate::announce_cmd::media(global.data_dir().as_deref());
    let config = LiveConfig {
        callback_port: events_port,
        media: Some(files),
        remembered: remembered(),
        // Each survey's players are remembered for the next start, reusing one
        // store connection across both reads and writes.
        surveyed: known.as_ref().map(crate::known_players::Cache::surveyed),
        ..LiveConfig::new(seeds.clone())
    };
    let live = Arc::new(Live::start_with(
        Arc::clone(&network.transport),
        network.lan,
        config,
    ));
    // Right after a regroup the surface surveys directly; see
    // `fsonos_api::surface::SETTLE`.
    let survey: fsonos_api::surface::Survey = Box::new(move |transport| {
        // Known players first, with no discovery window: a serve that already
        // knows the house must answer at once instead of blocking on the SSDP
        // wait while multicast is dead. With nothing remembered it falls back
        // to the waited survey inside.
        let found =
            fsonos_core::inventory::survey_known_first(transport, &seeds, &remembered, wait)?;
        Ok(found.households)
    });
    let surface = Surface::new(
        Box::new(network.transport),
        survey,
        policy,
        Box::new(SystemClock),
    )
    .with_live(&live)
    .with_dj(Box::new(
        crate::dj::SpotifyDj::new(global.data_dir().map(|d| d.join(crate::dj::MOODS_FILE)))
            .with_library(library)
            .with_saved_feeds(
                global
                    .data_dir()
                    .map(|d| d.join(crate::dj::saved::FEEDS_FILE)),
            ),
    ));
    let listener = Arc::downgrade(&live);
    let routes = listener.clone();
    let mut announcements = fsonos_api::surface::announce::Announcements::new(
        media,
        Box::new(move || listener.upgrade()?.snapshot().callback),
    )
    .with_media_route(Box::new(move |player| {
        routes.upgrade()?.callback_for(player)
    }));
    if let Some(directory) = global.data_dir() {
        announcements = announcements.with_journal(Arc::new(
            announcement_recovery::Journal::new(&directory).map_err(Failure::from)?,
        ));
    }
    let mut surface = surface.with_announcements(announcements);
    if let Some(dir) = global.data_dir() {
        surface = crate::spotify_sources::install(surface, &dir, None);
    }
    Ok((surface, live))
}

/// Print `fsonos serve: live ...` once the first inventory and initial
/// playback read attempts have finished. Ends with the model.
fn announce_live(live: &Arc<Live>) {
    // Subscribe before looking, so a survey finishing in between is seen.
    let changes = live.subscribe();
    if announce_if_found(live) {
        return;
    }
    let live: Weak<Live> = Arc::downgrade(live);
    let _ = thread::Builder::new()
        .name("fsonos-live-ready".into())
        .spawn(move || {
            loop {
                // Readiness can follow the last change, so recheck after a short wait too.
                match changes.recv_timeout(Duration::from_millis(100)) {
                    Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                let Some(live) = live.upgrade() else { return };
                if announce_if_found(&live) {
                    return;
                }
            }
        });
}

/// The live line, if the model is ready with players; whether it was printed.
fn announce_if_found(live: &Live) -> bool {
    if !live.wait_ready(Duration::ZERO) {
        return false;
    }
    let snapshot = live.snapshot();
    let players: usize = snapshot.households.iter().map(|h| h.players.len()).sum();
    if players > 0 {
        eprintln!(
            "fsonos serve: live households={} players={players} events={}",
            snapshot.households.len(),
            snapshot.callback.as_deref().unwrap_or("none"),
        );
    }
    players > 0
}

/// The store's file in the data directory (the name core's store uses).
pub const DB_FILE: &str = "fsonos.db";

/// `surface` with the action log kept in the data directory's store
/// (`fsonos.db`), recorded as `label`, and the owner's room aliases and house
/// policy from the same directory (`aliases.toml`, and `policy.toml` re-read
/// when it changes). A store that cannot open is a warning, not a refusal:
/// control still works, only undo and the log do not.
#[must_use]
pub fn with_action_log(surface: Surface, data_dir: &Path, label: &str) -> Surface {
    let surface = surface
        .with_aliases_file(data_dir.join(fsonos_api::surface::ALIASES_FILE))
        .with_policy_file(data_dir.to_path_buf());
    let opened = std::fs::create_dir_all(data_dir)
        .map_err(|e| e.to_string())
        .and_then(|()| SqliteStore::open(&data_dir.join(DB_FILE)).map_err(|e| e.to_string()));
    match opened {
        Ok(store) => surface.with_action_log(Box::new(store), label),
        Err(e) => {
            tracing::warn!(
                "no action log (undo unavailable): cannot open the store in {}: {e}",
                data_dir.display()
            );
            surface
        }
    }
}

/// Who the callers of a listener bound to `addr` are, for the house policy.
#[must_use]
pub fn listener_client(addr: SocketAddr) -> Client {
    if addr.ip().is_loopback() {
        Client::LoopbackHttp
    } else {
        Client::Unknown
    }
}

/// The data directory and its daemon lock, held for as long as the daemon
/// runs: a second daemon there would share its store and take over
/// daemon.json while this one still holds the event port, so the CLI would
/// talk to a daemon whose model is stale.
fn unshared_data_dir(global: &GlobalArgs) -> anyhow::Result<(PathBuf, std::fs::File)> {
    let data_dir = data_dir(global)?;
    let lock = crate::remote::lock_data_dir(&data_dir)
        .with_context(|| format!("lock the data directory {}", data_dir.display()))?;
    match lock {
        crate::remote::DirLock::Held(lock) => Ok((data_dir, lock)),
        crate::remote::DirLock::Busy(other) => anyhow::bail!(
            "fsonos serve already runs for this data directory{}: stop it first, or give \
             this one its own --data-dir and --events-port",
            other.map_or_else(String::new, |f| format!(
                " (pid {}, http://{})",
                f.pid, f.http
            ))
        ),
    }
}

/// The login this host's tailnet node belongs to (Tailscale's WhoIs of its
/// own address): the owner's own devices reach the daemon as it, so the
/// house policy's owner-only tools are theirs too. `None` off the tailnet,
/// for a tagged node (which has no owning login), or when Tailscale cannot
/// say.
fn owner_login(tailnet: &fsonos_tailscale::TailnetStatus) -> Option<String> {
    let login = tailnet::owner_login(tailnet);
    match &login {
        Some(login) => eprintln!(
            "fsonos serve: a Spotify sign-in may be started by the CLI and by {login}, \
             this host's tailnet login"
        ),
        None => eprintln!(
            "fsonos serve: a Spotify sign-in may be started by the CLI only (no tailnet login \
             names this host); policy.toml can grant it to others"
        ),
    }
    login
}

/// Run the bind guard over the HTTP API's and the MCP server's planned
/// addresses: warn about the ones it allows with a warning, refuse to start
/// on one it refuses.
fn vet_binds(
    args: &ServeArgs,
    tailnet: &fsonos_tailscale::TailnetStatus,
    [http, mcp]: [&fsonos_tailscale::BindPlan; 2],
) -> anyhow::Result<()> {
    let ours = config::own_tailnet_addrs(tailnet);
    for (listener, plan) in [("HTTP API", http), ("MCP server", mcp)] {
        for &addr in &plan.addrs {
            match config::check_control_bind(listener, addr, args.allow_unsafe_bind, &ours) {
                Ok(None) => {}
                Ok(Some(warning)) => tracing::warn!("{warning}"),
                Err(refusal) => return Err(refusal.into()),
            }
        }
    }
    Ok(())
}

/// Vet the configuration, start both servers, report readiness, and run
/// until SIGINT / SIGTERM or an essential worker stops unexpectedly.
pub fn run(global: &GlobalArgs, args: &ServeArgs, scheduler: &SchedulerArgs) -> anyhow::Result<()> {
    // Unconfigured listeners bind loopback plus the tailnet (ts-autobind).
    let tailnet = args.tailnet();
    let http_plan = args.http_plan(&tailnet);
    let mcp_plan = args.mcp_plan(&tailnet);
    vet_binds(args, &tailnet, [&http_plan, &mcp_plan])?;
    let (data_dir, _lock) = unshared_data_dir(global)?;
    // GET /doctor and the MCP doctor run what `fsonos doctor` runs: the
    // store, the LAN (discovery, each player, a GENA round trip) and the
    // aliases, then serve's own checks.
    let checks = crate::doctor::checks(global, args.clone())?;
    let library = Some(LibrarySync::for_serve(args, &data_dir, scheduler.clock()));
    let house = policy(&data_dir)?.with_owner(owner_login(&tailnet));
    let (surface, live) = live_surface(global, args.events_port, house, library.clone())?;
    let surface = surface
        .with_clock(scheduler.clock())
        .with_sleep(scheduler.sleep(&data_dir));
    // The owner's Spotify sign-in comes back to this daemon's own port.
    let surface = spotify_auth::install(surface, args, &data_dir);
    let surface = Arc::new(with_action_log(surface, &data_dir, "serve").with_doctor_checks(checks));
    // Retire process-local sleep continuation authority before a scheduler
    // may adopt old fades. Speaker recovery itself waits off the startup path.
    surface.prepare_announcement_recovery()?;
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stop))
            .context("install the SIGINT/SIGTERM handler")?;
    }
    let mut background = supervision::BackgroundWorkers::new(Arc::clone(&stop));
    background.push(
        announcement_recovery::start(&surface, &stop).context("start announcement recovery")?,
    );
    // Retain both live followers so a lost DJ/history worker cannot leave a
    // healthy-looking daemon that silently stops maintaining playback.
    for worker in fsonos_api::surface::follow_supervised(&surface, &stop)
        .context("start the live playback followers")?
    {
        background.push(worker);
    }
    // The DJ's library: refreshed when due at start, then daily.
    if let Some(worker) = crate::dj::sync::watch(library, Arc::clone(&stop))
        .context("start the Spotify library watcher")?
    {
        background.push(worker);
    }
    let mut ticking = start_scheduler(&surface, &stop)?;
    let counting = warning_file::keep(&data_dir, Arc::clone(&stop));

    // The local CLI's proof that it is the CLI (see crate::remote).
    let cli_token = fsonos_core::announce::clip::clip_id().context("make the CLI token")?;
    let names = tailnet_names(&tailnet);
    // The tools share one surface across every MCP listener. The transport
    // names each request; an absent identity must retain read-only defaults.
    let backend = fsonos_mcp::tools::Backend::shared(Arc::clone(&surface), Client::Unknown);
    anyhow::ensure!(
        fsonos_mcp::tools::install(backend),
        "the MCP backend is already installed"
    );
    let serve = ServeOrigin::default();
    let http = start_all("HTTP API", &http_plan, |addr| {
        start_http(
            &surface,
            addr,
            &names,
            args.tailscale_serve,
            &cli_token,
            &serve,
        )
    })?;
    let mcp = start_all("MCP server", &mcp_plan, |addr| {
        start_mcp(addr, &names, args.tailscale_serve)
    })?;
    let mut bridge = bridge_compat::start(&surface, args.bridge_compat)?;
    // One value per key: the e2e harness and scripts parse this line.
    eprintln!(
        "fsonos serve: ready http=http://{} mcp=http://{}/mcp data={}",
        http[0].1,
        mcp[0].1,
        data_dir.display()
    );
    if let Some(&(_, loopback)) = http.iter().find(|(_, a)| a.ip().is_loopback()) {
        record_daemon(global, args, &data_dir, loopback, &cli_token);
    }
    announce_tailnet(&tailnet, &http_plan, &http, &mcp, args.tailscale_serve);
    follow_serve(args, &tailnet, &serve, &stop);
    // Ownership follows Tailscale even with fixed or Serve binds. Automatic
    // HTTP and MCP listeners move with it; loopback and configured listeners
    // retain their startup lifecycle.
    let (mut http, automatic_http) = if tailnet::automatic_http(args) {
        let (local, automatic) = http
            .into_iter()
            .partition(|(_, addr)| addr.ip().is_loopback());
        (local, Some(automatic))
    } else {
        (http, None)
    };
    let (mut mcp, automatic_mcp) = if tailnet::automatic_mcp(args) {
        let (local, automatic) = mcp
            .into_iter()
            .partition(|(_, addr)| addr.ip().is_loopback());
        (local, Some(automatic))
    } else {
        (mcp, None)
    };
    let tailnet_watch = if tailnet::enabled(args) {
        tailnet::watch(
            tailnet::InitialListeners {
                http: automatic_http,
                mcp: automatic_mcp,
            },
            tailnet,
            Arc::clone(&surface),
            cli_token,
            args.tailscale_serve,
            serve,
            Arc::clone(&stop),
        )
    } else {
        None
    };
    announce_live(&live);

    let mut outcome = supervision::wait(&stop, || {
        worker_failure(
            &mut http,
            &mut bridge,
            &mut mcp,
            &mut ticking,
            &mut background,
            Some(live.as_ref()),
        )
    });
    if let Err(error) = &outcome {
        tracing::error!("stopping the daemon after a worker failure: {error:#}");
    }
    // Fence every HTTP/MCP/bridge worker before any shutdown cleanup. An
    // already admitted mutation keeps its place even if its client leaves.
    fsonos_api::off_thread::stop_accepting();
    let drain_deadline = Instant::now() + ANNOUNCE_DRAIN;
    eprintln!("fsonos serve: stopping");
    // Close admission before draining workers or listeners: queued clips and
    // speech synthesis must not outlive shutdown or begin another interruption.
    // Active clips use their ordinary ownership-checked restoration path.
    surface.stop_announcements();
    // Stop new queue maintenance before restoring fades and announcements.
    // In-flight I/O is never replayed and cannot hold shutdown indefinitely.
    if let Err(error) = background.shutdown()
        && outcome.is_ok()
    {
        outcome = Err(error);
    }
    // Fades in flight put their volumes back; runs in flight finish.
    if let Err(error) = ticking.shutdown() {
        tracing::warn!("{error:#}");
        if outcome.is_ok() {
            outcome = Err(error);
        }
    }
    // Keep the live model and serving runtimes available while accepted calls
    // finish their writes and receipts. This shares the existing
    // announcement recovery deadline rather than extending the stop budget.
    if !drain_requests(
        || {
            (
                surface.announcements_pending(),
                fsonos_api::off_thread::pending(),
            )
        },
        drain_deadline.saturating_duration_since(Instant::now()),
    ) && outcome.is_ok()
    {
        outcome = Err(anyhow::anyhow!(
            "the shutdown deadline expired with accepted work still in flight; its outcome is uncertain"
        ));
    }
    // Keep automatic CLI calls on this daemon until its work drains. Removing
    // the address earlier would send them into direct LAN mode during cleanup.
    crate::remote::remove_daemon_file(&data_dir, std::process::id());
    stop_http(&http);
    stop_http(&bridge);
    if let Some(watching) = tailnet_watch
        && watching.join().is_err()
    {
        tracing::warn!("the Tailscale ownership/listener watcher stopped with a panic");
    }
    stop_mcp(&mut mcp);
    // The surfaces hold the model weakly: this ends every subscription.
    drop(live);
    warning_file::finish(&data_dir, counting);
    outcome
}

/// Required listeners and the essential state workers stop the daemon on
/// failure. Automatic tailnet listeners are owned and retried by their
/// watcher instead.
fn worker_failure(
    http: &mut [(HttpStop, SocketAddr)],
    bridge: &mut [(HttpStop, SocketAddr)],
    mcp: &mut [(McpStop, SocketAddr)],
    scheduler: &mut supervision::SchedulerWorker,
    background: &mut supervision::BackgroundWorkers,
    live: Option<&Live>,
) -> Option<anyhow::Error> {
    if live.is_some_and(Live::is_finished) {
        return Some(anyhow::anyhow!(
            "live reconciliation worker stopped unexpectedly"
        ));
    }
    for (role, listeners) in [("HTTP API", http), ("bridge-compatible API", bridge)] {
        for (listener, addr) in listeners {
            if let Some(error) =
                supervision::listener_failure(&mut listener.thread, &format!("{role} on {addr}"))
            {
                return Some(error);
            }
        }
    }
    for (listener, addr) in mcp {
        if let Some(error) =
            supervision::listener_failure(&mut listener.thread, &format!("MCP server on {addr}"))
        {
            return Some(error);
        }
    }
    scheduler.failure().or_else(|| background.failure())
}

/// Keep up with Tailscale Serve: watch the origin it proxies (unless
/// Tailscale is off), and set it up when `--tailscale-serve` asks.
fn follow_serve(
    args: &ServeArgs,
    tailnet: &fsonos_tailscale::TailnetStatus,
    serve: &ServeOrigin,
    stop: &Arc<AtomicBool>,
) {
    if !matches!(
        tailnet,
        fsonos_tailscale::TailnetStatus::Unavailable(fsonos_tailscale::Unavailable::Disabled)
    ) {
        let target = crate::tailscale_cmd::mappings(args)[0].target.clone();
        serve_origin::watch(target, serve.clone(), Arc::clone(stop));
    }
    if args.tailscale_serve {
        // A first HTTPS certificate can take a while: not on the main thread.
        let (serve, tailnet) = (args.clone(), tailnet.clone());
        thread::spawn(
            move || match crate::tailscale_cmd::setup_at_startup(&serve, &tailnet) {
                Ok(done) => eprintln!("fsonos serve: {done}"),
                Err(e) => eprintln!("fsonos serve: Tailscale Serve not set up: {e:#}"),
            },
        );
    }
}

/// Write daemon.json for the loopback HTTP address `http`: the CLI finds
/// this daemon by it, and the doctor judges the settings it runs with.
fn record_daemon(
    global: &GlobalArgs,
    args: &ServeArgs,
    data_dir: &Path,
    http: SocketAddr,
    cli_token: &str,
) {
    let file = crate::remote::DaemonFile {
        http,
        cli_token: cli_token.to_owned(),
        pid: std::process::id(),
        routes: global.routes.as_deref().map(crate::remote::canonical),
        serve: Some(crate::remote::ServeSettings {
            http: args.http,
            mcp_http: args.mcp_http,
            tailscale_serve: args.tailscale_serve,
            allow_unsafe_bind: args.allow_unsafe_bind,
            tailscale_off: args.tailscale == config::TailscaleMode::Off,
        }),
    };
    if let Err(e) = crate::remote::write_daemon_file(data_dir, &file) {
        tracing::warn!("the CLI will not find this daemon: {e}");
    }
}

/// The shared deadline for accepted calls to finish and announcements to put
/// the music back after cancellation. Starts when call admission closes; it
/// bounds shutdown recovery, not clip playback or an individual request.
const ANNOUNCE_DRAIN: Duration = Duration::from_secs(60);
/// Seconds a service manager should give a stopping daemon before killing
/// it: the drain, then time to cancel its event subscriptions (launchd's
/// `ExitTimeOut`, systemd's `TimeoutStopSec`; see `fsonos service`).
pub const STOP_SECS: u64 = ANNOUNCE_DRAIN.as_secs() + 30;

/// Wait for announcements and accepted call workers together, at most `wait`.
/// Both admissions must already be closed. A client disconnect does not remove
/// its worker from this count while the worker can still change the speakers.
fn drain_requests(pending: impl Fn() -> (u64, usize), wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        let (announcements, calls) = pending();
        if announcements == 0 && calls == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                announcements,
                calls,
                "stopping with accepted work still in flight; outcomes are uncertain"
            );
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Shut the HTTP API listeners down.
fn stop_http(http: &[(HttpStop, SocketAddr)]) {
    for (listener, addr) in http {
        listener.server.shutdown();
        // Wake the accept loop so it sees the shutdown. Briefly: a host may
        // not reach its own tailnet IPv6 address (Tailscale on macOS), and
        // the loop also polls for the shutdown.
        drop(std::net::TcpStream::connect_timeout(
            addr,
            Duration::from_millis(250),
        ));
    }
}

/// How long a stopping daemon waits for its MCP listeners to close.
const MCP_STOP: Duration = Duration::from_secs(5);

/// Shut the MCP server's listeners down: cancel each one's context, which
/// its accept loop checks between accepts, and wait up to [`MCP_STOP`] for
/// them to close.
fn stop_mcp(mcp: &mut [(McpStop, SocketAddr)]) {
    for (listener, _) in &*mcp {
        listener.cx.cancel_with(
            asupersync::types::CancelKind::Shutdown,
            Some("fsonos serve is stopping"),
        );
    }
    let deadline = Instant::now() + MCP_STOP;
    for (listener, addr) in mcp {
        let Some(thread) = listener.thread.take() else {
            continue;
        };
        while !thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        if !thread.is_finished() {
            tracing::warn!("the MCP server on {addr} did not stop within {MCP_STOP:?}");
        } else if thread.join().is_err() {
            tracing::warn!("the MCP server on {addr} panicked during shutdown");
        }
    }
}

/// Run the sleep timers and the stored schedules on `surface`: a tick a
/// second until `stop`, then a graceful stop.
fn start_scheduler(
    surface: &Arc<Surface>,
    stop: &Arc<AtomicBool>,
) -> anyhow::Result<supervision::SchedulerWorker> {
    take_up_sleep_timers(surface);
    supervision::SchedulerWorker::start(surface, Arc::clone(stop))
}

/// Bind every address of `plan`. Loopback and a configured address must
/// bind; a tailnet address that fails in the automatic plan (Tailscale still
/// coming up, say) is logged and skipped rather than stopping the daemon.
fn start_all<T>(
    listener: &str,
    plan: &fsonos_tailscale::BindPlan,
    mut start: impl FnMut(SocketAddr) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    let mut started = Vec::new();
    for &addr in &plan.addrs {
        match start(addr) {
            Ok(bound) => started.push(bound),
            Err(e)
                if plan.reason == fsonos_tailscale::BindReason::Tailnet
                    && !addr.ip().is_loopback() =>
            {
                tracing::warn!("{listener}: not listening on {addr}: {e:#}");
            }
            Err(e) => return Err(e),
        }
    }
    anyhow::ensure!(!started.is_empty(), "{listener}: nothing to listen on");
    Ok(started)
}

/// Say where the listeners are and how tailnet devices reach them (the
/// connect URLs and the `claude mcp add` line), after the ready line.
fn announce_tailnet(
    tailnet: &fsonos_tailscale::TailnetStatus,
    plan: &fsonos_tailscale::BindPlan,
    http: &[(HttpStop, SocketAddr)],
    mcp: &[(McpStop, SocketAddr)],
    fronted: bool,
) {
    eprintln!("fsonos serve: listening ({})", plan.note);
    // Describe each listener by its tailnet address when it has one.
    let pick = |addrs: Vec<SocketAddr>| {
        addrs
            .iter()
            .copied()
            .find(|a| fsonos_tailscale::is_tailnet_ip(a.ip()))
            .unwrap_or(addrs[0])
    };
    let listeners = [
        fsonos_tailscale::Listener {
            label: "HTTP API",
            bind: pick(http.iter().map(|(_, a)| *a).collect()),
            path: "",
            fronted,
        },
        fsonos_tailscale::Listener {
            label: "MCP server",
            bind: pick(mcp.iter().map(|(_, a)| *a).collect()),
            path: "/mcp",
            fronted,
        },
    ];
    for line in fsonos_tailscale::describe(tailnet, &listeners).lines() {
        eprintln!("fsonos serve: {line}");
    }
}

/// The names this host has on its tailnet (MagicDNS name and addresses),
/// which tailnet clients and Tailscale Serve send as the Host. Empty off a
/// tailnet.
fn tailnet_names(status: &fsonos_tailscale::TailnetStatus) -> Vec<String> {
    let Some(tailnet) = status.running() else {
        return Vec::new();
    };
    tailnet
        .magic_dns_name
        .iter()
        .cloned()
        .chain(tailnet.ipv4.iter().map(ToString::to_string))
        .chain(tailnet.ipv6.iter().map(ToString::to_string))
        .collect()
}

/// The same peer and Serve identity rules for the HTTP API and MCP. Each
/// listener retains a short WhoIs cache. Local CLI credentials belong only
/// to the HTTP API, which adds them separately in [`start_http`].
fn listener_identity(addr: SocketAddr, names: &[String], behind_serve: bool) -> Identity {
    let identity = if behind_serve {
        Identity::behind_serve(listener_client(addr))
    } else {
        Identity::fixed(listener_client(addr))
    };
    if addr.ip().is_loopback() {
        identity
    } else {
        let whois = fsonos_tailscale::WhoIs::default();
        // A process on this host reaching its tailnet address is local.
        let own = names
            .iter()
            .filter_map(|n| n.parse().ok())
            .chain([addr.ip()]);
        identity
            .with_tailnet(move |peer| whois.resolve(peer).map(|id| id.principal()))
            .with_own_addresses(own)
    }
}

/// An HTTP listener's shutdown handle and serving result. Keeping the
/// thread lets both the daemon and the automatic tailnet watcher notice
/// errors and panics after the startup channel has closed.
struct HttpStop {
    server: Arc<TcpServer>,
    thread: supervision::Serving,
}

/// Bind the HTTP API on its own thread; returns its shutdown handle and
/// bound address once it listens. Only its own Host names are admitted
/// (DNS-rebinding defense), and every route applies the browser rules for
/// the address it bound (so an ephemeral `:0` admits its own origin); a
/// loopback listener also admits what `serve` learns.
fn start_http(
    surface: &Arc<Surface>,
    addr: SocketAddr,
    names: &[String],
    behind_serve: bool,
    cli_token: &str,
    serve: &ServeOrigin,
) -> anyhow::Result<(HttpStop, SocketAddr)> {
    // Host names do not depend on the port.
    let hosts = WebPolicy::for_listener(addr, names).hosts().to_vec();
    let identity =
        listener_identity(addr, names, behind_serve).with_cli_token(cli_token.to_string());
    let (surface, names, serve) = (Arc::clone(surface), names.to_vec(), serve.clone());
    let mut config = ServerConfig::new(addr.to_string())
        .with_allowed_hosts(hosts)
        .with_max_connections(MAX_HTTP_CONNECTIONS)
        .with_request_timeout_secs(fsonos_api::surface::announce::ANNOUNCE_TIMEOUT_SECS);
    // The request parser also counts HTTP headers; the app enforces the
    // smaller body limit before deserializing a WAV upload.
    config.parse_limits.max_request_size = fsonos_api::surface::announce::MAX_ANNOUNCE_REQUEST_BYTES
        + config.parse_limits.max_headers_size;
    let server = Arc::new(TcpServer::new(config));
    let (bound_tx, bound_rx) = mpsc::channel();
    let serving = Arc::clone(&server);
    let thread = thread::Builder::new()
        .name("fsonos-http".into())
        .spawn(move || {
            let ready_tx = bound_tx.clone();
            let result = listener_runtime().and_then(|rt| {
                rt.block_on(async move {
                    let cx = asupersync::Cx::current().context("ambient Cx")?;
                    let listener = asupersync::net::TcpListener::bind(addr)
                        .await
                        .with_context(|| format!("bind the HTTP API on {addr}"))?;
                    let local = listener.local_addr().context("HTTP API address")?;
                    let mut web = WebPolicy::for_listener(local, &names);
                    if local.ip().is_loopback() {
                        web = web.with_serve_origin(&serve);
                    }
                    let app = Arc::new(fsonos_api::app(&surface, &identity, &web));
                    let _ = ready_tx.send(Ok(local));
                    // One task per connection: an idle keep-alive client or
                    // an open GET /events stream must not hold up the rest.
                    serving
                        .serve_on_app_concurrent(&cx, listener, app)
                        .await
                        .map_err(|e| anyhow::anyhow!("HTTP API: {e}"))
                })
            });
            if let Err(error) = &result {
                let _ = bound_tx.send(Err(anyhow::anyhow!("{error:#}")));
            }
            result
        })
        .context("start the HTTP API thread")?;
    let bound = match bound_rx
        .recv_timeout(Duration::from_secs(10))
        .context("the HTTP API did not start within 10 s")
        .and_then(std::convert::identity)
    {
        Ok(bound) => bound,
        Err(error) => {
            // A late start must not leave an unowned listener behind: the
            // tailnet watcher will retry this address on its next look.
            server.shutdown();
            return Err(error);
        }
    };
    Ok((
        HttpStop {
            server,
            thread: Some(thread),
        },
        bound,
    ))
}

/// The most connections the HTTP API holds open at once: an event stream or
/// a long poll keeps a thread of its own for as long as it is open, so a
/// caller opening them without end could exhaust the host otherwise.
const MAX_HTTP_CONNECTIONS: usize = 256;

/// How many threads each listener serves on. A connection whose request
/// headers have not arrived yet holds a worker (asupersync has no separate
/// header deadline), so this is also the number of half-open requests the
/// daemon tolerates: the players' own server stalls at four
/// (`scripts/wedge-probe.py`), and a caller that opens sockets without
/// finishing them must not take the API down with it.
const LISTENER_WORKERS: usize = 16;

/// The runtime a listener serves on. Its workers only move bytes: each HTTP
/// route, and each MCP tool that can take long, runs on a thread of its own
/// (`fsonos_api::off_thread`), so a long call (an announcement that plays, a
/// fade, a DJ start that asks Spotify) holds none of them.
fn listener_runtime() -> anyhow::Result<asupersync::runtime::Runtime> {
    asupersync::runtime::RuntimeBuilder::multi_thread()
        .worker_threads(LISTENER_WORKERS)
        .with_reactor(asupersync::runtime::reactor::create_reactor().context("create I/O reactor")?)
        .blocking_threads(0, 16)
        .build()
        .context("build the listener runtime")
}

/// How [`stop_mcp`] stops one MCP listener.
struct McpStop {
    /// The listener's context: its accept loop ends once this is cancelled.
    cx: asupersync::Cx,
    /// The listener's thread, finished once the listener has closed.
    thread: supervision::Serving,
}

/// Bind the MCP server (streamable HTTP) on its own thread; returns the bound
/// address once it listens, and how to stop it. Like the HTTP API, it admits
/// only its own Host names (DNS-rebinding defense).
fn start_mcp(
    addr: SocketAddr,
    names: &[String],
    behind_serve: bool,
) -> anyhow::Result<(McpStop, SocketAddr)> {
    let hosts = WebPolicy::for_listener(addr, names).hosts().to_vec();
    let identity = listener_identity(addr, names, behind_serve);
    // A rendezvous hands ownership to the waiting caller. If startup times
    // out, a late bind cannot leave an unowned server holding the port.
    let (bound_tx, bound_rx) = mpsc::sync_channel(0);
    let thread = thread::Builder::new()
        .name("fsonos-mcp".into())
        .spawn(move || {
            let ready_tx = bound_tx.clone();
            let result = listener_runtime().and_then(|rt| {
                rt.block_on(async move {
                    let cx = asupersync::Cx::current().context("ambient Cx")?;
                    let bound = fsonos_mcp::server_answering_as(hosts, move |peer, headers| {
                        identity.of_http_parts(peer, headers)
                    })
                    .bind_http(&cx, addr.to_string())
                    .await
                    .map_err(|e| anyhow::anyhow!("bind the MCP server on {addr}: {e}"))?;
                    let local = bound
                        .local_addr()
                        .map_err(|e| anyhow::anyhow!("MCP address: {e}"))?;
                    if ready_tx.send(Ok((local, cx.clone()))).is_err() {
                        return Ok(());
                    }
                    bound
                        .serve(&cx)
                        .await
                        .map(drop)
                        .map_err(|e| anyhow::anyhow!("MCP server: {e}"))
                })
            });
            if let Err(error) = &result {
                let _ = bound_tx.send(Err(anyhow::anyhow!("{error:#}")));
            }
            result
        })
        .context("start the MCP thread")?;
    let (local, cx) = bound_rx
        .recv_timeout(Duration::from_secs(10))
        .context("the MCP server did not start within 10 s")??;
    Ok((
        McpStop {
            cx,
            thread: Some(thread),
        },
        local,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// launchd sends SIGKILL `ExitTimeOut` seconds after SIGTERM. The job
    /// template must leave the announcement drain, and the unsubscribes after
    /// it, time to finish, or a restart cuts an announcement off before it
    /// puts the music back.
    #[test]
    fn the_launchd_job_waits_out_a_stopping_daemon() {
        let plist = include_str!("../../../docs/launchd/io.github.dicklesworthstone.fsonos.plist");
        let secs: u64 = plist
            .split("<key>ExitTimeOut</key>")
            .nth(1)
            .and_then(|rest| rest.split("<integer>").nth(1))
            .and_then(|rest| rest.split("</integer>").next())
            .and_then(|n| n.trim().parse().ok())
            .expect("the template sets ExitTimeOut");
        assert!(
            secs >= ANNOUNCE_DRAIN.as_secs() + 20,
            "ExitTimeOut {secs} s leaves no room after the {} s drain",
            ANNOUNCE_DRAIN.as_secs()
        );
    }

    #[test]
    fn a_stopping_daemon_drains_announcements_and_calls_with_one_deadline() {
        // Two in flight, done one after the other.
        let checks = AtomicU64::new(0);
        let finishing = || 2u64.saturating_sub(checks.fetch_add(1, Ordering::SeqCst));
        assert!(drain_requests(|| (finishing(), 0), Duration::from_secs(5)));
        assert_eq!(checks.load(Ordering::SeqCst), 3);
        // Either kind of unfinished work keeps the drain open, but neither
        // can extend its one overall deadline.
        for pending in [(1, 0), (0, 1), (1, 1)] {
            let started = Instant::now();
            assert!(!drain_requests(|| pending, Duration::from_millis(100)));
            assert!(started.elapsed() >= Duration::from_millis(100));
        }
        let checks = AtomicU64::new(0);
        assert!(drain_requests(
            || match checks.fetch_add(1, Ordering::SeqCst) {
                0 => (1, 1),
                1 => (0, 1),
                _ => (0, 0),
            },
            Duration::from_secs(5),
        ));
        assert_eq!(checks.load(Ordering::SeqCst), 3);
        // Nothing in flight: no wait.
        assert!(drain_requests(|| (0, 0), Duration::ZERO));
        assert!(!drain_requests(|| (0, 1), Duration::ZERO));
    }

    #[test]
    fn loopback_listeners_serve_local_callers() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(listener_client(at("127.0.0.1:8099")), Client::LoopbackHttp);
        assert_eq!(listener_client(at("[::1]:8099")), Client::LoopbackHttp);
        assert_eq!(listener_client(at("100.70.1.2:8099")), Client::Unknown);
    }

    #[test]
    fn both_control_surfaces_share_serve_and_own_address_identity() {
        let sent = vec![("Tailscale-User-Login".into(), "ada@example.com".into())];
        for bind in ["127.0.0.1:8099", "[::1]:8099"] {
            let addr = bind.parse().unwrap();
            assert_eq!(
                listener_identity(addr, &[], false).of_http_parts(addr, &sent),
                Client::LoopbackHttp
            );
            assert_eq!(
                listener_identity(addr, &[], true).of_http_parts(addr, &sent),
                Client::Tailnet("ada@example.com".into())
            );
        }
        let names = vec![
            "controller.example.ts.net".into(),
            "100.64.0.5".into(),
            "fd7a:115c:a1e0::5".into(),
        ];
        for bind in ["100.64.0.5:8099", "[fd7a:115c:a1e0::5]:8099"] {
            let identity = listener_identity(bind.parse().unwrap(), &names, true);
            for peer in ["100.64.0.5:40000", "[fd7a:115c:a1e0::5]:40000"] {
                assert_eq!(
                    identity.of_http_parts(peer.parse().unwrap(), &sent),
                    Client::LoopbackHttp,
                    "local traffic to the host's own tailnet address stays local"
                );
            }
        }
    }

    #[test]
    fn multiple_mcp_listeners_bind_and_stop_independently() {
        let first = start_mcp("127.0.0.1:0".parse().unwrap(), &[], false)
            .expect("the first MCP listener binds");
        let second = start_mcp("127.0.0.1:0".parse().unwrap(), &[], true)
            .expect("a second listener does not reinstall the shared backend");
        assert_ne!(first.1, second.1);
        let addresses = [first.1, second.1];
        stop_mcp(&mut [first, second]);
        for addr in addresses {
            std::net::TcpListener::bind(addr).expect("the stopped MCP listener releases its port");
        }
    }
}
