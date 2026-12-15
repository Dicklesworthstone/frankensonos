//! The owner's taste beyond the saved library.
//!
//! With the read-only taste scopes granted ([`TASTE_SCOPES`]), a sync also
//! reads the artists the owner follows, their own playlists, their top
//! artists and tracks, and what they played recently. Tracks from their
//! playlists, top tracks and recent plays join the DJ's pool (as
//! [`Origin::Taste`] unless saved as well), and every signal weighs the
//! tracks it names: a top track most, then a followed or top artist's
//! tracks, then their playlists' and recent plays' (`taste_pm`, the
//! `Factor::Taste` of a pick). These are the account's own signals, the
//! weakest rung of the DJ's precedence: learned feedback, the owner's
//! preferences and steering all outrank them (see `crate::prefs`). Followed
//! and top artists come with their genres, which go to the artist genre cache
//! (`crate::genres`). The playlists in the owner's list (their own and the
//! ones they follow) are kept by name, so a search can play one. What they
//! played lately, on any device, is kept with when ([`Taste::heard`]): the
//! DJ counts it as heard, so it doesn't come straight back. A followed or
//! top artist the owner never saved anything by brings a few tracks into
//! the pool (as taste tracks), so following an artist is enough for the DJ
//! to play them. Apps without the top-tracks endpoint, and artists whose ranking
//! contains no usable tracks, use a bounded sample from that artist's albums
//! and singles instead.
//!
//! A grant without the taste scopes reads none of this and fails nothing:
//! the DJ's taste is the library alone, and [`TasteRead::missing_scopes`]
//! says what a new sign-in would add (the doctor warns). A run that stops
//! early (rate limited past the waits, a server error, signed out, or a read
//! budget reached) keeps what it read; the sync then keeps the taste-only
//! tracks it cached before, rather than retiring what it didn't get to read.
//! Playlist scans and accepted artist samples resume after their last attempted
//! ID, including across restarts. An accepted full refresh also saves its finite
//! artist backlog for bounded background passes; failed publications never
//! advance that cursor or discard unfinished samples.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use asupersync::Cx;
use fsonos_core::store::{CachedPlaylist, SpotifyLibraryOwner, Store};

use crate::SpotifyError;
use crate::client::{
    Artist, CursorPage, FullTrack, TASTE_SCOPES, TrackObservation, decode, valid_track_uri,
};
use crate::expand::halts;
use crate::library::{LibraryItem, Origin};
use crate::session::Session;

mod artist_scan;
mod artists;
mod continuation;
mod directory;
mod followed;
mod paging;
mod playlist_scan;

pub use artist_scan::{
    ARTIST_DISCOVERY_MAX_AGE_SECS, ARTIST_DISCOVERY_MAX_ARTISTS, ARTIST_DISCOVERY_MAX_BYTES,
    ARTIST_SAMPLE_BUDGET, ArtistContinuation,
};
pub(crate) use artist_scan::{
    Progress as ArtistDiscovery, prepare_publication as prepare_artist_publication,
};
pub(crate) use artists::read_pending_artist_samples;
pub use continuation::PlaylistContinuation;
use continuation::Scan;
pub(crate) use continuation::read_pending_playlists;
pub(crate) use directory::{
    finish_reconciliation, prepare_publication as prepare_playlist_publication,
};
pub use followed::{FOLLOWED_ARTIST_PAGE_BUDGET, FollowedArtistContinuation, FollowedArtistPhase};
pub(crate) use followed::{finish_followed_reconciliation, read_pending_followed};

/// A top track's weight (per mille).
pub const TOP_TRACK_PM: u32 = 1080;
/// The weight of a track by an artist the owner follows or plays most.
pub const ARTIST_PM: u32 = 1050;
/// The weight of a track on one of the owner's own playlists.
pub const PLAYLIST_PM: u32 = 1030;
/// The weight of a recently played track.
pub const RECENT_PM: u32 = 1030;
/// No track weighs more than this from account signals alone: with a liked
/// track's ×1.1 ([`crate::dj::LIKED_PM`]) the account's rung stays within
/// ×1.25 ([`crate::dj::ACCOUNT_MAX_PM`]), under learned feedback.
pub const MAX_TASTE_PM: u32 = 1136;
// A top track by a followed artist, the most a track gets, fits.
const _: () = assert!(TOP_TRACK_PM * ARTIST_PM <= MAX_TASTE_PM * 1000);
/// Bounds on one sync's reads, so a daily sync stays cheap: pages of a
/// list (followed artists, playlists), playlists read, and requests per
/// playlist, including the version checks around each resumable window.
const MAX_PAGES: usize = 20;
const MAX_PLAYLISTS: usize = 25;
const MAX_PLAYLIST_REQUESTS: usize = 4;
/// Followed and top artists with nothing saved whose tracks one sync reads,
/// and how many of each one's tracks join the pool.
const MAX_ARTIST_READS: usize = 50;
const ARTIST_TRACKS: usize = 3;
/// Bound transient negative evidence as well as accepted candidate metadata.
const MAX_UNAVAILABLE_TRACKS: usize = 10_000;
const MAX_AVAILABLE_TRACKS: usize = 100_000;

/// What one taste read did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TasteRead {
    /// Taste scopes the grant lacks; their signals were not read.
    pub missing_scopes: Vec<&'static str>,
    pub followed_artists: usize,
    pub top_artists: usize,
    pub top_tracks: usize,
    pub recent_tracks: usize,
    /// The owner's own (or collaborative) playlists read, and their tracks.
    pub playlists: usize,
    pub playlist_tracks: usize,
    /// Durable unfinished playlist work for the daemon's bounded continuation pass.
    pub continuation: PlaylistContinuation,
    /// Durable followed-artist membership, separate from published music.
    pub followed_continuation: FollowedArtistContinuation,
    /// Tracks of followed or top artists the owner saved nothing by: their
    /// top tracks, or a catalog sample when the ranking has no usable music.
    pub artist_tracks: usize,
    /// Distinct artists whose bounded sample was attempted in this pass.
    pub artist_reads: usize,
    /// Artist samples successfully read during this pass.
    pub artist_samples_completed: usize,
    /// Artists deferred or unsuccessful in this refresh, including previously
    /// cached samples. This is not a count of unexplored discographies.
    /// Accepted full refreshes continue from the last attempted artist.
    pub artist_reads_pending: usize,
    /// Why artist samples remain unread, including the per-refresh budget.
    /// Optional: it leaves the
    /// read whole and retains previously cached music for unread artists.
    pub artist_tracks_unread: Option<String>,
    /// Reads that failed or reached a budget before completion, and why.
    pub failed: Vec<(String, String)>,
    /// Why the run stopped early, if it did.
    pub halted: Option<String>,
    /// Canonical tracks explicitly unavailable in successfully decoded reads.
    /// A full refresh must not revive these from retained taste after an
    /// unrelated optional-source failure. Fresh saved music keeps precedence.
    pub unavailable: HashSet<String>,
    /// Fresh playable observations, excluding reused playlist checkpoints and
    /// fallback candidates. Only these may clear a persistent provider denial.
    pub available: HashSet<String>,
    /// More denials arrived than the bounded evidence set can retain. Such a
    /// pass cannot safely publish a union containing retained taste candidates.
    pub unavailable_overflow: bool,
    pub available_overflow: bool,
}

impl TasteRead {
    /// Whether some granted signal went unread (a failure, budget or halt):
    /// the sync then keeps the taste-only tracks it cached before.
    #[must_use]
    pub fn incomplete(&self) -> bool {
        self.unavailable_overflow
            || self.available_overflow
            || self.halted.is_some()
            || !self.failed.is_empty()
    }
}

/// What the signals say: the tracks they add, and the weight of each track
/// and lead artist they name.
#[derive(Debug, Clone, Default)]
pub struct Taste {
    pub tracks: Vec<LibraryItem>,
    /// The playlists in the owner's list (`spotify:playlist:<id>`, name), in
    /// its order, when the whole list was read; `None` when it wasn't (no
    /// grant, or a failed read), so the cached ones stay.
    pub playlists: Option<Vec<(String, String)>>,
    /// Ordered observations from the existing bounded playlist reads. Kept
    /// apart from `tracks`, whose library projection deduplicates by URI.
    pub(crate) playlist_contents: Vec<PlaylistObservation>,
    /// Exact accepted directory proof, for version updates and full reconciliation.
    pub(crate) directory: Option<directory::DirectoryReceipt>,
    /// Exact checked membership used by a full account-fenced publication.
    pub(crate) followed: Option<followed::FollowedReceipt>,
    /// What the owner played lately (`spotify:track:` URI, unix seconds),
    /// when that read succeeded; `None` when it wasn't read, so the cached
    /// plays stay.
    pub heard: Option<Vec<(String, i64)>>,
    /// The followed or top artists (lowercased names) whose tracks this
    /// read meant to bring and didn't: more of them than one sync reads, or
    /// their read failed. The sync keeps what it cached for them before.
    pub artists_unread: Vec<String>,
    /// Stable identities of unread artists, for exact credited-artist retention.
    /// Names above remain a fallback only for unknown credits and legacy rows.
    pub(crate) artists_unread_ids: Vec<String>,
    /// Last attempted artist, published atomically with this full library.
    pub(crate) artist_cursor: Option<String>,
    /// Finite pending IDs and captured weights, published with the full union.
    pub(crate) artist_cohort: Option<artist_scan::Cohort>,
    track_pm: HashMap<String, u32>,
    artist_pm: HashMap<String, u32>,
    /// The genres the names of the owner's playlists state ("Late Night
    /// Jazz") for the tracks on them, by track URI.
    named: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct PlaylistObservation {
    pub(crate) contents: CachedPlaylist,
    pub(crate) snapshot_id: String,
    /// Exact accepted checkpoint, retained from the read rather than fetched
    /// again when publishing. Failed windows have no publication authority.
    pub(crate) progress: Option<String>,
    pub(crate) applied: bool,
    /// A failed refresh preserves the last useful observation. Partial
    /// windows never replace an already complete published observation.
    pub(crate) failed: bool,
    /// Explicit denials whose saved window has not yet been published. They
    /// travel with that exact private checkpoint, never an applied cached list.
    pub(crate) unavailable: Vec<String>,
    pub(crate) unavailable_revision: Option<u64>,
}

impl Taste {
    pub(crate) fn pending_playlist_denials(
        &self,
        revision: Option<u64>,
    ) -> Result<Vec<String>, SpotifyError> {
        let mut denied = HashSet::new();
        for observation in &self.playlist_contents {
            if observation.failed || observation.applied || observation.progress.is_none() {
                continue;
            }
            if !observation.unavailable.is_empty()
                && (revision.is_none() || observation.unavailable_revision != revision)
            {
                return Err(SpotifyError::Decode(
                    "the catalog changed since the playlist availability observations; reread the pending window".into(),
                ));
            }
            for uri in &observation.unavailable {
                denied.insert(uri.clone());
                if denied.len() > MAX_UNAVAILABLE_TRACKS {
                    return Err(SpotifyError::Decode(
                        "unavailable-track evidence exceeded its 10,000-identity limit; playlist publication was not accepted".into(),
                    ));
                }
            }
        }
        let mut denied: Vec<_> = denied.into_iter().collect();
        denied.sort_unstable();
        Ok(denied)
    }

    fn track(&mut self, item: LibraryItem, pm: u32) {
        lift(&mut self.track_pm, &item.source_uri, pm);
        self.tracks.push(item);
    }

    fn artist(&mut self, artist: &Artist, pm: u32) {
        if let Some(id) = &artist.id {
            lift(&mut self.artist_pm, id, pm);
        }
    }

    /// Give each of `items` still without a genre the ones the names of the
    /// owner's playlists it is on state. An item with tags keeps them: its
    /// artist's own say more than a playlist's name ("House Party").
    pub fn name_genres(&self, items: &mut [LibraryItem]) {
        for item in items.iter_mut().filter(|i| i.genres.is_empty()) {
            if let Some(named) = self.named.get(&item.source_uri) {
                item.genres.clone_from(named);
            }
        }
    }

    /// Weigh `items` by the signals: each gets the product of its own and its
    /// lead artist's weights, at most [`MAX_TASTE_PM`] (`None` when no
    /// signal names it).
    pub fn weigh(&self, items: &mut [LibraryItem]) {
        for item in items {
            let own = self.track_pm.get(&item.source_uri).copied();
            let artist = item
                .artist_id
                .as_ref()
                .and_then(|id| self.artist_pm.get(id))
                .copied();
            if own.is_none() && artist.is_none() {
                continue;
            }
            let pm = own.unwrap_or(1000) * artist.unwrap_or(1000) / 1000;
            item.taste_pm = Some(pm.min(MAX_TASTE_PM));
        }
    }
}

/// Raise a key's weight by `pm` (signals multiply), up to [`MAX_TASTE_PM`].
fn lift(weights: &mut HashMap<String, u32>, key: &str, pm: u32) {
    let w = weights.entry(key.to_owned()).or_insert(1000);
    *w = (*w * pm / 1000).min(MAX_TASTE_PM);
}

/// Read the owner's taste signals the grant allows. Artists' genres are
/// cached in `store` (read at `now`). `saved` is the library as this sync
/// read it: an artist it has music by needs no top tracks. Never fails: a
/// missing scope skips its signal, a failed read is reported and the rest
/// carry on.
pub async fn read_taste<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    saved: &[LibraryItem],
    now: i64,
) -> (Taste, TasteRead) {
    read_taste_for_owner(session, cx, store, saved, now, None, None, true).await
}

/// A full sync has already proved its account before reading saved music.
/// Reuse that identity for playlist admission instead of making an optional
/// second identity read decide which account's candidates may be retained.
#[allow(
    clippy::too_many_arguments,
    reason = "full reads can defer optional catalog writes while publishing negative evidence"
)]
pub(crate) async fn read_taste_for_owner<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    saved: &[LibraryItem],
    now: i64,
    owner: Option<&SpotifyLibraryOwner>,
    artist_base: Option<&str>,
    cache_genres: bool,
) -> (Taste, TasteRead) {
    let started = Instant::now();
    let mut taste = Taste::default();
    let mut read = TasteRead {
        missing_scopes: session.missing_taste_scopes(),
        continuation: PlaylistContinuation {
            owner: owner.map(|owner| owner.owner_id.clone()),
            ..PlaylistContinuation::default()
        },
        ..TasteRead::default()
    };
    taste.artist_cursor = match artist_scan::cursor(artist_base) {
        Ok(cursor) => cursor,
        Err(error) => {
            // The cursor is scheduling advice, never authority to retire music.
            // Restarting repairs it only with an accepted full publication;
            // incomplete taste keeps every previously accepted candidate.
            read.failed
                .push(("artist discovery progress".into(), error.to_string()));
            None
        }
    };
    let granted =
        |scope: &str| TASTE_SCOPES.contains(&scope) && !read.missing_scopes.contains(&scope);
    let (follow, top, recent, playlists) = (
        granted("user-follow-read"),
        granted("user-top-read"),
        granted("user-read-recently-played"),
        granted("playlist-read-private"),
    );
    let mut reader = Reader {
        session,
        cx,
        read: &mut read,
        owner: owner.map(|owner| owner.owner_id.as_str()),
        receipt: owner,
        cache_genres,
    };
    // The followed and top artists, for their tracks below.
    let mut artists: Vec<Artist> = Vec::new();
    if follow {
        for artist in reader
            .followed(store, &mut taste.followed, now, followed::Mode::Full)
            .await
        {
            taste.artist(&artist, ARTIST_PM);
            reader.read.followed_artists += 1;
            artists.push(artist);
        }
    }
    if top {
        let url = reader.session.endpoints().top("artists");
        for artist in reader.page::<Artist>(&url, "top artists", MAX_PAGES).await {
            if reader.cache_genres {
                remember_genres(store, &artist, now, reader.read);
            }
            taste.artist(&artist, ARTIST_PM);
            reader.read.top_artists += 1;
            artists.push(artist);
        }
        let url = reader.session.endpoints().top("tracks");
        for observation in reader
            .page::<TrackObservation<FullTrack>>(&url, "top tracks", MAX_PAGES)
            .await
        {
            reader.unavailable(observation.unavailable_uri());
            let TrackObservation::Track(track) = observation else {
                continue;
            };
            reader.unavailable(track.unavailable_uri());
            if let Some(item) = track.library_item(Origin::Taste, None) {
                reader.available(&item.source_uri);
                taste.track(item, TOP_TRACK_PM);
                reader.read.top_tracks += 1;
            }
        }
    }
    if recent {
        reader.recent_plays(&mut taste, now, started).await;
    }
    if playlists {
        reader.playlist_taste(store, &mut taste, now).await;
    }
    sample_artists(
        &mut reader,
        &mut taste,
        &artists,
        saved,
        u8::from(follow) | (u8::from(top) << 1),
        now,
    )
    .await;
    (taste, read)
}

async fn sample_artists(
    reader: &mut Reader<'_>,
    taste: &mut Taste,
    artists: &[Artist],
    saved: &[LibraryItem],
    scopes: u8,
    now: i64,
) {
    let covered = covered_artists(saved, &taste.tracks);
    // Artist IDs distinguish namesakes and survive renamed profiles.
    let unsaved = artists
        .iter()
        .filter(|artist| artist.id.as_ref().is_some_and(|id| !covered.contains(id)))
        .collect();
    let (selected, later) = artist_scan::select(unsaved, taste.artist_cursor.as_deref());
    let samples = reader.artist_tracks(&selected).await;
    reader.read.artist_samples_completed = samples.successful.len();
    for item in samples.tracks {
        // Weighed as the artist's: `Taste::weigh` multiplies in ARTIST_PM.
        taste.track(item, 1000);
    }
    if samples.last_attempted.is_some() {
        taste.artist_cursor = samples.last_attempted;
    }
    taste.artists_unread = samples.unread_names;
    taste.artists_unread_ids = samples.unread_ids;
    for artist in later {
        taste.artists_unread.push(artist.name.to_lowercase());
        if let Some(id) = &artist.id {
            taste.artists_unread_ids.push(id.clone());
        }
    }
    reader.read.artist_reads_pending = taste.artists_unread_ids.len();
    taste.artist_cohort = Some(artist_scan::Cohort::seed(
        &taste.artist_pm,
        &taste.artists_unread_ids,
        reader.read.artist_samples_completed,
        scopes,
        now,
    ));
    if reader.read.artist_reads_pending > 0 {
        let next = format!(
            "{} artist samples deferred; bounded background passes continue after the last attempted artist, or run dj sync again",
            reader.read.artist_reads_pending
        );
        match &mut reader.read.artist_tracks_unread {
            Some(reason) => {
                reason.push_str("; ");
                reason.push_str(&next);
            }
            reason => *reason = Some(next),
        }
    }
}

/// Lead-artist IDs already represented by this read's saved music or direct
/// taste tracks. Names are not identity: two Spotify artists can share one.
/// Cached artist samples do not suppress their own later refreshes.
fn covered_artists(saved: &[LibraryItem], tracks: &[LibraryItem]) -> HashSet<String> {
    saved
        .iter()
        .chain(tracks)
        .filter_map(|track| track.artist_id.clone())
        .collect()
}

/// Whether a failed artist read is that endpoint's own trouble
/// (closed to this app, or a server error) rather than the Web API's.
fn endpoints_own(e: &SpotifyError) -> bool {
    matches!(e, SpotifyError::Api { status, .. } if *status == 403 || *status >= 500)
}

/// Cache an artist's genres from a followed or top artist object, so the
/// genre read needn't ask for them.
fn remember_genres<S: Store + ?Sized>(
    store: &mut S,
    artist: &Artist,
    now: i64,
    read: &mut TasteRead,
) {
    // An artist listed without genres may still have them: leave it to the
    // genre read rather than cache "none".
    let Some(id) = artist.id.as_ref().filter(|_| !artist.genres.is_empty()) else {
        return;
    };
    if let Err(e) = store.save_artist_genres(id, &artist.genres, now) {
        read.failed
            .push((format!("artist {id}"), SpotifyError::from(e).to_string()));
    }
}

/// The taste read's requests: a halt stops every later one.
struct Reader<'a> {
    session: &'a mut Session,
    cx: &'a Cx,
    read: &'a mut TasteRead,
    /// Required proof from a full sync; standalone/continuation reads verify it.
    owner: Option<&'a str>,
    /// The full sync's adoption receipt fences private progress across I/O.
    receipt: Option<&'a SpotifyLibraryOwner>,
    /// Optional genre writes wait until accepted negative album evidence commits.
    cache_genres: bool,
}

#[derive(serde::Deserialize)]
struct RecentTastePlay {
    track: Option<TrackObservation<FullTrack>>,
}

impl Reader<'_> {
    fn available(&mut self, uri: &str) {
        if !uri.strip_prefix("spotify:track:").is_some_and(|id| {
            !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        }) {
            return;
        }
        if self.read.available.len() < MAX_AVAILABLE_TRACKS || self.read.available.contains(uri) {
            self.read.available.insert(uri.to_owned());
        } else {
            self.read.available_overflow = true;
        }
    }

    fn unavailable(&mut self, uri: Option<&str>) {
        let Some(uri) = uri else {
            return;
        };
        if self.read.unavailable.len() < MAX_UNAVAILABLE_TRACKS
            || self.read.unavailable.contains(uri)
        {
            self.read.unavailable.insert(uri.to_owned());
        } else {
            self.read.unavailable_overflow = true;
        }
    }

    /// The recently played tracks into `taste`, and when each was played
    /// (`taste.heard`). A track played over and over counts once: recent
    /// rotation is a nudge, not a top track.
    async fn recent_plays(&mut self, taste: &mut Taste, now: i64, started: Instant) {
        let url = self.session.endpoints().recently_played();
        let Some(body) = self.body(&url, "recently played").await else {
            return;
        };
        // Followed-artist and top-list reads may take minutes. Validate against
        // this window's observation time rather than the full pass's start.
        let observed_at =
            now.saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
        let observed = match crate::recent::validated_plays(&body, observed_at) {
            Ok(plays) => plays,
            Err(error) => {
                self.read
                    .failed
                    .push(("recently played".into(), error.to_string()));
                return;
            }
        };
        let page: CursorPage<RecentTastePlay> = match decode(&body, "recently played") {
            Ok(page) => page,
            Err(error) => {
                self.read
                    .failed
                    .push(("recently played".into(), error.to_string()));
                return;
            }
        };
        let identities: HashSet<&str> = observed.iter().map(|(uri, _)| uri.as_str()).collect();
        let mut heard = HashSet::new();
        for h in &page.items {
            let Some(track) = &h.track else {
                continue;
            };
            self.unavailable(
                track
                    .unavailable_uri()
                    .filter(|uri| identities.contains(uri)),
            );
            let TrackObservation::Track(track) = track else {
                continue;
            };
            self.unavailable(
                track
                    .unavailable_uri()
                    .filter(|uri| identities.contains(uri)),
            );
            let Some(item) = track
                .library_item(Origin::Taste, None)
                .filter(|item| identities.contains(item.source_uri.as_str()))
            else {
                continue;
            };
            if heard.insert(item.source_uri.clone()) {
                self.available(&item.source_uri);
                taste.track(item, RECENT_PM);
                self.read.recent_tracks += 1;
            }
        }
        taste.heard = Some(observed);
    }

    /// The owner's playlists' tracks into `taste`, and the playlists listed
    /// ([`Self::playlist_tracks`]).
    async fn playlist_taste<S: Store + ?Sized>(
        &mut self,
        store: &mut S,
        taste: &mut Taste,
        now: i64,
    ) {
        let (tracks, listed) = self
            .playlist_tracks(
                store,
                &mut taste.named,
                &mut taste.playlist_contents,
                &mut taste.directory,
                now,
                Scan::Refresh,
            )
            .await;
        taste.playlists = listed;
        for item in tracks {
            taste.track(item, PLAYLIST_PM);
        }
    }

    /// GET one response, recording a failure or a halt before any decoding.
    async fn body(&mut self, url: &str, what: &str) -> Option<Vec<u8>> {
        if self.read.halted.is_some() {
            return None;
        }
        match self.session.get_brief(self.cx, url).await {
            Ok(body) => Some(body),
            Err(e) if halts(&e) => {
                self.read.halted = Some(format!("{what}: {e}"));
                None
            }
            Err(e) => {
                self.read.failed.push((what.to_owned(), e.to_string()));
                None
            }
        }
    }

    /// GET and decode one response, recording a failure or a halt.
    async fn get<T: serde::de::DeserializeOwned>(&mut self, url: &str, what: &str) -> Option<T> {
        let body = self.body(url, what).await?;
        match decode(&body, what) {
            Ok(value) => Some(value),
            Err(e) => {
                self.read.failed.push((what.to_owned(), e.to_string()));
                None
            }
        }
    }
}

pub(crate) fn valid_taste_track(item: &LibraryItem) -> bool {
    valid_track_uri(&item.source_uri)
        && std::iter::once(item.title.as_str())
            .chain(item.artists.iter().map(String::as_str))
            .chain(item.album.as_deref())
            .chain(item.album_uri.as_deref())
            .all(|field| field.len() <= 16 * 1024)
        && item.artists.iter().map(String::len).sum::<usize>()
            + item.artists.len().saturating_sub(1) * crate::library::ARTIST_SEPARATOR.len()
            <= 16 * 1024
}

#[cfg(test)]
mod tests {
    //! Against the fake Spotify on loopback (`crate::fake_spotify`).

    use std::path::PathBuf;
    use std::sync::Arc;

    use asupersync::http::Client;
    use fsonos_core::store::{LibraryOrigin, MemStore};

    use super::*;
    use crate::cache::{pool_from_store, sync_library};
    use crate::client::{CachedToken, SCOPE, TokenCache, requested_scope};
    use crate::dj::{DjConfig, Factor, PickContext, Rng, WorkPool, pick_next};
    use crate::fake_spotify::{Fake, FakeSpotify, config, runtime, scratch_dir};

    const NOW: i64 = 1_791_403_200;

    /// A fake Spotify and a token cache granting `scope`.
    fn signed_in(name: &str, scope: &str) -> (FakeSpotify, TokenCache, PathBuf) {
        let spotify = FakeSpotify::start();
        let dir = scratch_dir(name);
        let cache = TokenCache::in_data_dir(&dir);
        cache
            .store(&CachedToken {
                access_token: "access-1".into(),
                refresh_token: "refresh-1".into(),
                expires_at: i64::MAX / 2,
                scope: scope.into(),
            })
            .unwrap();
        {
            let mut fake = spotify.state.lock().unwrap();
            "access-1".clone_into(&mut fake.access);
            "refresh-1".clone_into(&mut fake.refresh);
        }
        (spotify, cache, dir)
    }

    /// The taste requests the fake saw (log lines are `Method uri`).
    fn taste_gets(fake: &Fake) -> Vec<&str> {
        const PATHS: [&str; 5] = [
            "/v1/me/following",
            "/v1/me/top/",
            "/v1/me/player/",
            "/v1/me/playlists",
            "/v1/playlists/",
        ];
        fake.log
            .iter()
            .filter_map(|l| l.split_whitespace().nth(1))
            .filter(|uri| *uri == "/v1/me" || PATHS.iter().any(|p| uri.starts_with(p)))
            .collect()
    }

    fn by_uri(items: &[LibraryItem], n: u32) -> &LibraryItem {
        let uri = format!("spotify:track:FakeTrack{n:013}");
        items.iter().find(|i| i.source_uri == uri).unwrap()
    }

    #[test]
    fn with_the_taste_scopes_every_signal_is_read_and_weighed() {
        let (spotify, cache, dir) = signed_in("taste-all", &requested_scope());
        let endpoints = spotify.endpoints();
        let (taste, read, store) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let (taste, read) = read_taste(&mut session, &cx, &mut store, &[], NOW).await;
            (taste, read, store)
        });
        let fake = spotify.stop();

        assert!(read.missing_scopes.is_empty(), "{read:?}");
        assert_eq!(
            (
                read.followed_artists,
                read.top_artists,
                read.top_tracks,
                read.recent_tracks
            ),
            (1, 1, 1, 2),
            "{read:?}"
        );
        // Their own playlist is read (the episode on it skipped); a friend's
        // isn't asked for.
        assert_eq!((read.playlists, read.playlist_tracks), (1, 1));
        assert!(!read.incomplete(), "{read:?}");
        let gets = taste_gets(&fake);
        assert!(gets.contains(&"/v1/me"), "{gets:?}");
        assert!(
            !gets.iter().any(|g| g.contains("FakePlaylist000000002")),
            "{gets:?}"
        );
        assert!(taste.tracks.iter().all(|t| t.origin == Origin::Taste));
        // Every playlist in their list is kept by name, a friend's too.
        assert_eq!(
            taste.playlists,
            Some(vec![
                (
                    "spotify:playlist:FakePlaylist000000001".into(),
                    "Mine".into()
                ),
                (
                    "spotify:playlist:FakePlaylist000000002".into(),
                    "A Friend's".into()
                ),
            ])
        );
        // What they played lately is kept with each track's latest timestamp.
        let track = |n: u32| format!("spotify:track:FakeTrack{n:013}");
        assert_eq!(
            taste.heard,
            Some(vec![(track(1), 1_791_399_600), (track(102), 1_791_403_200)])
        );
        // Followed and top artists' genres go to the artist genre cache.
        assert_eq!(
            store.artist_genres("FakeArtist000000000007").unwrap(),
            Some((vec!["cool jazz".to_owned()], NOW))
        );

        // The weights: a top track by a followed artist most, then tracks by
        // a top artist, then recent plays and playlist tracks.
        let mut items = taste.tracks.clone();
        let chopin = LibraryItem {
            source_uri: "spotify:track:FakeChopin00000000001".into(),
            artist_id: Some("FakeArtist000000000003".into()),
            ..LibraryItem::default()
        };
        let other = LibraryItem {
            source_uri: "spotify:track:FakeOther000000000001".into(),
            ..LibraryItem::default()
        };
        items.extend([chopin, other]);
        taste.weigh(&mut items);
        assert_eq!(
            by_uri(&items, 101).taste_pm,
            Some(TOP_TRACK_PM * ARTIST_PM / 1000)
        );
        assert_eq!(
            by_uri(&items, 102).taste_pm,
            Some(RECENT_PM),
            "played twice lately, counted once"
        );
        assert_eq!(by_uri(&items, 103).taste_pm, Some(PLAYLIST_PM));
        assert_eq!(items[items.len() - 2].taste_pm, Some(ARTIST_PM));
        assert_eq!(items[items.len() - 1].taste_pm, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_playlists_name_tags_only_a_track_without_tags() {
        let item = |uri: &str, genres: &[&str]| LibraryItem {
            source_uri: uri.into(),
            genres: genres.iter().map(|g| (*g).to_owned()).collect(),
            ..LibraryItem::default()
        };
        let mut taste = Taste::default();
        for uri in ["spotify:track:a", "spotify:track:b"] {
            taste.named.insert(uri.into(), vec!["house".into()]);
        }
        let mut items = [
            item("spotify:track:a", &["folk"]),
            item("spotify:track:b", &[]),
            item("spotify:track:c", &[]),
        ];
        taste.name_genres(&mut items);
        assert_eq!(items[0].genres, ["folk"], "the artist's tags stand");
        assert_eq!(items[1].genres, ["house"]);
        assert!(items[2].genres.is_empty(), "on no playlist that names one");
    }

    #[test]
    fn a_followed_artist_with_nothing_saved_brings_their_top_tracks() {
        let read_with = |name: &str, forbidden: bool| {
            let (spotify, cache, dir) = signed_in(name, &requested_scope());
            {
                let mut fake = spotify.state.lock().unwrap();
                fake.follow_unsaved = true;
                fake.top_tracks_refused = forbidden.then_some(403);
            }
            let endpoints = spotify.endpoints();
            let (taste, read) = runtime().block_on(async move {
                let cx = Cx::current().expect("ambient Cx");
                let http = Client::default_for_runtime(&cx);
                let mut session = Session::open(config(), cache, http)
                    .unwrap()
                    .with_endpoints(endpoints);
                read_taste(&mut session, &cx, &mut MemStore::default(), &[], NOW).await
            });
            let fake = spotify.stop();
            let _ = std::fs::remove_dir_all(dir);
            (taste, read, fake)
        };

        let (taste, read, fake) = read_with("taste-artist-top", false);
        assert_eq!(read.artist_tracks, 3, "three of the four: {read:?}");
        assert!(!read.incomplete(), "{read:?}");
        // Followed and a top artist too, but one artist: asked once.
        let asked = fake
            .log
            .iter()
            .filter(|l| l.contains("FakeArtist000000000009/top-tracks"))
            .count();
        assert_eq!(asked, 1, "{:?}", fake.log);
        assert_eq!(taste.artists_unread, ["frédéric chopin"]);
        assert_eq!(read.artist_reads_pending, 1);
        assert!(
            read.artist_tracks_unread
                .as_deref()
                .is_some_and(|detail| detail.contains("api error 404")),
            "an unavailable catalog retains that artist's previous music: {read:?}"
        );
        assert!(
            fake.log
                .iter()
                .any(|line| line.contains("FakeArtist000000000003/albums")),
            "an empty ranking tries that artist's catalog: {:?}",
            fake.log
        );
        let theirs: Vec<&LibraryItem> = taste
            .tracks
            .iter()
            .filter(|t| t.artists.first().is_some_and(|a| a == "Lantern Coast"))
            .collect();
        assert_eq!(theirs.len(), 3);
        assert!(theirs.iter().all(|t| t.origin == Origin::Taste));
        // Nina Marsh Quartet has a top track in the pool already: not read.
        assert!(
            !fake
                .log
                .iter()
                .any(|l| l.contains("FakeArtist000000000007/top-tracks")),
            "{:?}",
            fake.log
        );

        // Closed to the app: noted apart, and the read is still whole.
        let (taste, read, _) = read_with("taste-artist-top-403", true);
        assert_eq!(read.artist_tracks, 0);
        assert!(read.artist_tracks_unread.is_some(), "{read:?}");
        assert!(!read.incomplete(), "{read:?}");
        assert!(
            taste.artists_unread.iter().any(|a| a == "lantern coast"),
            "the sync keeps what it cached for them: {taste:?}"
        );
        assert!(
            !taste
                .tracks
                .iter()
                .any(|t| t.artists.first().is_some_and(|a| a == "Lantern Coast"))
        );
    }

    #[test]
    fn covered_artists_use_ids_instead_of_names_or_guest_credits() {
        let saved = [LibraryItem {
            artists: vec!["Lantern Coast".into(), "A Guest".into()],
            artist_id: Some("lead1".into()),
            ..LibraryItem::default()
        }];
        let taste = [LibraryItem {
            artists: vec!["Lantern Coast".into()],
            artist_id: Some("namesake2".into()),
            ..LibraryItem::default()
        }];
        let covered = covered_artists(&saved, &taste);
        assert_eq!(covered.len(), 2);
        assert!(covered.contains("lead1") && covered.contains("namesake2"));
        assert!(!covered.contains("lantern coast") && !covered.contains("a guest"));
    }

    #[test]
    fn cached_top_tracks_stay_when_the_artists_read_fails() {
        let (spotify, cache, dir) = signed_in("taste-artist-kept", &requested_scope());
        spotify.state.lock().unwrap().follow_unsaved = true;
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        let (first, second) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            // How many of Lantern Coast's top tracks the DJ's pool holds.
            let theirs = |store: &MemStore| {
                let pool = pool_from_store(store).unwrap();
                (120..123)
                    .filter(|n| {
                        pool.get(&format!("spotify:track:FakeTrack{n:013}"))
                            .is_some()
                    })
                    .count()
            };
            sync_library(&mut session, &cx, &mut store).await.unwrap();
            let first = theirs(&store);
            // The endpoint closes to the app: what it gave before stays.
            state.lock().unwrap().top_tracks_refused = Some(403);
            sync_library(&mut session, &cx, &mut store).await.unwrap();
            (first, theirs(&store))
        });
        spotify.stop();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!((first, second), (3, 3), "kept, not retired");
    }

    #[test]
    fn without_the_taste_scopes_the_library_is_the_taste() {
        let (spotify, cache, dir) = signed_in("taste-none", SCOPE);
        let endpoints = spotify.endpoints();
        let (taste, read) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            read_taste(&mut session, &cx, &mut MemStore::default(), &[], NOW).await
        });
        let fake = spotify.stop();

        assert_eq!(
            read.missing_scopes, TASTE_SCOPES,
            "a warning, not a failure"
        );
        assert!(taste.tracks.is_empty() && !read.incomplete());
        assert_eq!(taste.playlists, None, "no playlists read");
        assert!(taste_gets(&fake).is_empty(), "nothing was asked for");
        assert_eq!(
            CachedToken {
                access_token: String::new(),
                refresh_token: String::new(),
                expires_at: 0,
                scope: SCOPE.into(),
            }
            .missing_taste_scopes(),
            TASTE_SCOPES
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_sync_adds_weighs_and_keeps_the_taste_tracks() {
        let (spotify, cache, dir) = signed_in("taste-sync", &requested_scope());
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        let (first, second, pool, rows, playlists, heard) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let first = sync_library(&mut session, &cx, &mut store).await.unwrap();
            // The taste reads fail next time: what they added stays.
            state.lock().unwrap().taste_down = true;
            let second = sync_library(&mut session, &cx, &mut store).await.unwrap();
            (
                first,
                second,
                pool_from_store(&store).unwrap(),
                store.library().unwrap(),
                store.playlists().unwrap(),
                store.spotify_heard().unwrap(),
            )
        });
        spotify.stop();

        // What the owner played lately stays through the failed read too,
        // each track at its latest play, oldest first.
        assert_eq!(
            heard,
            [
                (
                    "spotify:track:FakeTrack0000000000001".to_owned(),
                    1_791_399_600
                ),
                (
                    "spotify:track:FakeTrack0000000000102".to_owned(),
                    1_791_403_200
                ),
            ]
        );
        // The first sync's playlists stay through the failed second read.
        assert_eq!(
            playlists,
            [
                (
                    "spotify:playlist:FakePlaylist000000001".to_owned(),
                    "Mine".to_owned()
                ),
                (
                    "spotify:playlist:FakePlaylist000000002".to_owned(),
                    "A Friend's".to_owned()
                ),
            ]
        );
        // The library's 6 tracks, plus the top track, a recent play and a
        // playlist track (the recently played aria is already saved).
        assert_eq!((first.tracks, first.candidates, first.retired), (9, 9, 0));
        assert_eq!(
            second.retired, 0,
            "an unfinished taste read retires nothing"
        );
        let top = pool.get("spotify:track:FakeTrack0000000000101").unwrap();
        assert_eq!(top.taste_pm, TOP_TRACK_PM * ARTIST_PM / 1000);
        assert_eq!(top.origin, Origin::Taste);
        let aria = rows
            .iter()
            .find(|r| r.track.source_uri == "spotify:track:FakeTrack0000000000001")
            .unwrap();
        assert_eq!(
            aria.origin,
            LibraryOrigin::SavedAlbum,
            "a saved sighting outranks a recent play"
        );
        assert_eq!(aria.taste_weight, Some(RECENT_PM));

        // The DJ weighs it, and says so.
        let works = WorkPool::new(&pool);
        let only = crate::steer::Steer {
            mood: None,
            constraints: crate::steer::DjConstraints {
                include_keywords: vec!["take the long way".into()],
                ..crate::steer::DjConstraints::default()
            },
        };
        let narrow = DjConfig {
            min_steered_works: 1,
            ..DjConfig::default()
        };
        let ctx = PickContext {
            steer: Some(&only),
            ..PickContext::default()
        };
        let pick = pick_next(&works, &ctx, &narrow, &mut Rng::new(1)).unwrap();
        assert!(pick.reason.has(Factor::Taste), "{:?}", pick.reason);
        assert!(
            pick.reason.summary.contains("in your Spotify listening"),
            "{}",
            pick.reason.summary
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
