//! Completing works the library holds only part of.
//!
//! Liked Songs often holds a single movement — say, the Adagietto. In a
//! work-based DJ that movement would play alone, which is jarring; the album
//! knows the rest. [`complete_works`] reads each partly-held work's album track
//! list (`GET /v1/albums/{id}/tracks` with the owner's own token: a read of
//! public catalog data, cached in the store's album-track table and rechecked
//! weekly) and [`expand_work`] fills in the missing movements — from
//! the same recording, when an album holds more than one.
//!
//! Filled-in movements are not library items: they carry
//! [`ClassicalTrack::expanded`] and never count as liked, while the movement
//! the owner liked keeps its liked origin. Read-only — nothing is ever saved
//! to or removed from the owner's library. A work whose album can't be read
//! plays what the library has (at `DjConfig::incomplete_pm`); an album that
//! isn't there or has nothing playable is left alone for a week
//! ([`AlbumMisses`]), and a rate limit or outage stops the run (the rest is
//! tried next time) rather than waiting it out album by album.
//!
//! A validated saved-album read already covers that album's available tracks.
//! Its omitted movements stay omitted, even if an older completion cache has
//! them. Liked- and taste-only works still use catalog completion, with the
//! accepted account's persistent provider denials removed from every list.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use asupersync::Cx;
use fsonos_core::store::{
    AlbumTrack, CachedAlbum, SpotifyAlbumPublication, SpotifyLibraryOwner, Store, StoreError,
};
use fsonos_types::Track;

use crate::SpotifyError;
use crate::classical::{ClassicalTrack, energy_from_title, split_title};
use crate::client::{SimplifiedTrack, renderable, secs};
use crate::dj::DjConfig;
use crate::library::{Origin, Page};
use crate::session::Session;
use crate::works::Work;

mod recording;

/// How long an album whose track list was missing or unplayable is left
/// alone before it is read again, in seconds (a week).
pub const MISS_RETRY_SECS: i64 = 7 * 86_400;

/// Recheck a completed album observation after a week. Its last proved list
/// remains available while a bounded refresh is incomplete or offline.
pub const ALBUM_CACHE_MAX_AGE_SECS: i64 = 7 * 86_400;

/// Unknown content flags and invalid or future timestamps cannot postpone a
/// refresh. This is a validation deadline, not an offline playback deadline.
pub(crate) fn album_recheck_at(album: &CachedAlbum, now: i64) -> i64 {
    if album.fetched_at <= 0
        || album.fetched_at > now
        || album.tracks.iter().any(|track| track.explicit.is_none())
    {
        return now;
    }
    album.fetched_at.saturating_add(ALBUM_CACHE_MAX_AGE_SECS)
}

// Album reads must remain finite even when a server invents new page URLs.
pub(crate) const MAX_ALBUM_PAGES: usize = 2_000;
pub(crate) const MAX_ALBUM_ENTRIES: usize = 100_000;

/// What [`complete_works`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expansion {
    /// Works completed or enriched from their album's track list.
    pub completed: usize,
    /// Album lists read from the Web API (the others came from the cache).
    pub fetched: usize,
    /// Albums whose list couldn't be read or cached, and why. Their works
    /// play as held — except that a list read but not cached still completes
    /// its works this run.
    pub failed: Vec<(String, String)>,
    /// Albums not asked for because a recent read found nothing there.
    pub skipped: usize,
    /// Why the run stopped early (rate limited past the waits, a server
    /// error, signed out, offline): the remaining works play as held and
    /// their albums are tried next run.
    pub halted: Option<String>,
}

impl Expansion {
    fn fail(&mut self, album_uri: &str, why: impl std::fmt::Display) {
        self.failed.push((album_uri.to_owned(), why.to_string()));
    }
}

/// Albums whose track list couldn't be had — not found, or nothing in it
/// playable — and when each may be tried again. The store keeps them across
/// runs ([`AlbumMisses::load`], [`AlbumMisses::save`]) so such an album
/// isn't fetched on every sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumMisses {
    retry_at: HashMap<String, i64>,
}

impl AlbumMisses {
    pub(crate) fn waiting(&self, album_uri: &str, now: i64) -> bool {
        self.retry_at.get(album_uri).is_some_and(|&at| now < at)
    }

    pub(crate) fn retry_at(&self, album_uri: &str) -> Option<i64> {
        self.retry_at.get(album_uri).copied()
    }

    pub(crate) fn record(&mut self, album_uri: &str, now: i64) {
        self.retry_at
            .insert(album_uri.to_owned(), now.saturating_add(MISS_RETRY_SECS));
    }

    /// The misses `store` keeps that still wait at `now`.
    pub fn load<S: Store + ?Sized>(store: &S, now: i64) -> Result<Self, StoreError> {
        let retry_at = store
            .album_misses()?
            .into_iter()
            .filter(|&(_, at)| now < at)
            .collect();
        Ok(Self { retry_at })
    }

    /// Keep the ones still waiting at `now` in `store`, in place of what it
    /// kept.
    pub fn save<S: Store + ?Sized>(&self, store: &mut S, now: i64) -> Result<(), StoreError> {
        let waiting: Vec<(String, i64)> = self
            .retry_at
            .iter()
            .filter(|&(_, &at)| now < at)
            .map(|(uri, &at)| (uri.clone(), at))
            .collect();
        store.save_album_misses(&waiting)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.retry_at.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.retry_at.is_empty()
    }
}

/// `spotify:album:<id>` → `<id>`.
#[must_use]
pub fn album_id(album_uri: &str) -> Option<&str> {
    album_uri
        .strip_prefix("spotify:album:")
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Complete every partly-held work whose album is known. Album lists come
/// from the store's cache, else the Web API (then cached). An unreadable album
/// leaves its permitted held movements intact. Persistent provider denials
/// always apply, including when `config.expand_partial_works` disables album
/// reads; an unreadable denial projection supplies no selectable works.
pub async fn complete_works<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    works: Vec<Work>,
    config: &DjConfig,
    now: i64,
    misses: &mut AlbumMisses,
) -> (Vec<Work>, Expansion) {
    let mut report = Expansion::default();
    let mut unavailable = match store.spotify_unavailable_tracks() {
        Ok(unavailable) => unavailable,
        Err(error) => {
            report.halted = Some(format!("track availability could not be read: {error}"));
            return (Vec::new(), report);
        }
    };
    let works: Vec<_> = works
        .into_iter()
        .filter_map(|work| retain_available(work, &unavailable))
        .collect();
    if !config.expand_partial_works {
        return (works, report);
    }
    // Several partly-held works can share an album. A failed revalidation
    // must not retry it once per work, nor discard a successfully read list
    // merely because its cache write failed.
    let mut lists: HashMap<String, Option<recording::Album<Vec<AlbumTrack>>>> = HashMap::new();
    let mut done = Vec::with_capacity(works.len());
    for work in works {
        let Some(uri) = work.album_uri.clone().filter(|_| work.needs_expansion()) else {
            done.push(work);
            continue;
        };
        let tracks = match lists.entry(uri) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let tracks = if misses.waiting(entry.key(), now) {
                    report.skipped += 1;
                    None
                } else {
                    album_list(session, cx, store, entry.key(), now, misses, &mut report).await
                };
                // A cached or newly fetched catalog list cannot undo a denial
                // accepted by the account's saved/taste refresh. Recheck after
                // network I/O before it can supply any additional movements.
                match store.spotify_unavailable_tracks() {
                    Ok(observed) => unavailable = observed,
                    Err(error) => {
                        report.halted =
                            Some(format!("track availability could not be read: {error}"));
                        return (Vec::new(), report);
                    }
                }
                entry.insert(tracks.map(recording::Album::new))
            }
        };
        let Some(work) = retain_available(work, &unavailable) else {
            continue;
        };
        let Some(album) = tracks.as_ref() else {
            done.push(work);
            continue;
        };
        match album.expand(&work, &unavailable) {
            Some(full) => {
                report.completed += 1;
                done.push(full);
            }
            None => done.push(work),
        }
    }
    match store.spotify_unavailable_tracks() {
        Ok(unavailable) => (
            done.into_iter()
                .filter_map(|work| retain_available(work, &unavailable))
                .collect(),
            report,
        ),
        Err(error) => {
            report.halted = Some(format!("track availability could not be read: {error}"));
            (Vec::new(), report)
        }
    }
}

/// Use a fresh album list, otherwise revalidate it through the Web API.
/// Transient failures retain its last proved list. A validated empty response
/// or definite disappearance retires that list instead of reviving it offline.
async fn album_list<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    album_uri: &str,
    now: i64,
    misses: &mut AlbumMisses,
    report: &mut Expansion,
) -> Option<Vec<AlbumTrack>> {
    let owner = match store.spotify_library_owner() {
        Ok(owner) => owner,
        Err(error) => {
            report.halted = Some(format!("album ownership could not be read: {error}"));
            return None;
        }
    };
    let revision = match store.library_catalog_revision() {
        Ok(Some(revision)) => revision,
        Ok(None) => {
            report.halted = Some("album publication cannot be fenced by this store".into());
            return None;
        }
        Err(error) => {
            report.halted = Some(format!("album catalog could not be read: {error}"));
            return None;
        }
    };
    let previous = match store.album_tracks(album_uri) {
        Ok(Some(cached)) if album_recheck_at(&cached, now) > now => {
            return Some(cached.tracks);
        }
        // Legacy rows have no explicit-content metadata. Expansion still
        // refuses unknown flags when a refresh cannot repair them.
        Ok(previous) => previous.map(|cached| cached.tracks),
        Err(e) => {
            report.fail(album_uri, SpotifyError::from(e));
            return None;
        }
    };
    if report.halted.is_some() {
        return previous;
    }
    let read = fetch_album_tracks(session, cx, album_uri).await;
    // Account adoption can run in another process while the request is away.
    // Compare the exact generation, including an unowned legacy cache, before
    // accepting positive data or retiring the previous list as unavailable.
    match store.spotify_library_owner() {
        Ok(current) if current == owner => {}
        Ok(_) => {
            report.halted = Some("the Spotify account changed during album revalidation".into());
            return None;
        }
        Err(error) => {
            report.halted = Some(format!("album ownership could not be verified: {error}"));
            return None;
        }
    }
    match store.library_catalog_revision() {
        Ok(Some(current)) if current == revision => {}
        Ok(_) => {
            report.halted = Some("the accepted album catalog changed during revalidation".into());
            return None;
        }
        Err(error) => {
            report.halted = Some(format!("album catalog could not be verified: {error}"));
            return None;
        }
    }
    match read {
        Ok(tracks) => {
            let retry_at = if tracks.is_empty() {
                report.fail(album_uri, "no playable tracks");
                Some(now.saturating_add(MISS_RETRY_SECS))
            } else {
                report.fetched += 1;
                None
            };
            publish_album(
                store,
                owner.as_ref(),
                revision,
                SpotifyAlbumPublication {
                    album_uri: album_uri.to_owned(),
                    tracks,
                    fetched_at: now,
                    retry_at,
                },
                misses,
                report,
            )
        }
        Err(e) if halts(&e) => {
            report.halted = Some(e.to_string());
            previous
        }
        Err(
            e @ SpotifyError::Api {
                status: 404 | 410, ..
            },
        ) => {
            report.fail(album_uri, e);
            publish_album(
                store,
                owner.as_ref(),
                revision,
                SpotifyAlbumPublication {
                    album_uri: album_uri.to_owned(),
                    tracks: Vec::new(),
                    fetched_at: now,
                    retry_at: Some(now.saturating_add(MISS_RETRY_SECS)),
                },
                misses,
                report,
            )
        }
        Err(e) => {
            // Malformed or rejected requests do not prove unavailability.
            // Preserve any completed list without claiming it was refreshed.
            report.fail(album_uri, e);
            previous
        }
    }
}

/// Keep the catalog list and its one-album retry observation atomic. A stale
/// response cannot undo a newer library refresh's accepted absence.
fn publish_album<S: Store + ?Sized>(
    store: &mut S,
    owner: Option<&SpotifyLibraryOwner>,
    revision: u64,
    publication: SpotifyAlbumPublication,
    misses: &mut AlbumMisses,
    report: &mut Expansion,
) -> Option<Vec<AlbumTrack>> {
    let uri = &publication.album_uri;
    match store.publish_spotify_album(owner, revision, &publication) {
        Ok(true) => {
            if publication.retry_at.is_some() {
                misses.record(uri, publication.fetched_at);
                None
            } else {
                misses.retry_at.remove(uri);
                Some(publication.tracks)
            }
        }
        Ok(false) => {
            report.halted =
                Some("the Spotify account or album catalog changed during publication".into());
            None
        }
        Err(error) => {
            report.fail(uri, error);
            // A failed cache write may still serve this freshly validated
            // list in memory, provided the accepted catalog has not changed.
            (!publication.tracks.is_empty()
                && store
                    .spotify_library_owner()
                    .is_ok_and(|current| current.as_ref() == owner)
                && store
                    .library_catalog_revision()
                    .is_ok_and(|current| current == Some(revision)))
            .then_some(publication.tracks)
        }
    }
}

/// Whether a failure is the Web API's rather than one album's — rate
/// limited past the waits, a server error, signed out, offline — so asking
/// for the next album now would only fail (or wait) again.
pub(crate) fn halts(e: &SpotifyError) -> bool {
    match e {
        SpotifyError::Api { status, .. } => matches!(status, 401 | 403 | 429) || *status >= 500,
        SpotifyError::Decode(_) => false,
        _ => true,
    }
}

/// Complete works from the cached album lists only (no network): what the
/// daemon does at startup before a sync.
pub fn complete_from_cache<S: Store + ?Sized>(
    store: &S,
    works: Vec<Work>,
) -> Result<Vec<Work>, SpotifyError> {
    let unavailable = store.spotify_unavailable_tracks()?;
    let works: Vec<_> = works
        .into_iter()
        .filter_map(|work| retain_available(work, &unavailable))
        .collect();
    // Read every album a partly-held work needs in one batch, rather than one
    // store round trip per work: most of a large classical library's works are
    // held in part, so the pool build paid a query each (sp4f.5).
    let cached: HashMap<_, _> = store
        .album_tracks_many(&albums_needing_completion(&works))?
        .into_iter()
        .map(|(uri, album)| (uri, recording::Album::new(album.tracks)))
        .collect();
    Ok(works
        .into_iter()
        .map(|work| {
            let expanded = work
                .album_uri
                .as_deref()
                .filter(|_| work.needs_expansion())
                .and_then(|uri| cached.get(uri))
                .and_then(|album| album.expand(&work, &unavailable));
            expanded.unwrap_or(work)
        })
        .collect())
}

fn retain_available(mut work: Work, unavailable: &HashSet<String>) -> Option<Work> {
    let original_count = work.movements.len();
    work.movements
        .retain(|movement| !unavailable.contains(&movement.track.source_uri));
    if !work.movements.iter().any(|movement| !movement.expanded) {
        return None;
    }
    if work.movements.len() != original_count {
        work = crate::works::build(&work.movements.iter().collect::<Vec<_>>());
        work.completeness = crate::works::Completeness::Partial;
    }
    Some(work)
}

/// The album URIs of the works that need completing, deduplicated: what
/// [`complete_from_cache`] reads from the cache in one batch.
fn albums_needing_completion(works: &[Work]) -> Vec<&str> {
    let mut seen = HashSet::new();
    works
        .iter()
        .filter(|w| w.needs_expansion())
        .filter_map(|w| w.album_uri.as_deref())
        .filter(|uri| seen.insert(*uri))
        .collect()
}

/// An album's whole track list from the Web API, every page, in album
/// order. A known total survives later pages that omit it, and a missing
/// continuation is recovered from the next raw position. Nothing is returned
/// for caching until every page validates. Tracks Sonos can't render are left
/// out only after their raw positions have counted toward coverage.
pub async fn fetch_album_tracks(
    session: &mut Session,
    cx: &Cx,
    album_uri: &str,
) -> Result<Vec<AlbumTrack>, SpotifyError> {
    let id = album_id(album_uri)
        .ok_or_else(|| SpotifyError::Decode(format!("not a Spotify album URI: {album_uri}")))?;
    let endpoints = session.endpoints().clone();
    let mut next = Some(endpoints.album_tracks(id, 0));
    let mut requested = HashSet::new();
    let mut total = None;
    let mut entries = 0usize;
    let mut tracks = Vec::new();
    while let Some(url) = next.take() {
        if requested.len() >= MAX_ALBUM_PAGES {
            return Err(SpotifyError::Decode(
                "album read exceeded its page budget".into(),
            ));
        }
        if !requested.insert(url.clone()) {
            return Err(SpotifyError::Decode(format!("paging loop at {url}")));
        }
        let body = session.get_brief(cx, &url).await?;
        let page = Page::<SimplifiedTrack>::read(&body, &url, &endpoints, total, |offset| {
            endpoints.album_tracks(id, offset)
        })?;
        entries = entries
            .checked_add(page.items.len())
            .filter(|&count| count <= MAX_ALBUM_ENTRIES)
            .ok_or_else(|| SpotifyError::Decode("album read exceeded its entry budget".into()))?;
        total = page.coverage.total;
        tracks.extend(page.items.iter().filter_map(album_track));
        next = page.next;
    }
    tracks.sort_by_key(|t| (t.disc_number, t.track_number));
    Ok(tracks)
}

/// One album-page track as an album-track cache row.
pub(crate) fn album_track(t: &SimplifiedTrack) -> Option<AlbumTrack> {
    renderable(&t.uri, t.is_local, t.is_playable, t.restrictions.is_some()).then(|| AlbumTrack {
        disc_number: t.disc_number.max(1),
        track_number: t.track_number,
        source_uri: t.uri.clone(),
        title: t.name.clone(),
        duration_secs: secs(t.duration_ms),
        explicit: Some(t.explicit),
        artist_ids: crate::client::artist_ids(&t.artists),
    })
}

/// Reconstruct one recording in album order, preserving held tracks and their
/// preferences. A complete album can also confirm an all-liked work or recover
/// missing positions and durations. A saved-album observation already covers
/// its available tracks and is never enlarged from this separate cache.
/// `None` means no change, authoritative saved contents or uncertain identity.
#[must_use]
pub fn expand_work(work: &Work, album: &[AlbumTrack]) -> Option<Work> {
    expand_available_work(work, album, &HashSet::new())
}

fn expand_available_work(
    work: &Work,
    album: &[AlbumTrack],
    unavailable: &HashSet<String>,
) -> Option<Work> {
    if work.has_saved_album_observation() {
        return None;
    }
    recording::Album::new(album).expand(work, unavailable)
}

/// A missing movement, shaped like the work's held one: same composer,
/// work, album and performers; its own title, position and energy.
fn filled_in(template: &ClassicalTrack, t: &AlbumTrack) -> Option<ClassicalTrack> {
    let explicit = t.explicit?;
    let parts = split_title(&t.title);
    let (energy, energy_basis) = energy_from_title(parts.movement, parts.work);
    Some(ClassicalTrack {
        track: Track {
            title: t.title.clone(),
            artist: template.track.artist.clone(),
            album: template.track.album.clone(),
            source_uri: t.source_uri.clone(),
            uri: None,
            duration_secs: t.duration_secs,
        },
        composer: template.composer.clone(),
        composer_key: template.composer_key.clone(),
        lead_artist_id: t.artist_ids.first().and_then(Clone::clone),
        artist_ids: t.artist_ids.iter().filter_map(Clone::clone).collect(),
        known_composer: template.known_composer,
        classical: template.classical,
        period: template.period,
        genres: template.genres.clone(),
        explicit,
        year: template.year,
        taste_pm: 1000,
        work: template.work.clone(),
        work_key: template.work_key.clone(),
        album_key: template.album_key.clone(),
        album_uri: template.album_uri.clone(),
        disc_number: Some(t.disc_number),
        track_number: Some(t.track_number),
        movement: parts.movement.map(str::to_owned),
        energy,
        energy_basis,
        // Neutral: from the album, not the owner's own saving or liking.
        origin: Origin::SavedAlbum,
        expanded: true,
    })
}

#[cfg(test)]
mod tests {
    mod availability;
    mod index;
    mod paging;
    mod recordings;

    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use asupersync::http::Client;
    use fsonos_core::store::MemStore;

    use super::*;
    use crate::classical::CandidatePool;
    use crate::client::{CachedToken, Paging, SCOPE, TokenCache};
    use crate::fake_spotify::{FakeSpotify, config, runtime, scratch_dir};
    use crate::library::LibraryItem;
    use crate::works::{Completeness, group_works, movement_number};

    const ALBUM: &str = "spotify:album:FakeAlbum0000000000009";
    const ADAGIETTO: &str = "spotify:track:FakeMahlerTrack00000004";
    const NOW: i64 = 1_790_035_200;

    /// The one movement Liked Songs holds.
    fn liked(uri: &str, album_uri: &str) -> LibraryItem {
        LibraryItem {
            artist_ids: Vec::new(),
            source_uri: uri.into(),
            title: "Symphony No. 5 in C-Sharp Minor: IV. Adagietto. Sehr langsam".into(),
            artists: vec!["Gustav Mahler".into(), "Test Philharmonic".into()],
            artist_id: None,
            album: Some("Mahler: Symphony No. 5".into()),
            album_uri: Some(album_uri.into()),
            album_artists: vec!["Gustav Mahler".into()],
            disc_number: Some(1),
            track_number: Some(4),
            added_at: Some(NOW),
            genres: Vec::new(),
            release_year: None,
            taste_pm: None,
            label: None,
            duration_secs: Some(604),
            explicit: false,
            origin: Origin::LikedTrack,
        }
    }

    fn works_of(items: &[LibraryItem]) -> Vec<Work> {
        group_works(CandidatePool::build(items).tracks())
    }

    fn fixture_album() -> Vec<AlbumTrack> {
        [
            include_bytes!("../tests/fixtures/album_tracks_page1.json").as_slice(),
            include_bytes!("../tests/fixtures/album_tracks_page2.json").as_slice(),
        ]
        .into_iter()
        .flat_map(|page| Paging::<SimplifiedTrack>::parse(page).unwrap().items)
        .filter_map(|t| album_track(&t))
        .collect()
    }

    #[test]
    fn one_liked_movement_becomes_the_whole_work() {
        let works = works_of(&[liked(ADAGIETTO, ALBUM)]);
        assert_eq!(works.len(), 1);
        let work = &works[0];
        // A lone "IV." is provably partial: the numbering starts late.
        assert_eq!(work.completeness, Completeness::Partial);
        let album = fixture_album();
        assert_eq!(album.len(), 6);

        let full = expand_work(work, &album).unwrap();
        let numerals: Vec<u32> = full
            .movements
            .iter()
            .filter_map(|m| m.movement.as_deref().and_then(movement_number))
            .collect();
        assert_eq!(
            numerals,
            [1, 2, 3, 4, 5],
            "in album order, the song left out"
        );
        assert_eq!(full.completeness, Completeness::Complete);
        assert_eq!(
            (full.work_key.as_str(), full.total_secs),
            (work.work_key.as_str(), 3015)
        );
        // The owner's movement stays liked; the filled-in ones never are.
        assert!(full.is_liked());
        for m in &full.movements {
            let held = m.track.source_uri == ADAGIETTO;
            assert_eq!(m.expanded, !held, "{}", m.track.title);
            assert_eq!(m.origin.is_liked(), held, "{}", m.track.title);
        }
        let finale = full.movements.last().unwrap();
        assert_eq!(finale.composer, "Gustav Mahler");
        assert_eq!(
            finale.track.artist.as_deref(),
            Some("Gustav Mahler; Test Philharmonic")
        );
        assert!(
            finale.energy > full.movements[3].energy,
            "Allegro giocoso over Adagietto"
        );
        assert!(expand_work(&full, &album).is_none(), "nothing left to add");

        assert_eq!(album_id(ALBUM), Some("FakeAlbum0000000000009"));
        for bad in [
            "spotify:track:FakeAlbum0000000000009",
            "spotify:album:",
            "spotify:album:a/b",
        ] {
            assert_eq!(album_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn complete_from_cache_batches_the_album_reads_and_expands() {
        let works = works_of(&[liked(ADAGIETTO, ALBUM)]);
        assert_eq!(works.len(), 1);
        assert!(works[0].needs_expansion());
        // Only the one album a partly-held work needs is selected, once.
        assert_eq!(albums_needing_completion(&works), [ALBUM]);

        let mut store = MemStore::default();
        store
            .save_album_tracks(ALBUM, &fixture_album(), NOW)
            .unwrap();
        let completed = complete_from_cache(&store, works.clone()).unwrap();

        // Byte-identical to expanding each work from its album directly: the
        // batch read changed how many store round trips happen, not the result.
        let direct = expand_work(&works[0], &fixture_album()).unwrap();
        assert_eq!(completed, vec![direct]);
        assert_eq!(completed[0].completeness, Completeness::Complete);
    }

    #[test]
    fn albums_needing_completion_dedupes_and_skips_the_rest() {
        let partial = works_of(&[liked(ADAGIETTO, ALBUM)]).remove(0);
        assert!(partial.needs_expansion());
        let complete = expand_work(&partial, &fixture_album()).unwrap();
        assert!(
            !complete.needs_expansion(),
            "a filled-in work needs no album"
        );
        let mut no_album = partial.clone();
        no_album.album_uri = None;
        // Two partial works share the album (listed once); the complete one and
        // the album-less one contribute nothing.
        let works = vec![partial.clone(), partial, complete, no_album];
        assert_eq!(albums_needing_completion(&works), [ALBUM]);
    }

    #[test]
    fn two_recordings_on_one_album_stay_apart() {
        // The album holds the symphony twice: tracks 1–5 and 6–10, then a song.
        let first: Vec<AlbumTrack> = fixture_album().into_iter().take(5).collect();
        let mut album = first.clone();
        for (number, t) in (6u32..).zip(&first) {
            album.push(AlbumTrack {
                track_number: number,
                source_uri: format!("spotify:track:FakeSecondTake{number:08}"),
                ..t.clone()
            });
        }
        album.extend(fixture_album().into_iter().skip(5));
        let uris = |work: &Work| -> Vec<String> {
            work.movements
                .iter()
                .map(|m| m.track.source_uri.clone())
                .collect()
        };

        // The owner liked the second take's Adagietto: the rest of that take.
        let mut second = liked("spotify:track:FakeSecondTake00000009", ALBUM);
        second.track_number = Some(9);
        let full = expand_work(&works_of(&[second])[0], &album).unwrap();
        let expected: Vec<String> = (6..=10)
            .map(|n| format!("spotify:track:FakeSecondTake{n:08}"))
            .collect();
        assert_eq!(uris(&full), expected);
        assert_eq!(full.completeness, Completeness::Complete);

        // The first take's, under another URI (relinked): found by position,
        // and not doubled.
        let relinked = liked("spotify:track:FakeRelinkedTrack00001", ALBUM);
        let full = expand_work(&works_of(&[relinked])[0], &album).unwrap();
        let mut expected: Vec<String> = first.iter().map(|t| t.source_uri.clone()).collect();
        expected[3] = "spotify:track:FakeRelinkedTrack00001".into();
        assert_eq!(uris(&full), expected);

        // Unnumbered movements split where one repeats.
        let suite = |n: u32, movement: &str| AlbumTrack {
            artist_ids: Vec::new(),
            disc_number: 1,
            track_number: n,
            source_uri: format!("spotify:track:FakeSuite{n:013}"),
            title: format!("Suite in G: {movement}"),
            duration_secs: Some(120),
            explicit: Some(false),
        };
        let album = [
            suite(1, "Prelude"),
            suite(2, "Gigue"),
            suite(3, "Prelude"),
            suite(4, "Gigue"),
        ];
        let mut gigue = liked(
            "spotify:track:FakeSuite0000000000004",
            "spotify:album:FakeSuiteAlbum0000001",
        );
        gigue.title = "Suite in G: Gigue".into();
        gigue.track_number = Some(4);
        let full = expand_work(&works_of(&[gigue])[0], &album).unwrap();
        assert_eq!(
            uris(&full),
            [
                "spotify:track:FakeSuite0000000000003",
                "spotify:track:FakeSuite0000000000004"
            ]
        );
    }

    /// A fake Spotify with a valid cached token, plus where that cache lives.
    fn authorized(name: &str) -> (FakeSpotify, TokenCache, PathBuf) {
        let spotify = FakeSpotify::start();
        {
            let mut fake = spotify.state.lock().unwrap();
            "access-1".clone_into(&mut fake.access);
            "refresh-1".clone_into(&mut fake.refresh);
            fake.rate_limit_albums = 1;
        }
        let data_dir = scratch_dir(name);
        let cache = TokenCache::in_data_dir(&data_dir);
        cache
            .store(&CachedToken {
                access_token: "access-1".into(),
                refresh_token: "refresh-1".into(),
                expires_at: i64::MAX / 2,
                scope: SCOPE.into(),
            })
            .unwrap();
        (spotify, cache, data_dir)
    }

    /// Requests the fake saw whose path contains `path`.
    fn requests(state: &Arc<std::sync::Mutex<crate::fake_spotify::Fake>>, path: &str) -> usize {
        let fake = state.lock().unwrap();
        fake.log.iter().filter(|l| l.contains(path)).count()
    }

    const MISSING: &str = "spotify:album:FakeAlbumMissing000000001";
    const UNPLAYABLE: &str = "spotify:album:FakeAlbumUnplayable001";

    /// Everything one run of the fetch scenario observed.
    struct Outcome {
        works: Vec<Work>,
        first: Expansion,
        first_took: Duration,
        cached: fsonos_core::store::CachedAlbum,
        second: Expansion,
        week_later: Expansion,
        offline: Vec<Work>,
        untouched: Vec<Work>,
        off: Expansion,
        /// Album requests made by the end of each run.
        asked: [usize; 4],
    }

    /// Complete a liked Adagietto (its album readable) and a liked movement
    /// whose album 404s: twice with the API, once a week later, once from the
    /// cache alone, and once with expansion switched off.
    fn fetch_scenario(spotify: &FakeSpotify, cache: TokenCache) -> Outcome {
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        let items = [
            liked(ADAGIETTO, ALBUM),
            liked("spotify:track:FakeElsewhere0000000001", MISSING),
        ];
        runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let mut misses = AlbumMisses::default();
            let config = DjConfig::default();
            let started = Instant::now();
            let (works, first) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &config,
                NOW,
                &mut misses,
            )
            .await;
            let first_took = started.elapsed();
            let asked = || requests(&state, "/v1/albums/");
            let after_first = asked();
            let cached = store.album_tracks(ALBUM).unwrap().unwrap();
            let (_, second) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &config,
                NOW + 3600,
                &mut misses,
            )
            .await;
            let after_second = asked();
            let (_, week_later) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &config,
                NOW + MISS_RETRY_SECS,
                &mut misses,
            )
            .await;
            let after_week = asked();
            let offline = complete_from_cache(&store, works_of(&items)).unwrap();
            let disabled = DjConfig {
                expand_partial_works: false,
                ..DjConfig::default()
            };
            let (untouched, off) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &disabled,
                NOW,
                &mut AlbumMisses::default(),
            )
            .await;
            Outcome {
                works,
                first,
                first_took,
                cached,
                second,
                week_later,
                offline,
                untouched,
                off,
                asked: [after_first, after_second, after_week, asked()],
            }
        })
    }

    #[test]
    fn albums_are_read_through_429_and_paging_then_revalidated_weekly() {
        let (spotify, cache, data_dir) = authorized("expand-fetch");
        let run = fetch_scenario(&spotify, cache);

        // A 429 (waited out), the Mahler album's two pages, the missing 404.
        assert_eq!(run.asked[0], 4);
        assert!(
            run.first_took >= Duration::from_secs(1),
            "waited out Retry-After: {:?}",
            run.first_took
        );
        assert_eq!((run.first.completed, run.first.fetched), (1, 1));
        assert_eq!(run.first.failed.len(), 1, "the missing album is reported");
        let (album, why) = &run.first.failed[0];
        assert!(album == MISSING && why.contains("404"), "{why}");
        assert_eq!(run.first.halted, None, "a 404 is that album's alone");
        assert_eq!((run.cached.tracks.len(), run.cached.fetched_at), (6, NOW));
        let mahler = run
            .works
            .iter()
            .find(|w| w.album_uri.as_deref() == Some(ALBUM))
            .unwrap();
        assert_eq!(
            (mahler.movements.len(), mahler.completeness),
            (5, Completeness::Complete)
        );
        let elsewhere = run
            .works
            .iter()
            .find(|w| w.album_uri.as_deref() == Some(MISSING))
            .unwrap();
        assert_eq!(
            elsewhere.movements.len(),
            1,
            "an unreadable album's work plays as held"
        );

        // A fresh cache makes no requests. After a week both its positive
        // observation and the missing album need revalidation.
        assert_eq!((run.second.completed, run.second.fetched), (1, 0));
        assert_eq!((run.second.skipped, run.second.failed.len()), (1, 0));
        assert_eq!(run.asked[1], 4);
        assert_eq!(run.asked[2], 7);
        assert_eq!(run.week_later.fetched, 1);
        assert_eq!(
            (run.week_later.skipped, run.week_later.failed.len()),
            (0, 1)
        );
        assert!(
            run.offline.iter().any(|w| w.movements.len() == 5),
            "the cache serves startup"
        );
        assert!(run.untouched.iter().all(|w| w.movements.len() == 1));
        assert_eq!(
            (run.off, run.asked[3]),
            (Expansion::default(), 7),
            "off reads nothing"
        );

        spotify.stop();
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn a_normal_album_read_refreshes_legacy_content_flags() {
        let (spotify, cache, data_dir) = authorized("expand-legacy-content-flags");
        spotify.state.lock().unwrap().rate_limit_albums = 0;
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        runtime().block_on(async move {
            let cx = Cx::current().unwrap();
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let mut legacy = fixture_album();
            for track in &mut legacy {
                track.explicit = None;
            }
            store.save_album_tracks(ALBUM, &legacy, NOW - 1).unwrap();
            let (works, report) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&[liked(ADAGIETTO, ALBUM)]),
                &DjConfig::default(),
                NOW,
                &mut AlbumMisses::default(),
            )
            .await;
            assert_eq!((report.completed, report.fetched), (1, 1));
            assert_eq!(requests(&state, "/v1/albums/"), 2);
            assert_eq!(works[0].movements.len(), 5);
            assert!(
                store
                    .album_tracks(ALBUM)
                    .unwrap()
                    .unwrap()
                    .tracks
                    .iter()
                    .all(|track| track.explicit == Some(false))
            );
        });
        spotify.stop();
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn a_missing_album_waits_its_week_across_runs_through_the_store() {
        let (spotify, cache, data_dir) = authorized("expand-misses");
        spotify.state.lock().unwrap().rate_limit_albums = 0;
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        let items = [liked("spotify:track:FakeElsewhere0000000001", MISSING)];
        let (asked, kept) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let config = DjConfig::default();
            let mut asked = Vec::new();
            // Each run starts afresh, like a restarted daemon: only the
            // store remembers.
            for now in [NOW, NOW + 3600, NOW + MISS_RETRY_SECS] {
                let mut misses = AlbumMisses::load(&store, now).unwrap();
                let _ = complete_works(
                    &mut session,
                    &cx,
                    &mut store,
                    works_of(&items),
                    &config,
                    now,
                    &mut misses,
                )
                .await;
                misses.save(&mut store, now).unwrap();
                asked.push(requests(&state, "/v1/albums/"));
            }
            (asked, store.album_misses().unwrap())
        });
        spotify.stop();

        assert_eq!(asked, [1, 1, 2], "asked, left alone, asked a week on");
        assert_eq!(kept, [(MISSING.to_owned(), NOW + 2 * MISS_RETRY_SECS)]);
        // A kept miss whose week is over is dropped on the way in and out.
        let mut store = MemStore::default();
        store
            .save_album_misses(&[(MISSING.to_owned(), NOW), (ALBUM.to_owned(), NOW + 1)])
            .unwrap();
        let loaded = AlbumMisses::load(&store, NOW).unwrap();
        assert_eq!(loaded.len(), 1);
        loaded.save(&mut store, NOW + 1).unwrap();
        assert!(store.album_misses().unwrap().is_empty());
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn a_rate_limit_stops_the_run_and_unplayable_albums_wait() {
        let (spotify, cache, data_dir) = authorized("expand-halt");
        // One more 429 than a request waits out.
        spotify.state.lock().unwrap().rate_limit_albums = 4;
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);
        let items = [
            liked(ADAGIETTO, ALBUM),
            liked("spotify:track:FakeElsewhere0000000001", MISSING),
            liked("spotify:track:FakeUnplayable00000001", UNPLAYABLE),
        ];
        let (stopped, took, asked, next, misses) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            let mut misses = AlbumMisses::default();
            let config = DjConfig::default();
            let started = Instant::now();
            let (works, stopped) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &config,
                NOW,
                &mut misses,
            )
            .await;
            let took = started.elapsed();
            assert!(works.iter().all(|w| w.movements.len() == 1), "all held");
            assert!(misses.is_empty(), "a rate limit is no album's fault");
            let asked = requests(&state, "/v1/albums/");
            let (_, next) = complete_works(
                &mut session,
                &cx,
                &mut store,
                works_of(&items),
                &config,
                NOW + 60,
                &mut misses,
            )
            .await;
            (stopped, took, asked, next, misses)
        });

        // Whichever album came first used up its waits; no other was asked.
        assert_eq!(asked, 4);
        assert!(took >= Duration::from_secs(3), "three waits: {took:?}");
        assert!(
            stopped
                .halted
                .as_deref()
                .is_some_and(|why| why.contains("429")),
            "{stopped:?}"
        );
        assert_eq!(
            (stopped.completed, stopped.fetched, stopped.failed.len()),
            (0, 0, 0)
        );

        // Next run everything is tried: the Adagietto completes, the missing
        // and the unplayable albums are reported and remembered.
        assert_eq!((next.completed, next.fetched, next.halted), (1, 1, None));
        let mut failed = next.failed.clone();
        failed.sort();
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(
            failed[0].0 == MISSING && failed[0].1.contains("404"),
            "{failed:?}"
        );
        assert_eq!(
            failed[1],
            (UNPLAYABLE.to_owned(), "no playable tracks".to_owned())
        );
        assert_eq!(misses.len(), 2, "both wait a week");

        // What stops a run, and what is one album's problem.
        assert!(halts(&SpotifyError::Http("connection refused".into())));
        assert!(halts(&SpotifyError::Api {
            status: 503,
            body: String::new()
        }));
        assert!(!halts(&SpotifyError::Api {
            status: 404,
            body: String::new()
        }));
        assert!(!halts(&SpotifyError::Decode("paging loop".into())));

        spotify.stop();
        std::fs::remove_dir_all(&data_dir).unwrap();
    }
}
