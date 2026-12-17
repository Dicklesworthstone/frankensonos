//! Keeping the DJ's library fresh: a refresh reads the owner's Spotify
//! library, taste signals and artist genres into the library cache
//! (fsonos-spotify's `sync_library`), the way `fsonos setup` first did.
//!
//! `fsonos serve` refreshes when it starts, if its last refresh is more
//! than a day old (or it never made one, as after an upgrade whose cache
//! lacks the newer columns), and checks again every [`CHECK`]: a day after
//! a success, or at the next check after a failure (a rate limit resumes
//! where it stopped). Signed out, it waits quietly; `fsonos doctor` says so.
//! Those days and checks run on the daemon's clock, the one its schedules
//! use (a test moves it with serve's `--clock-file`).
//! `fsonos dj sync` (`POST /dj/sync`, the `dj_sync` tool) asks for one now;
//! `fsonos dj sync --status` (`GET /dj/sync`, `dj_sync_status`) only says
//! where they stand.
//!
//! A refresh opens its own connection to the store, so the DJ and the
//! other surfaces never wait on its Spotify reads, and the DJ rebuilds its
//! pool at its next pick once a refresh has landed. The last success is
//! kept in [`STAMP`] in the data directory. Unfinished playlist snapshots get
//! separate bounded continuation passes at the next check, with persistent
//! progress backoff and server cooldowns. They never reread saved albums/likes
//! or postpone the next daily full refresh. Completed intake schedules one full
//! refresh to reconcile removed playlist music with the current taste signals.
//! Missing whole-work album lists have their own bounded passes and durable
//! page progress. They refresh the DJ pool without rereading personal music
//! or changing the full-sync timestamp. Artist genres also continue separately,
//! using persisted artist identities and a rotating bounded read budget.
//! Followed-artist directories have a fourth bounded reader. It retains cursor
//! evidence privately and schedules a full reconciliation only after membership
//! is verified, preserving the last full-refresh timestamp in the meantime.

use asupersync::Cx;
use asupersync::http::Client;
use clap::Args;
use fsonos_api::surface::dj_sync::{LibrarySyncDto, SyncedDto};
use fsonos_api::{ErrorCode, Failure};
use fsonos_core::clock::{Clock, SystemClock};
use fsonos_core::store::{SqliteStore, StoreError};
use fsonos_spotify::SpotifyError;
use fsonos_spotify::cache::{
    AlbumContinuation, LibrarySyncDetailed, SavedLibraryProgress, continue_albums,
    continue_artist_samples, continue_followed_artists, continue_genres,
    continue_playlists_with_albums, sync_library_attempt_with_albums,
};
use fsonos_spotify::client::{SpotifyConfig, TokenCache};
use fsonos_spotify::session::Session;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::config::{GlobalArgs, ServeArgs};
use crate::remote::Daemon;

pub(super) mod authorization;
mod continuation;
use continuation::Pass;

/// The last successful refresh, in the data directory.
pub const STAMP: &str = "library-sync.json";

/// One writer per data directory, including direct commands beside a daemon.
const REFRESH_LOCK: &str = "library-sync.lock";

/// How old the last refresh may get before the daemon refreshes again.
pub const MAX_AGE: Duration = Duration::from_hours(24);

/// How often the daemon checks whether a refresh is due.
pub const CHECK: Duration = Duration::from_mins(15);

/// Room for the Spotify client's and the store's futures.
const STACK: usize = 8 * 1024 * 1024;

/// The library refresh for one data directory; see the module docs.
pub struct LibrarySync {
    settings: crate::spotify_app::Settings,
    data_dir: PathBuf,
    state: Mutex<Running>,
    /// One persistent store connection owned by the refresh worker: reopening
    /// `fsonos.db` on each pass while the daemon holds the same file makes
    /// fsqlite defer redundant descriptor closes until process exit.
    store: Arc<StoreSlot>,
    /// A refresh landed since the DJ last rebuilt its pool.
    fresh: AtomicBool,
    /// When a refresh happens and is due (the system clock by default).
    clock: Box<dyn Clock>,
}

struct CachedStore {
    store: SqliteStore,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

impl CachedStore {
    fn open(path: &Path) -> Result<Self, StoreError> {
        let store = SqliteStore::open(path)?;
        Ok(Self {
            store,
            #[cfg(unix)]
            identity: file_identity(path),
        })
    }

    fn matches_path(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            self.identity.is_some() && self.identity == file_identity(path)
        }
        #[cfg(not(unix))]
        {
            path.exists()
        }
    }
}

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[derive(Default)]
pub(super) struct StoreSlot {
    cached: Mutex<Option<CachedStore>>,
    #[cfg(test)]
    opens: std::sync::atomic::AtomicUsize,
}

pub(super) struct StoreLease {
    slot: Arc<StoreSlot>,
    cached: Option<CachedStore>,
}

impl StoreLease {
    pub(super) fn checkout(slot: Arc<StoreSlot>, path: &Path) -> Result<Self, StoreError> {
        let existing = slot
            .cached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let cached = match existing {
            Some(cached) if cached.matches_path(path) => cached,
            _ => {
                let opened = CachedStore::open(path)?;
                #[cfg(test)]
                slot.opens.fetch_add(1, Ordering::Relaxed);
                opened
            }
        };
        Ok(Self {
            slot,
            cached: Some(cached),
        })
    }

    pub(super) fn store(&self) -> &SqliteStore {
        &self.cached.as_ref().expect("checked out store").store
    }

    pub(super) fn store_mut(&mut self) -> &mut SqliteStore {
        &mut self.cached.as_mut().expect("checked out store").store
    }
}

impl Drop for StoreLease {
    fn drop(&mut self) {
        if let Some(cached) = self.cached.take() {
            let mut guard = self
                .slot
                .cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(cached);
            }
        }
    }
}

#[derive(Clone, Default)]
struct Running {
    running: bool,
    genres: bool,
    followed: bool,
    artists: bool,
    intake: bool,
    recent: bool,
    error: Option<String>,
}

struct ReadResult {
    result: Result<LibrarySyncDetailed, SpotifyError>,
    retry_after: u64,
    progress: Option<SavedLibraryProgress>,
    progress_observed: bool,
}

impl LibrarySync {
    /// A refresh through the Spotify app `config`, with the token cache and
    /// the store in `data_dir`; `None` when the config cannot work (the
    /// reason is logged).
    #[must_use]
    pub fn new(config: SpotifyConfig, data_dir: PathBuf) -> Option<Self> {
        if let Err(e) = config.validate() {
            tracing::warn!("Spotify library refresh off: {e}");
            return None;
        }
        Some(Self::with_settings(config.into(), data_dir))
    }

    fn with_settings(settings: crate::spotify_app::Settings, data_dir: PathBuf) -> Self {
        Self {
            settings,
            data_dir,
            state: Mutex::new(Running::default()),
            store: Arc::new(StoreSlot::default()),
            fresh: AtomicBool::new(false),
            clock: Box::new(SystemClock),
        }
    }

    pub(super) fn checkout_store(&self) -> Result<StoreLease, StoreError> {
        StoreLease::checkout(
            Arc::clone(&self.store),
            &self.data_dir.join(crate::daemon::DB_FILE),
        )
    }

    #[cfg(test)]
    pub(super) fn store_opens(&self) -> usize {
        self.store.opens.load(Ordering::Relaxed)
    }

    /// The same refresh on `clock`.
    #[must_use]
    pub fn with_clock(self, clock: Box<dyn Clock>) -> Self {
        Self { clock, ..self }
    }

    /// Now on its clock, in Unix seconds.
    #[must_use]
    pub fn now(&self) -> i64 {
        self.clock.now().timestamp()
    }

    /// Seconds on its clock's count that never steps back (see
    /// [`Clock::elapsed_secs`]): the host's monotonic time, or a test's.
    fn elapsed_secs(&self) -> i64 {
        self.clock.elapsed_secs()
    }

    /// The daemon's worker exists before setup. Each new read resolves the
    /// current saved app, while explicit startup settings retain precedence.
    #[must_use]
    pub fn for_serve(serve: &ServeArgs, data_dir: &Path, clock: Box<dyn Clock>) -> Arc<Self> {
        let settings = crate::spotify_app::Settings {
            client_id: serve.spotify_client_id.clone(),
            redirect_uri: serve.spotify_redirect_uri.clone(),
        };
        Arc::new(Self::with_settings(settings, data_dir.to_owned()).with_clock(clock))
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Running> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where it stands.
    #[must_use]
    pub fn status(&self) -> LibrarySyncDto {
        let state = self.running().clone();
        continuation::status(&self.data_dir, &state, self.now())
    }

    /// Claim the one refresh slot. Admission happens before a worker is
    /// spawned, so concurrent callers cannot both schedule work.
    fn claim(&self) -> bool {
        let mut state = self.running();
        if state.running {
            return false;
        }
        state.running = true;
        state.genres = false;
        state.followed = false;
        state.artists = false;
        state.intake = true;
        state.error = None;
        true
    }

    /// Hold through selection, network reads and checkpoint publication. A
    /// process-local slot cannot exclude a direct CLI refresh or another
    /// LibrarySync instance using the same data directory.
    fn try_claim_directory(&self) -> Result<Option<std::fs::File>, Failure> {
        let acquire = || -> std::io::Result<Option<std::fs::File>> {
            std::fs::create_dir_all(&self.data_dir)?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(self.data_dir.join(REFRESH_LOCK))?;
            match file.try_lock() {
                Ok(()) => Ok(Some(file)),
                Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                Err(std::fs::TryLockError::Error(error)) => Err(error),
            }
        };
        acquire().map_err(|error| {
            Failure::new(
                ErrorCode::Internal,
                format!("lock the Spotify library refresh: {error}"),
            )
        })
    }

    /// Start a refresh on a thread of its own, unless one is running;
    /// where it stands.
    pub fn start(self: &Arc<Self>) -> Result<LibrarySyncDto, Failure> {
        self.settings.resolve(&self.data_dir)?;
        if !self.signed_in() {
            return Err(signed_out());
        }
        if !self.claim() {
            return Ok(self.status());
        }
        let sync = Arc::clone(self);
        if let Err(e) = thread::Builder::new()
            .name("fsonos-library-sync".into())
            .stack_size(STACK)
            .spawn(move || {
                if let Err(f) = sync.run_claimed() {
                    tracing::warn!("library refresh: {}", f.detail);
                }
            })
        {
            let failure = Failure::new(ErrorCode::Internal, format!("start the refresh: {e}"));
            let mut state = self.running();
            state.running = false;
            state.intake = false;
            state.error = Some(failure.detail.clone());
            return Err(failure);
        }
        Ok(self.status())
    }

    /// Read one bounded pass on this thread (which must not be in a runtime).
    /// A retained, unfinished read returns pending status; only a published
    /// full result advances `last`. A concurrent caller is told to wait.
    pub fn run(&self) -> Result<LibrarySyncDto, Failure> {
        if !self.claim() {
            return Err(
                Failure::new(ErrorCode::NotReady, "a library refresh is already running")
                    .with_hint("fsonos dj sync (GET /dj/sync) shows when it is done."),
            );
        }
        self.run_claimed()
    }

    /// Perform a full refresh whose slot was already claimed.
    fn run_claimed(&self) -> Result<LibrarySyncDto, Failure> {
        self.run_pass(Pass::Full)
    }

    /// Read Spotify into a store of its own. Keep the session's server
    /// cooldown even when the read fails before producing a library result.
    fn read(
        &self,
        pass: Pass,
        previous_albums: Option<AlbumContinuation>,
        authorization: Option<String>,
    ) -> Result<ReadResult, Failure> {
        let config = self.settings.resolve(&self.data_dir)?;
        let dir = self.data_dir.clone();
        let store_slot = Arc::clone(&self.store);
        thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let runtime = crate::runtime().map_err(|e| SpotifyError::Http(format!("{e:#}")))?;
                runtime.block_on(async move {
                    let cx = Cx::current()
                        .ok_or_else(|| SpotifyError::Http("no async context".to_owned()))?;
                    let mut session = Session::open(
                        config,
                        TokenCache::in_data_dir(&dir),
                        Client::default_for_runtime(&cx),
                    )?;
                    if !session.is_authorized() {
                        return Err(SpotifyError::Auth("not signed in to Spotify".into()));
                    }
                    if session.authorization_id() != authorization.as_deref() {
                        return Err(SpotifyError::Auth(
                            "Spotify sign-in changed before the library read; retry the refresh"
                                .into(),
                        ));
                    }
                    let mut lease =
                        StoreLease::checkout(store_slot, &dir.join(crate::daemon::DB_FILE))?;
                    let store = lease.store_mut();
                    let mut progress = None;
                    let mut progress_observed = false;
                    let result = match pass {
                        Pass::Full => {
                            let attempt = sync_library_attempt_with_albums(
                                &mut session,
                                &cx,
                                store,
                                previous_albums.as_ref(),
                            )
                            .await;
                            progress = attempt.progress;
                            progress_observed = attempt.progress_observed;
                            attempt.result
                        }
                        Pass::Playlists(owner) => {
                            continue_playlists_with_albums(
                                &mut session,
                                &cx,
                                store,
                                &owner,
                                previous_albums.as_ref(),
                            )
                            .await
                        }
                        Pass::Albums(previous) => {
                            continue_albums(&mut session, &cx, store, previous.as_ref()).await
                        }
                        Pass::Genres(previous) => {
                            continue_genres(&mut session, &cx, store, previous.as_ref()).await
                        }
                        Pass::Followed(owner) => {
                            continue_followed_artists(&mut session, &cx, store, &owner).await
                        }
                        Pass::Artists(previous) => {
                            continue_artist_samples(&mut session, &cx, store, previous.as_ref())
                                .await
                        }
                    };
                    Ok(ReadResult {
                        result,
                        retry_after: session.retry_after_secs(),
                        progress,
                        progress_observed,
                    })
                })
            })
            .map_err(|e| Failure::new(ErrorCode::Internal, format!("start the refresh: {e}")))?
            .join()
            .map_err(|_| Failure::new(ErrorCode::Internal, "the library refresh panicked"))?
            .map_err(failure)
    }

    /// Whether a Spotify sign-in is cached (no network).
    #[must_use]
    pub fn signed_in(&self) -> bool {
        self.settings.resolve(&self.data_dir).is_ok()
            && TokenCache::in_data_dir(&self.data_dir)
                .load()
                .is_ok_and(|token| token.is_some())
    }

    /// The last successful refresh, from [`STAMP`].
    #[must_use]
    pub fn last(&self) -> Option<SyncedDto> {
        last_synced(&self.data_dir)
    }

    /// Whether a full refresh is due at `now` (Unix seconds): never made,
    /// older than [`MAX_AGE`], or needed to reconcile changed ownership or
    /// playlist intake. Old stamps with pending genres get one full refresh
    /// to persist artist identities; thereafter genres have their own passes.
    #[must_use]
    pub fn due(&self, now: i64) -> bool {
        let checkpoint = continuation::load(&self.data_dir);
        if checkpoint
            .as_ref()
            .is_some_and(|saved| now < saved.not_before)
        {
            return false;
        }
        if self
            .authorization_id()
            .ok()
            .flatten()
            .is_some_and(|current| {
                checkpoint
                    .as_ref()
                    .and_then(|saved| saved.authorization_id.as_ref())
                    != Some(&current)
            })
        {
            return true;
        }
        if let Some(saved) = &checkpoint
            && (saved.requires_refresh || saved.reconcile)
        {
            return now >= saved.retry_at;
        }
        let max = i64::try_from(MAX_AGE.as_secs()).unwrap_or(i64::MAX);
        let check = i64::try_from(CHECK.as_secs()).unwrap_or(i64::MAX);
        let legacy_genres = checkpoint.as_ref().is_none_or(|saved| !saved.has_genres());
        self.last().is_none_or(|last| {
            let age = now.saturating_sub(last.at);
            let shift = u32::try_from(last.genre_stalled.min(16)).unwrap_or(16);
            let retry = if last.genre_stalled == 0 {
                0
            } else {
                check.saturating_mul(1_i64 << shift).min(max)
            };
            age >= max || (legacy_genres && last.genre_artists_pending > 0 && age >= retry)
        })
    }

    /// Whether a refresh landed since the last call (the DJ then rebuilds
    /// its pool).
    pub fn take_fresh(&self) -> bool {
        self.fresh.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(super) fn mark_fresh_for_test(&self) {
        self.fresh.store(true, Ordering::Release);
    }
}

/// The daemon's schedule: refresh when due and signed in, checking again
/// [`CHECK`] after each check ends, timed on `sync`'s clock (looked at every
/// half second; a wall-clock step does not move it), on a thread of its own
/// until `stop`. Nothing without `sync`. The daemon owns the returned handle
/// so a terminal worker failure cannot silently disable future refreshes.
pub fn watch(
    sync: Option<Arc<LibrarySync>>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<Option<thread::JoinHandle<()>>> {
    let Some(sync) = sync else {
        return Ok(None);
    };
    let every = i64::try_from(CHECK.as_secs()).unwrap_or(i64::MAX);
    thread::Builder::new()
        .name("fsonos-library-watch".into())
        .stack_size(STACK)
        .spawn(move || {
            let mut next = i64::MIN;
            let mut authorization = None;
            while !stop.load(Ordering::Acquire) {
                let current = sync
                    .settings
                    .resolve(&sync.data_dir)
                    .ok()
                    .and_then(|_| sync.authorization_id().ok().flatten());
                // A new sign-in wakes an already authorized daemon too.
                // Ordinary token refreshes preserve this opaque receipt.
                if current.is_some() && current != authorization {
                    next = i64::MIN;
                }
                authorization = current;
                if sync.elapsed_secs() >= next {
                    let checked = match authorization.as_ref().map(|_| sync.background()) {
                        Some(continuation::Background::Busy) => false,
                        Some(continuation::Background::Finished(result)) => {
                            match *result {
                                Ok(status) => eprintln!("fsonos serve: {}", status.done),
                                Err(f) => tracing::warn!("library refresh: {}", f.detail),
                            }
                            true
                        }
                        Some(continuation::Background::Idle) | None => true,
                    };
                    // Contention cannot consume a new sign-in's wake. The
                    // next half-second tick only retries worker admission.
                    if checked {
                        next = sync.elapsed_secs().saturating_add(every);
                    }
                }
                thread::sleep(Duration::from_millis(500));
            }
        })
        .map(Some)
}

/// How many refreshes in a row, `now` included, left at least as many artist
/// genres pending as the one before (`previous`).
fn stalled(previous: Option<&SyncedDto>, now: &SyncedDto) -> usize {
    match previous {
        Some(before)
            if now.genre_artists_pending > 0
                && now.genre_artists_pending >= before.genre_artists_pending =>
        {
            before.genre_stalled.saturating_add(1)
        }
        _ => 0,
    }
}

/// The last successful refresh `data_dir`'s [`STAMP`] holds.
fn last_synced(data_dir: &Path) -> Option<SyncedDto> {
    let text = std::fs::read_to_string(data_dir.join(STAMP)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
fn write_stamp(data_dir: &Path, synced: &SyncedDto) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(synced).map_err(std::io::Error::other)?;
    let tmp = data_dir.join(format!("{STAMP}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, data_dir.join(STAMP))
}

fn signed_out() -> Failure {
    Failure::new(
        ErrorCode::SpotifyAuthRequired,
        "the daemon is not signed in to Spotify",
    )
    .with_hint("Sign in once with fsonos setup; the daemon then refreshes the library daily.")
}

/// A refresh failure, coded: signed out is the owner's to fix; a rate limit
/// or an outage passes, and the next check resumes.
fn failure(err: SpotifyError) -> Failure {
    match err {
        SpotifyError::LibraryPending { pages, tracks } => Failure::new(
            ErrorCode::NotReady,
            format!(
                "the saved-library read retained {pages} page(s) and {tracks} track(s); \
                 the public library is unchanged and the next refresh continues the read"
            ),
        ),
        SpotifyError::Auth(_) => signed_out(),
        SpotifyError::Api { status: 429, .. } => Failure::new(
            ErrorCode::Internal,
            "Spotify is rate-limiting the library read; the next refresh resumes",
        ),
        other => Failure::new(ErrorCode::Internal, format!("the library refresh: {other}")),
    }
}

/// `fsonos dj sync`.
#[derive(Args, Debug, Clone)]
pub struct SyncArgs {
    /// Only say where the library refresh stands (when the last one finished
    /// and what it found, whether one runs now); start none.
    #[arg(long, conflicts_with = "no_wait")]
    pub status: bool,
    /// Return once the refresh has started, rather than when it is done.
    #[arg(long)]
    pub no_wait: bool,
    /// Without a daemon: the Spotify app client id to refresh with.
    #[arg(long, env = "FSONOS_SPOTIFY_CLIENT_ID")]
    pub spotify_client_id: Option<String>,
    /// Without a daemon: the redirect URI registered with that app.
    #[arg(
        long,
        env = "FSONOS_SPOTIFY_REDIRECT_URI",
        default_value = "http://127.0.0.1:8099/auth/spotify/callback"
    )]
    pub spotify_redirect_uri: String,
}

/// How often `fsonos dj sync` asks the daemon whether it is done.
const POLL: Duration = Duration::from_secs(2);

/// `fsonos dj sync`: through the daemon when one answers (it refreshes in
/// the background; this waits unless `--no-wait`), else right here.
pub fn run(global: &GlobalArgs, args: &SyncArgs) -> anyhow::Result<()> {
    if args.status {
        let state: LibrarySyncDto = match Daemon::find(global, global.daemon)? {
            Some(daemon) => daemon.get("/dj/sync")?,
            // Without a daemon nothing refreshes in the background.
            None => {
                let dir = crate::daemon::data_dir(global)?;
                continuation::status(&dir, &Running::default(), SystemClock.now().timestamp())
            }
        };
        return crate::emit(global.json, &state, |s| format!("{}\n", s.done));
    }
    if let Some(daemon) = Daemon::find(global, global.daemon)? {
        let mut state: LibrarySyncDto = daemon.post("/dj/sync", &serde_json::json!({}))?;
        while state.running && !args.no_wait {
            thread::sleep(POLL);
            state = daemon.get("/dj/sync")?;
        }
        if let Some(error) = state.error.clone().filter(|_| !args.no_wait) {
            return Err(Failure::new(ErrorCode::Internal, error).into());
        }
        return crate::emit(global.json, &state, |s| format!("{}\n", s.done));
    }
    let data_dir = crate::daemon::data_dir(global)?;
    let Some(client_id) =
        crate::spotify_app::client_id(args.spotify_client_id.as_deref(), &data_dir)
    else {
        return Err(Failure::invalid(
            "no daemon answers, and no Spotify app client id is set (FSONOS_SPOTIFY_CLIENT_ID)",
        )
        .with_hint(
            "Run it with fsonos serve up (it refreshes daily on its own), or save the app \
                 with fsonos setup, or set FSONOS_SPOTIFY_CLIENT_ID.",
        )
        .into());
    };
    let config = SpotifyConfig {
        client_id,
        redirect_uri: args.spotify_redirect_uri.clone(),
    };
    let sync = LibrarySync::new(config, data_dir)
        .ok_or_else(|| Failure::invalid("the Spotify app client id is not a valid id"))?;
    if !sync.signed_in() {
        return Err(signed_out().into());
    }
    let state = sync.run()?;
    crate::emit(global.json, &state, |s| format!("{}\n", s.done))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(name: &str) -> LibrarySync {
        let dir = std::env::temp_dir().join(format!(
            "fsonos-library-sync-{}-{name}-{}",
            std::process::id(),
            SystemClock.now().timestamp()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        LibrarySync::new(
            SpotifyConfig {
                client_id: "0123456789abcdef0123456789abcdef".into(),
                redirect_uri: "http://127.0.0.1:8099/auth/spotify/callback".into(),
            },
            dir,
        )
        .expect("a valid config")
    }

    fn synced(at: i64) -> SyncedDto {
        SyncedDto {
            at,
            tracks: 3,
            candidates: 2,
            classical: 1,
            retired: 0,
            genre_artists_pending: 0,
            genre_stalled: 0,
            notes: Vec::new(),
        }
    }

    #[test]
    fn due_when_never_made_or_a_day_old() {
        let sync = sync("due");
        let day = i64::try_from(MAX_AGE.as_secs()).unwrap();
        assert!(sync.due(1_000_000), "never refreshed");
        write_stamp(&sync.data_dir, &synced(1_000_000)).unwrap();
        assert_eq!(sync.last(), Some(synced(1_000_000)));
        assert!(!sync.due(1_000_000 + day - 1));
        assert!(sync.due(1_000_000 + day));

        let mut pending = synced(1_000_000 + day);
        pending.genre_artists_pending = 3;
        write_stamp(&sync.data_dir, &pending).unwrap();
        assert!(
            sync.due(1_000_001 + day),
            "unfinished genre enrichment retries at the next daemon check"
        );
        // Refreshes that keep leaving the same artists pending back off:
        // the wait doubles each time, up to a day (sp4f.14).
        let check = i64::try_from(CHECK.as_secs()).unwrap();
        let at = 1_000_000 + day;
        pending.genre_stalled = 1;
        write_stamp(&sync.data_dir, &pending).unwrap();
        assert!(!sync.due(at + 1));
        assert!(!sync.due(at + 2 * check - 1));
        assert!(sync.due(at + 2 * check));
        pending.genre_stalled = 2;
        write_stamp(&sync.data_dir, &pending).unwrap();
        assert!(!sync.due(at + 4 * check - 1));
        assert!(sync.due(at + 4 * check));
        pending.genre_stalled = 40;
        write_stamp(&sync.data_dir, &pending).unwrap();
        assert!(!sync.due(at + day - 1));
        assert!(sync.due(at + day));
        assert_eq!(stalled(Some(&pending), &pending), 41);
        let mut progressed = pending.clone();
        progressed.genre_artists_pending = 2;
        assert_eq!(stalled(Some(&pending), &progressed), 0);

        std::fs::write(
            sync.data_dir.join(STAMP),
            r#"{"at":1000000,"tracks":3,"candidates":2,"classical":1,"retired":0}"#,
        )
        .unwrap();
        assert!(!sync.due(1_000_000 + day - 1));

        // A stamp that cannot be read is a refresh never made.
        std::fs::write(sync.data_dir.join(STAMP), "not json").unwrap();
        assert!(sync.due(1_000_000));
    }

    #[test]
    fn signed_out_refreshes_nothing() {
        let sync = Arc::new(sync("signed-out"));
        assert!(!sync.signed_in());
        let refused = sync.start().unwrap_err();
        assert_eq!(refused.code, ErrorCode::SpotifyAuthRequired);
        // Run directly, the sign-in check fails before any request.
        let failed = sync.run().unwrap_err();
        assert_eq!(
            failed.code,
            ErrorCode::SpotifyAuthRequired,
            "{}",
            failed.detail
        );
        let status = sync.status();
        assert!(!status.running);
        assert!(status.done.contains("failed"), "{}", status.done);
        assert!(!sync.take_fresh(), "nothing landed");
        assert_eq!(sync.last(), None);
    }

    #[test]
    fn only_one_concurrent_caller_claims_the_refresh_slot() {
        let sync = Arc::new(sync("claim"));
        let start = Arc::new(std::sync::Barrier::new(16));
        // All 16 must be running before any is joined: the barrier waits
        // for every one of them.
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let sync = Arc::clone(&sync);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    usize::from(sync.claim())
                })
            })
            .collect();
        let claimed: usize = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum();
        assert_eq!(claimed, 1);
        assert!(sync.running().running);
    }

    #[test]
    fn a_bad_client_id_turns_the_refresh_off() {
        let config = SpotifyConfig {
            client_id: "not an id!".into(),
            redirect_uri: "http://127.0.0.1:8099/auth/spotify/callback".into(),
        };
        assert!(LibrarySync::new(config, std::env::temp_dir()).is_none());
    }

    /// A DJ with no Spotify app has no library to refresh, and says how
    /// to give it one.
    #[test]
    fn without_an_app_the_dj_cannot_refresh() {
        use fsonos_api::dj::DjEngine;
        let dj = crate::dj::SpotifyDj::new(None);
        for answer in [dj.sync_library(), dj.library_sync()] {
            let f = answer.unwrap_err();
            assert_eq!(f.code, ErrorCode::NotImplemented, "{}", f.detail);
            assert!(f.hint.contains("FSONOS_SPOTIFY_CLIENT_ID"), "{}", f.hint);
        }
    }

    #[test]
    fn a_rate_limit_is_said_plainly() {
        let f = failure(SpotifyError::Api {
            status: 429,
            body: String::new(),
        });
        assert!(f.detail.contains("rate-limiting"), "{}", f.detail);
        assert_eq!(
            failure(SpotifyError::Auth("expired".into())).code,
            ErrorCode::SpotifyAuthRequired
        );
    }
    #[test]
    fn the_existing_daemon_worker_activates_after_setup_saves_an_app_and_grant() {
        let dir = tempfile::tempdir().unwrap();
        let mut serve = ServeArgs::from_env().unwrap();
        serve.spotify_client_id = None;
        serve.spotify_redirect_uri = crate::config::SPOTIFY_REDIRECT_URI.into();
        let sync = LibrarySync::for_serve(&serve, dir.path(), Box::new(SystemClock));
        assert!(!sync.signed_in());
        assert!(sync.settings.resolve(dir.path()).is_err());

        crate::spotify_app::save(dir.path(), "0123456789abcdef0123456789abcdef").unwrap();
        TokenCache::in_data_dir(dir.path())
            .store(&fsonos_spotify::client::CachedToken {
                access_token: "fixture-access".into(),
                refresh_token: "fixture-refresh".into(),
                expires_at: i64::MAX,
                scope: fsonos_spotify::client::SCOPE.into(),
            })
            .unwrap();
        assert!(sync.signed_in());
        assert_eq!(
            sync.settings.resolve(dir.path()).unwrap().client_id,
            "0123456789abcdef0123456789abcdef"
        );
    }
}
