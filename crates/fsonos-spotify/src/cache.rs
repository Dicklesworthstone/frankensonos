//! The library cache: the owner's Spotify library persisted in the store's
//! `spotify_library` table, so the DJ starts from disk instead of a full
//! re-read. [`sync_library`] reads the library and writes it, and caches
//! the album track lists that complete partly-held works;
//! [`works_from_store`] rebuilds the DJ's works from the cache, no network
//! needed ([`pool_from_store`] is its track-level half).
//!
//! Read-only on the Spotify side: syncing never starts playback or changes
//! the owner's library.
//!
//! A row's `candidate` flag marks a track the DJ may play: in the owner's
//! library now, in any genre (an explicit one too, flagged: the owner's
//! preferences decide those). Rows cached before candidacy was recorded
//! keep their old meaning, where `is_classical` marked the candidates
//! ([`LibraryEntry::is_candidate`]). The cache also keeps each track's genre
//! tags, release year and explicit flag, so the DJ's genre and decade
//! steering and the explicit preference work from it.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use asupersync::Cx;
use fsonos_core::store::{
    CachedPlaylist, LibraryEntry, LibraryOrigin, SpotifyAvailability, SpotifyLibraryOwner, Store,
};

use crate::SpotifyError;
use crate::classical::{CandidatePool, ClassicalTrack};
use crate::dj::WorkPool;
use crate::expand::{Expansion, complete_from_cache};
use crate::genres::{GenreRead, tag_genres};
use crate::library::{ARTIST_SEPARATOR, LibraryItem, Origin, merge_duplicates, split_artists};
use crate::session::Session;
use crate::taste::{
    FollowedArtistContinuation, PlaylistContinuation, Taste, TasteRead, read_taste_for_owner,
};

mod albums;
#[cfg(test)]
mod artist_credit_tests;
mod artists;
mod followed;
#[cfg(test)]
mod genre_cache_tests;
mod genre_completion;
mod playlists;
#[cfg(test)]
mod publication_tests;
mod saved;
pub use crate::library::{SavedLibraryPhase, SavedLibraryProgress};
pub use crate::taste::{
    ARTIST_DISCOVERY_MAX_AGE_SECS, ARTIST_DISCOVERY_MAX_ARTISTS, ARTIST_DISCOVERY_MAX_BYTES,
    ARTIST_SAMPLE_BUDGET, ArtistContinuation,
};
use crate::works::group_works;
pub use albums::{ALBUM_PAGE_BUDGET, AlbumContinuation, continue_albums};
pub use artists::continue_artist_samples;
pub use followed::continue_followed_artists;
pub use genre_completion::{GENRE_READ_BUDGET, GenreContinuation, continue_genres};
pub use playlists::{continue_playlists, continue_playlists_with_albums};
pub use saved::SAVED_LIBRARY_PAGE_BUDGET;

/// What one sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LibrarySync {
    /// Distinct tracks read from Spotify.
    pub tracks: usize,
    /// Of those, DJ candidates: the DJ's pool, in any genre (explicit
    /// tracks left out).
    pub candidates: usize,
    /// Of the candidates, how many are classical (played as whole works).
    pub classical: usize,
    /// Cached candidates no longer in the library, now retired.
    pub retired: usize,
}

/// A completed library write plus best-effort enrichment progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySyncDetailed {
    pub library: LibrarySync,
    pub genres: GenreRead,
    /// Missing artist tags for a separate bounded, owner-scoped continuation.
    pub genre_continuation: GenreContinuation,
    /// Unfinished owner-scoped playlist work and the server's remaining cooldown.
    pub playlists: PlaylistContinuation,
    /// Account-bound followed-artist directory intake and verification.
    pub followed_artists: FollowedArtistContinuation,
    /// Finite samples remaining from the last accepted full read's artist cohort.
    pub artist_samples: ArtistContinuation,
    /// Missing whole-work album lists for a separate bounded continuation.
    pub albums: AlbumContinuation,
    /// What the best-effort reads couldn't read this time, a sentence each
    /// ([`sync_notes`]); empty when they read everything.
    pub notes: Vec<String>,
}

/// One full-refresh attempt, including durable intake progress when it pauses
/// or fails. The report has no personal library payload or token material.
#[derive(Debug)]
pub struct LibrarySyncAttempt {
    pub result: Result<LibrarySyncDetailed, SpotifyError>,
    /// Last successfully saved essential-read checkpoint observed by this
    /// attempt. None replaces a prior report only when progress_observed is
    /// true: publication or an ownership conflict has cleared the retained work.
    pub progress: Option<SavedLibraryProgress>,
    /// Whether this attempt observed retained progress or definitively cleared
    /// it. False means it failed before observing the private checkpoint: keep
    /// the previous compact report rather than interpreting None as a reset.
    /// This control signal is not part of public status or persisted metadata.
    pub progress_observed: bool,
}

/// Read the owner's whole library from Spotify, add and weigh what their
/// other taste signals name ([`crate::taste::read_taste`], as far as the grant allows),
/// tag it all with its artists' genres ([`tag_genres`], guessed where they
/// have none: [`crate::genre_guess`]), and write it to the
/// store. The taste and genre reads are best effort (a halted read resumes
/// next sync); personal projections are written only after the essential
/// library read completes. Validated page progress is retained privately.
pub async fn sync_library<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
) -> Result<LibrarySync, SpotifyError> {
    Ok(sync_library_detailed(session, cx, store).await?.library)
}

/// A library sync that also reports unfinished artist-genre enrichment.
pub async fn sync_library_detailed<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
) -> Result<LibrarySyncDetailed, SpotifyError> {
    sync_library_attempt(session, cx, store).await.result
}

/// Refresh saved music while resuming the scheduler's existing album work.
/// Album enrichment spends at most [`ALBUM_PAGE_BUDGET`] requests after the
/// library is accepted; its returned checkpoint belongs to the same owner.
pub async fn sync_library_detailed_with_albums<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    previous_albums: Option<&AlbumContinuation>,
) -> Result<LibrarySyncDetailed, SpotifyError> {
    sync_library_attempt_with_albums(session, cx, store, previous_albums)
        .await
        .result
}

/// Read the library with a compact durable report even when no full result can
/// be published yet. Status callers should persist this report once per attempt
/// rather than reopen and parse the private saved-library checkpoint.
pub async fn sync_library_attempt<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
) -> LibrarySyncAttempt {
    sync_library_attempt_with_albums(session, cx, store, None).await
}

/// Observe essential intake and resume previously retained album pages in the
/// same bounded full-refresh attempt.
pub async fn sync_library_attempt_with_albums<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    previous_albums: Option<&AlbumContinuation>,
) -> LibrarySyncAttempt {
    attempt_library_pass(
        session,
        cx,
        store,
        SAVED_LIBRARY_PAGE_BUDGET,
        previous_albums,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn sync_library_attempt_with_budget<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    page_budget: usize,
) -> LibrarySyncAttempt {
    attempt_library_pass(session, cx, store, page_budget, None).await
}

async fn attempt_library_pass<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    page_budget: usize,
    previous_albums: Option<&AlbumContinuation>,
) -> LibrarySyncAttempt {
    let mut progress = saved::Observation::default();
    let result = sync_library_observed(
        session,
        cx,
        store,
        page_budget,
        &mut progress,
        previous_albums,
    )
    .await;
    if result.is_ok() {
        progress.clear();
    } else if let Some(saved) = &progress.progress
        && let Ok(current) = store.spotify_library_owner()
        && (current.as_ref().map(|owner| owner.owner_id.as_str()) != saved.base_owner.as_deref()
            || current.as_ref().map(|owner| owner.generation) != saved.base_generation)
    {
        // A different adoption owns the cache now. Historical counts from a
        // losing reader must not appear to be that account's resumable work.
        progress.clear();
    }
    LibrarySyncAttempt {
        result,
        progress: progress.progress,
        progress_observed: progress.observed,
    }
}

#[cfg(test)]
pub(crate) async fn sync_library_pass<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    page_budget: usize,
) -> Result<LibrarySyncDetailed, SpotifyError> {
    sync_library_attempt_with_budget(session, cx, store, page_budget)
        .await
        .result
}

async fn sync_library_observed<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    page_budget: usize,
    progress: &mut saved::Observation,
    previous_albums: Option<&AlbumContinuation>,
) -> Result<LibrarySyncDetailed, SpotifyError> {
    let owner = session.read_owner(cx).await?;
    let base = store.spotify_library_owner()?;
    let saved = saved::read(
        session,
        cx,
        store,
        &owner,
        base.as_ref(),
        page_budget,
        progress,
    )
    .await?;
    let mut items = saved.items;
    // No ownership change, retirement or publication before the essential
    // saved-library read succeeds. Adoption and retiring the prior owner's
    // candidates are atomic, so a crash cannot label old music as the new
    // owner's cache. An unowned legacy cache needs the same fresh proof.
    // A newer lightweight recent publication must survive this full snapshot.
    // This scoped receipt is unaffected by our own optional genre writes.
    let recent_revision = store.spotify_recent_revision()?;
    let previous = store.library()?;
    let adoption_revision = store.library_catalog_revision()?;
    let Some((receipt, changed_owner)) =
        store.adopt_spotify_library_from_progress(&owner, base.as_ref(), &saved.proof)?
    else {
        progress.clear();
        return Err(saved::changed());
    };
    if let Some(progress) = &mut progress.progress {
        // Adoption atomically moves the same retained proof to this receipt.
        progress.base_owner = Some(receipt.owner_id.clone());
        progress.base_generation = Some(receipt.generation);
    }
    let album_availability_revision = if changed_owner {
        // Built-in stores advance the catalog exactly once during adoption.
        // Derive that receipt from before adoption: sampling afterwards could
        // silently include another process's newer album observation.
        adoption_revision.and_then(|revision| revision.checked_add(1))
    } else {
        saved.catalog_revision
    };
    // A failed or missing playlist read still needs to notice another pass's
    // publication after this full pass snapshots retained taste candidates.
    let playlist_base = store.spotify_playlist_directory(&receipt)?;
    let artist_base = store.spotify_artist_discovery(&receipt)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let (mut taste, mut read) = read_taste_for_owner(
        session,
        cx,
        store,
        &items,
        now,
        Some(&receipt),
        artist_base.as_deref(),
        saved.unavailable_albums.is_empty(),
    )
    .await;
    if read.unavailable_overflow {
        return Err(SpotifyError::Decode(
            "unavailable-track evidence exceeded its 10,000-identity limit; the library refresh was not published".into(),
        ));
    }
    if read.available_overflow {
        return Err(SpotifyError::Decode(
            "playable-track evidence exceeded its 100,000-identity limit; the library refresh was not published".into(),
        ));
    }
    let availability_revision = store.library_catalog_revision()?;
    let pending_denials = taste.pending_playlist_denials(availability_revision)?;
    let mut availability = availability_for_read(
        &items,
        &saved.unavailable,
        &read,
        &pending_denials,
        availability_revision,
    );
    availability.expected_recent_revision = recent_revision;
    // Retire obsolete whole-work lists in the same exact-proof transaction as
    // this saved snapshot. Album absence does not deny independently held
    // tracks, but an older completion cache must not restore its stale prefix.
    if !saved.unavailable_albums.is_empty() {
        availability.expected_revision = Some(album_availability_revision.ok_or_else(|| {
            fsonos_core::store::StoreError::Backend(
                "album availability cannot be published without a catalog receipt".into(),
            )
        })?);
    }
    availability.unavailable_albums = saved
        .unavailable_albums
        .into_iter()
        .map(|uri| (uri, now.saturating_add(crate::expand::MISS_RETRY_SECS)))
        .collect();
    let mut unavailable = store.spotify_unavailable_tracks()?;
    for uri in &availability.available {
        unavailable.remove(uri);
    }
    unavailable.extend(availability.unavailable.iter().cloned());
    items.extend(
        taste
            .tracks
            .iter()
            .filter(|item| !read.unavailable.contains(&item.source_uri))
            .cloned(),
    );
    retain_unread_taste(store, &mut items, &taste, &read)?;
    // Cached fallback and reused playlist proofs are useful music metadata,
    // but neither can revoke a provider denial accepted by an earlier read.
    items.retain(|item| !unavailable.contains(&item.source_uri));
    taste.weigh(&mut items);
    let genres = if availability.expected_revision.is_none() {
        tag_genres(session, cx, store, &mut items, now).await
    } else {
        // Optional catalog writes would invalidate this pass's negative
        // album or retained playlist evidence. Reuse known tags; the normal
        // genre continuation fills the remainder after the essential snapshot
        // has committed under its original catalog receipt.
        let cached = crate::genres::cached_genres(store, &items);
        crate::genres::apply_genres(&cached, &mut items);
        GenreRead {
            cached: cached.cached.len(),
            failed: cached.failed.into_iter().collect(),
            ..GenreRead::default()
        }
    };
    // Songs whose artists carry no tags get the best guess there is: what
    // the owner's playlists call them first.
    taste.name_genres(&mut items);
    crate::genre_guess::fill(&mut items);
    let Some(mut report) = publish_saved_library(
        store,
        &receipt,
        &saved.proof,
        &items,
        &mut taste,
        playlist_base.as_deref(),
        artist_base.as_deref(),
        &availability,
    )?
    else {
        if store
            .spotify_library_progress(&owner, Some(&receipt))?
            .as_deref()
            != Some(saved.proof.as_str())
        {
            progress.clear();
        }
        return Err(fsonos_core::store::StoreError::Backend(
            "the Spotify account or accepted library/playlist read changed during this refresh; refresh again".into(),
        ).into());
    };
    // Publication consumed the retained proof. Later optional enrichment errors
    // must not advertise these already accepted pages as resumable intake.
    progress.clear();
    if changed_owner {
        // Adoption retires everything before the new read is published;
        // report only prior candidates absent from this accepted library.
        let accepted: HashSet<&str> = items.iter().map(|item| item.source_uri.as_str()).collect();
        report.retired = previous
            .iter()
            .filter(|entry| {
                entry.is_candidate() && !accepted.contains(entry.track.source_uri.as_str())
            })
            .count();
    }
    acknowledge_playlists(&taste, &mut read.continuation);
    if !read.incomplete() && read.continuation.pending == 0 && read.continuation.limited == 0 {
        crate::taste::finish_reconciliation(store, &receipt, taste.directory.as_ref())?;
        if crate::taste::finish_followed_reconciliation(store, &receipt, taste.followed.as_ref())? {
            read.followed_continuation.pending = false;
        }
    }
    finish_full_publication(
        session,
        cx,
        store,
        &receipt,
        previous_albums,
        report,
        read,
        genres,
        now,
    )
    .await
}

fn availability_for_read(
    saved: &[LibraryItem],
    saved_unavailable: &[String],
    read: &TasteRead,
    pending_denials: &[String],
    revision: Option<u64>,
) -> SpotifyAvailability {
    let saved: HashSet<String> = saved.iter().map(|item| item.source_uri.clone()).collect();
    let mut unavailable: HashSet<String> = saved_unavailable
        .iter()
        .chain(&read.unavailable)
        // Preserve the existing priority of fresh saved music over an
        // optional source's contradictory availability response.
        .filter(|uri| !saved.contains(*uri))
        .cloned()
        .collect();
    let available: HashSet<String> = saved
        .into_iter()
        .chain(read.available.iter().cloned())
        .filter(|uri| !unavailable.contains(uri))
        .collect();
    // Retained windows can supply denials after interruption, but fresh
    // observations take precedence. Any denial relying only on an older
    // window keeps its original catalog fence through the final transaction.
    let retained: Vec<_> = pending_denials
        .iter()
        .filter(|uri| !available.contains(*uri) && !unavailable.contains(*uri))
        .cloned()
        .collect();
    let expected_revision = if retained.is_empty() { None } else { revision };
    unavailable.extend(retained);
    SpotifyAvailability {
        available: available.into_iter().collect(),
        unavailable: unavailable.into_iter().collect(),
        unavailable_albums: Vec::new(),
        expected_revision,
        expected_recent_revision: None,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the accepted full read and its bounded enrichment share one ownership receipt"
)]
async fn finish_full_publication<S: Store + ?Sized>(
    session: &mut Session,
    cx: &Cx,
    store: &mut S,
    receipt: &SpotifyLibraryOwner,
    previous_albums: Option<&AlbumContinuation>,
    report: LibrarySync,
    read: TasteRead,
    genres: GenreRead,
    now: i64,
) -> Result<LibrarySyncDetailed, SpotifyError> {
    let mut notes = sync_notes(&read, &genres, &Expansion::default());
    let completion =
        albums::complete_verified(session, cx, store, receipt, previous_albums, &mut notes).await?;
    let mut genre_continuation = genre_completion::status(store, receipt, now)?;
    if !genre_continuation.requires_refresh {
        genre_continuation.completed = genres.fetched;
    }
    genre_continuation.retry_after_secs = session.retry_after_secs();
    let mut playlists = read.continuation;
    playlists.retry_after_secs = session.retry_after_secs();
    let mut followed_artists = read.followed_continuation;
    followed_artists.retry_after_secs = session.retry_after_secs();
    let mut artist_samples = artists::status(store, receipt, now)?;
    artist_samples.attempted = read.artist_reads;
    artist_samples.retry_after_secs = session.retry_after_secs();
    if artist_samples.limited {
        notes.push(
            "artist sampling reached its private metadata limit; automatic samples are stopped"
                .into(),
        );
    }
    Ok(LibrarySyncDetailed {
        library: report,
        genres,
        genre_continuation,
        playlists,
        followed_artists,
        artist_samples,
        albums: completion,
        notes,
    })
}

fn retain_unread_taste<S: Store + ?Sized>(
    store: &S,
    items: &mut Vec<LibraryItem>,
    taste: &Taste,
    read: &TasteRead,
) -> Result<(), SpotifyError> {
    if read.incomplete() {
        // An unfinished read keeps what the last one found: every track's
        // weight, and the taste-only tracks (not retired for being missed).
        let cached = store.library()?;
        let weights: HashMap<&str, u32> = cached
            .iter()
            .filter_map(|e| Some((e.track.source_uri.as_str(), e.taste_weight?)))
            .collect();
        for item in items.iter_mut() {
            if item.taste_pm.is_none() {
                item.taste_pm = weights.get(item.source_uri.as_str()).copied();
            }
        }
        items.extend(
            cached
                .iter()
                .filter(|e| e.origin == LibraryOrigin::Taste && e.is_candidate())
                .filter(|e| !read.unavailable.contains(&e.track.source_uri))
                .map(from_entry),
        );
    } else if !taste.artists_unread.is_empty() {
        // Keep cached music credited to an unread artist, including a guest
        // credit: catalog samples can contain shared releases. Preserve the
        // actual lead artist and all other metadata in the cached item.
        let cached = store.library()?;
        let unread_ids: HashSet<&str> = taste
            .artists_unread_ids
            .iter()
            .map(String::as_str)
            .collect();
        let unread_names: HashSet<&str> = taste.artists_unread.iter().map(String::as_str).collect();
        items.extend(
            cached
                .iter()
                .filter(|e| e.origin == LibraryOrigin::Taste && e.is_candidate())
                .filter(|e| !read.unavailable.contains(&e.track.source_uri))
                .filter(|e| credited_to_unread(e, &unread_ids, &unread_names))
                .map(from_entry),
        );
    }
    Ok(())
}

fn credited_to_unread(
    entry: &LibraryEntry,
    unread_ids: &HashSet<&str>,
    unread_names: &HashSet<&str>,
) -> bool {
    if entry
        .artist_id
        .as_deref()
        .into_iter()
        .chain(entry.artist_ids.iter().filter_map(Option::as_deref))
        .any(|id| unread_ids.contains(id))
    {
        return true;
    }
    let names = entry.track.artist.as_deref().map_or_default(split_artists);
    // Name fallback is only for genuinely unknown credits. A known guest ID
    // cannot inherit another artist's failed read merely because names match.
    let aligned = entry.artist_ids.is_empty() || entry.artist_ids.len() == names.len();
    aligned
        && names.iter().enumerate().any(|(index, name)| {
            let id = entry
                .artist_ids
                .get(index)
                .and_then(Option::as_deref)
                .or_else(|| (index == 0).then_some(entry.artist_id.as_deref()).flatten());
            id.is_none() && unread_names.contains(name.to_lowercase().as_str())
        })
}

fn acknowledge_playlists(taste: &Taste, continuation: &mut PlaylistContinuation) {
    for observation in &taste.playlist_contents {
        if !observation.failed && !observation.applied && observation.progress.is_some() {
            let complete = observation.contents.complete;
            let limited = !complete
                && observation.contents.examined >= fsonos_core::store::MAX_PLAYLIST_ENTRIES;
            continuation.pending = continuation
                .pending
                .saturating_sub(usize::from(complete || limited));
            continuation.limited += usize::from(limited);
        }
    }
}

fn playlist_publication<S: Store + ?Sized>(
    store: &S,
    taste: &Taste,
) -> Result<Vec<CachedPlaylist>, SpotifyError> {
    let mut contents = Vec::new();
    for observation in &taste.playlist_contents {
        // Private progress is snapshot fenced. Keep a complete observation
        // until its whole replacement is ready; a failed refresh likewise
        // leaves any prior public evidence unchanged.
        let previous = store.playlist_contents(&observation.contents.playlist_uri)?;
        if previous.as_ref().is_some_and(|previous| {
            observation.failed || (previous.complete && !observation.contents.complete)
        }) {
            continue;
        }
        contents.push(observation.contents.clone());
    }
    Ok(contents)
}

/// All personal projections use the same adoption receipt. Reads and network
/// requests may span another process's account switch; none of their prepared
/// candidates, weights or observations may be published after that switch.
#[allow(
    clippy::too_many_arguments,
    reason = "all accepted projections share one saved-read receipt"
)]
fn publish_saved_library<S: Store + ?Sized>(
    store: &mut S,
    owner: &SpotifyLibraryOwner,
    proof: &str,
    items: &[LibraryItem],
    taste: &mut Taste,
    playlist_base: Option<&str>,
    artist_base: Option<&str>,
    availability: &SpotifyAvailability,
) -> Result<Option<LibrarySync>, SpotifyError> {
    let prepared = prepare_library_publication(store, items, taste)?;
    let (fence, directory) = crate::taste::prepare_playlist_publication(
        owner,
        taste.directory.as_ref(),
        playlist_base,
        &taste.playlist_contents,
    )?;
    let artist_fence = crate::taste::prepare_artist_publication(
        artist_base,
        taste.artist_cursor.as_deref(),
        taste.artist_cohort.as_ref(),
    )?;
    if store.publish_spotify_library_from_progress(
        owner,
        proof,
        &prepared.entries,
        taste.playlists.as_deref(),
        &prepared.contents,
        taste.heard.as_deref(),
        Some(&fence),
        Some(&artist_fence),
        Some(availability),
    )? {
        taste.directory = directory;
        Ok(Some(prepared.report))
    } else {
        Ok(None)
    }
}

struct LibraryPublication {
    entries: Vec<LibraryEntry>,
    contents: Vec<CachedPlaylist>,
    report: LibrarySync,
}

fn prepare_library_publication<S: Store + ?Sized>(
    store: &S,
    items: &[LibraryItem],
    taste: &Taste,
) -> Result<LibraryPublication, SpotifyError> {
    let (entries, report) = library_projection(store, items)?;
    Ok(LibraryPublication {
        entries,
        contents: playlist_publication(store, taste)?,
        report,
    })
}

/// What a sync's best-effort reads couldn't read, a sentence each: the
/// taste signals the grant lacks or that failed, reads that stopped early,
/// artists' genres left for the next sync, and artists or albums that
/// couldn't be read. Empty when they read everything.
fn sync_notes(taste: &TasteRead, genres: &GenreRead, albums: &Expansion) -> Vec<String> {
    let mut notes = Vec::new();
    if !taste.missing_scopes.is_empty() {
        notes.push(format!(
            "the Spotify grant lacks {}, so those taste signals weren't read",
            taste.missing_scopes.join(", ")
        ));
    }
    if !taste.failed.is_empty() {
        let failed: Vec<String> = taste
            .failed
            .iter()
            .map(|(what, why)| format!("{what} ({why})"))
            .collect();
        notes.push(format!("taste signals not read: {}", failed.join(", ")));
    }
    if let Some(why) = &taste.artist_tracks_unread {
        notes.push(format!("artist tracks not read ({why})"));
    }
    let stopped = |what: &str, why: Option<&String>| {
        why.map(|why| format!("the {what} read stopped early ({why})"))
    };
    notes.extend(stopped("taste", taste.halted.as_ref()));
    if genres.deferred > 0 {
        notes.push(format!(
            "{} artists' genres wait for the next sync",
            genres.deferred
        ));
    }
    notes.extend(unread("artist's genres", "artists' genres", &genres.failed));
    notes.extend(stopped("genre", genres.halted.as_ref()));
    notes.extend(unread("album", "albums", &albums.failed));
    notes.extend(stopped("album", albums.halted.as_ref()));
    notes
}

/// `n <things> couldn't be read`, with the first reason, when any couldn't.
fn unread(one: &str, many: &str, failed: &[(String, String)]) -> Option<String> {
    let (_, why) = failed.first()?;
    Some(match failed.len() {
        1 => format!("1 {one} couldn't be read ({why})"),
        n => format!("{n} {many} couldn't be read (the first: {why})"),
    })
}

/// Write a *complete* library read to the store. Tracks the owner has since
/// un-saved stay cached but stop being DJ candidates, so the DJ never plays
/// them; a partial read would wrongly retire whatever it missed.
pub fn apply_library_read<S: Store + ?Sized>(
    store: &mut S,
    items: &[LibraryItem],
) -> Result<LibrarySync, SpotifyError> {
    let (entries, report) = library_projection(store, items)?;
    store.upsert_library(&entries)?;
    Ok(report)
}

fn library_projection<S: Store + ?Sized>(
    store: &S,
    items: &[LibraryItem],
) -> Result<(Vec<LibraryEntry>, LibrarySync), SpotifyError> {
    let items = merge_duplicates(items);
    let pool = CandidatePool::build(&items);
    let mut entries: Vec<LibraryEntry> = items
        .iter()
        .map(|item| to_entry(item, pool.get(&item.source_uri)))
        .collect();
    let read: HashSet<&str> = items.iter().map(|i| i.source_uri.as_str()).collect();
    let mut retired = 0;
    for mut cached in store.library()? {
        if cached.is_candidate() && !read.contains(cached.track.source_uri.as_str()) {
            cached.candidate = Some(false);
            entries.push(cached);
            retired += 1;
        }
    }
    let clean = || pool.tracks().iter().filter(|t| !t.explicit);
    Ok((
        entries,
        LibrarySync {
            tracks: items.len(),
            candidates: clean().count(),
            classical: clean().filter(|t| t.classical).count(),
            retired,
        },
    ))
}

/// The DJ's pool from the cache's candidate rows, in any genre. Which of
/// them are classical is judged again from the cached titles, credits,
/// albums and genres (the cache keeps no label), as [`CandidatePool::build`]
/// does. Artist tags accepted by a later enrichment pass are overlaid without
/// rewriting the personal library or losing its other genre evidence.
pub fn pool_from_store<S: Store + ?Sized>(store: &S) -> Result<CandidatePool, SpotifyError> {
    let items = playlists::candidate_items(store)?;
    Ok(CandidatePool::build(&items))
}

/// The DJ's works from the cache: the candidate pool grouped into works,
/// with partly-held works completed from the album track lists the store has
/// cached (a sync fills that cache). No network: what the daemon builds its
/// DJ from.
pub fn works_from_store<S: Store + ?Sized>(store: &S) -> Result<WorkPool, SpotifyError> {
    let works = group_works(pool_from_store(store)?.tracks());
    Ok(WorkPool::from_works(complete_from_cache(store, works)?))
}

/// A library item as a cache row. `candidate` is the item's analysis when
/// the DJ may play it; it marks the row a candidate, stamps its work key,
/// and says whether it was judged classical.
#[must_use]
pub fn to_entry(item: &LibraryItem, candidate: Option<&ClassicalTrack>) -> LibraryEntry {
    LibraryEntry {
        track: item.to_track(),
        is_classical: candidate.is_some_and(|t| t.classical),
        added: item.added_at.unwrap_or(0),
        album_uri: item.album_uri.clone(),
        artist_id: item.artist_id.clone(),
        artist_ids: item.artist_ids.clone(),
        album_artists: (!item.album_artists.is_empty())
            .then(|| item.album_artists.join(ARTIST_SEPARATOR)),
        origin: match item.origin {
            Origin::SavedAlbum => LibraryOrigin::SavedAlbum,
            Origin::LikedTrack => LibraryOrigin::LikedTrack,
            Origin::Both => LibraryOrigin::Both,
            Origin::Taste => LibraryOrigin::Taste,
        },
        disc_number: item.disc_number,
        track_number: item.track_number,
        work_key: candidate.map(|t| t.work_key.clone()),
        genres: item.genres.clone(),
        release_year: item.release_year,
        explicit: item.explicit,
        candidate: Some(candidate.is_some()),
        taste_weight: item.taste_pm,
    }
}

/// A cache row as a library item (the label is not cached).
#[must_use]
pub fn from_entry(entry: &LibraryEntry) -> LibraryItem {
    let origin = match entry.origin {
        LibraryOrigin::SavedAlbum => Origin::SavedAlbum,
        LibraryOrigin::LikedTrack => Origin::LikedTrack,
        LibraryOrigin::Both => Origin::Both,
        LibraryOrigin::Taste => Origin::Taste,
    };
    let mut item = LibraryItem::from_track(&entry.track, origin);
    item.album_uri.clone_from(&entry.album_uri);
    item.artist_id.clone_from(&entry.artist_id);
    item.artist_ids.clone_from(&entry.artist_ids);
    item.album_artists = entry.album_artists.as_deref().map_or_default(split_artists);
    item.disc_number = entry.disc_number;
    item.track_number = entry.track_number;
    item.added_at = (entry.added != 0).then_some(entry.added);
    item.genres.clone_from(&entry.genres);
    item.release_year = entry.release_year;
    item.explicit = entry.explicit;
    item.taste_pm = entry.taste_weight;
    item
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use asupersync::http::Client;
    use fsonos_core::store::{MemStore, SqliteStore};

    use super::*;
    use crate::classical::analyze;
    use crate::client::{CachedToken, Paging, SCOPE, SavedAlbum, SavedTrack, TokenCache};
    use crate::fake_spotify::{FakeSpotify, config, runtime, scratch_dir};

    #[test]
    fn a_sync_says_what_it_could_not_read() {
        let none = sync_notes(
            &TasteRead::default(),
            &GenreRead::default(),
            &Expansion::default(),
        );
        assert!(none.is_empty(), "{none:?}");
        let taste = TasteRead {
            missing_scopes: vec!["user-top-read", "user-follow-read"],
            failed: vec![("playlists".into(), "HTTP 500".into())],
            ..TasteRead::default()
        };
        let genres = GenreRead {
            deferred: 40,
            halted: Some("rate limited".into()),
            ..GenreRead::default()
        };
        let albums = Expansion {
            failed: vec![
                ("spotify:album:a".into(), "not found".into()),
                ("spotify:album:b".into(), "timed out".into()),
            ],
            ..Expansion::default()
        };
        assert_eq!(
            sync_notes(&taste, &genres, &albums),
            [
                "the Spotify grant lacks user-top-read, user-follow-read, so those taste signals weren't read",
                "taste signals not read: playlists (HTTP 500)",
                "40 artists' genres wait for the next sync",
                "the genre read stopped early (rate limited)",
                "2 albums couldn't be read (the first: not found)",
            ]
        );
        let one = Expansion {
            failed: vec![("spotify:album:a".into(), "not found".into())],
            halted: Some("signed out".into()),
            ..Expansion::default()
        };
        assert_eq!(
            sync_notes(&TasteRead::default(), &GenreRead::default(), &one),
            [
                "1 album couldn't be read (not found)",
                "the album read stopped early (signed out)",
            ]
        );
    }

    fn fixture_items() -> Vec<LibraryItem> {
        let albums =
            Paging::<SavedAlbum>::parse(include_bytes!("../tests/fixtures/saved_albums_page.json"))
                .unwrap();
        let liked =
            Paging::<SavedTrack>::parse(include_bytes!("../tests/fixtures/saved_tracks_page.json"))
                .unwrap();
        let mut items: Vec<LibraryItem> = albums
            .items
            .iter()
            .flat_map(SavedAlbum::library_items)
            .collect();
        items.extend(liked.items.iter().filter_map(SavedTrack::library_item));
        // A non-classical liked track and an explicit one.
        let mut pop = items.last().unwrap().clone();
        pop.source_uri = "spotify:track:FakePop000000000000001".into();
        pop.title = "Shape of You".into();
        pop.artists = vec!["Ed Sheeran".into()];
        pop.artist_id = Some("FakePopArtist000000001".into());
        pop.album = Some("÷".into());
        pop.album_uri = Some("spotify:album:FakePopAlbum0000000001".into());
        pop.album_artists = vec!["Ed Sheeran".into()];
        items.push(pop);
        let mut explicit = items[0].clone();
        explicit.source_uri = "spotify:track:FakeExplicit0000000001".into();
        explicit.explicit = true;
        items.push(explicit);
        items
    }

    /// Pool members, sorted: the cache returns rows by (added, uri), so a
    /// rebuilt pool holds the same tracks in a different (still stable) order.
    fn uris(pool: &CandidatePool) -> Vec<&str> {
        let mut uris: Vec<&str> = pool
            .tracks()
            .iter()
            .map(|t| t.track.source_uri.as_str())
            .collect();
        uris.sort_unstable();
        uris
    }

    #[test]
    fn entries_round_trip() {
        let mut item = fixture_items()[0].clone();
        item.origin = Origin::Both;
        let analysis = analyze(&item);
        let entry = to_entry(&item, Some(&analysis));
        assert_eq!(entry.work_key.as_deref(), Some(analysis.work_key.as_str()));
        assert!(entry.is_classical && entry.is_candidate());
        let left_out = to_entry(&item, None);
        assert!(!left_out.is_classical && !left_out.is_candidate());
        assert_eq!(left_out.work_key, None);
        let back = from_entry(&entry);
        assert_eq!(back.source_uri, item.source_uri);
        assert_eq!(back.title, item.title);
        assert_eq!(back.artists, item.artists);
        assert_eq!(back.album, item.album);
        assert_eq!(back.album_uri, item.album_uri);
        assert_eq!(back.album_artists, item.album_artists);
        assert_eq!((back.disc_number, back.track_number), (Some(1), Some(1)));
        assert_eq!(back.added_at, item.added_at);
        assert_eq!(back.duration_secs, item.duration_secs);
        assert_eq!(back.origin, Origin::Both);
        // Genres, year and the explicit flag are cached (migration 7).
        let mut tagged = item.clone();
        tagged.explicit = true;
        tagged.genres = vec!["baroque".into()];
        tagged.release_year = Some(1982);
        let tagged_entry = to_entry(&tagged, Some(&analysis));
        assert!(tagged_entry.explicit && tagged_entry.candidate == Some(true));
        let back = from_entry(&tagged_entry);
        assert!(back.explicit);
        assert_eq!(
            (back.genres, back.release_year),
            (tagged.genres, Some(1982))
        );
    }

    #[test]
    fn sync_writes_candidates_and_retires_unsaved_tracks_in_fsqlite() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let items = fixture_items();
        let report = apply_library_read(&mut store, &items).unwrap();
        // 3 Goldberg + 1 Chopin + 1 Debussy + pop + explicit: all are
        // candidates, the explicit one flagged (and not counted: it plays
        // only if the owner's preferences allow).
        assert_eq!(
            report,
            LibrarySync {
                tracks: 7,
                candidates: 6,
                classical: 5,
                retired: 0
            }
        );

        let rows = store.library().unwrap();
        assert_eq!(rows.len(), 7);
        let row = |uri: &str| rows.iter().find(|r| r.track.source_uri == uri).unwrap();
        let pop = row("spotify:track:FakePop000000000000001");
        assert!(
            pop.is_candidate() && !pop.is_classical,
            "a candidate, in any genre"
        );
        assert_eq!(
            pop.work_key.as_deref(),
            Some("spotify:artist:FakePopArtist000000001|shape of you")
        );
        let explicit = row("spotify:track:FakeExplicit0000000001");
        assert!(explicit.is_candidate() && explicit.explicit);
        let clair = row("spotify:track:FakeTrack0000000000006");
        assert!(clair.is_classical);
        assert_eq!(clair.origin, LibraryOrigin::LikedTrack);
        assert_eq!(clair.track_number, Some(3));
        assert_eq!(
            clair.work_key.as_deref(),
            Some("claude debussy|suite bergamasque l 75")
        );

        // The cache rebuilds the same pool the read produced, judging the
        // same tracks classical.
        let rebuilt = pool_from_store(&store).unwrap();
        let read = CandidatePool::build(&items);
        assert_eq!(uris(&rebuilt), uris(&read));
        for track in read.tracks() {
            let cached = rebuilt.get(&track.track.source_uri).unwrap();
            assert_eq!(cached.classical, track.classical, "{}", track.track.title);
            assert_eq!(cached.work_key, track.work_key);
            assert_eq!(cached.explicit, track.explicit);
        }
        let song = rebuilt.get("spotify:track:FakePop000000000000001").unwrap();
        assert!(!song.classical);
        assert_eq!(song.composer, "Ed Sheeran");
        let aria = rebuilt.get("spotify:track:FakeTrack0000000000001").unwrap();
        assert_eq!(aria.composer, "Johann Sebastian Bach");
        assert_eq!(
            aria.album_uri.as_deref(),
            Some("spotify:album:FakeAlbum0000000000001")
        );

        // The owner un-saves the Debussy: it stays cached but leaves the pool.
        let remaining: Vec<LibraryItem> = items
            .iter()
            .filter(|i| i.source_uri != "spotify:track:FakeTrack0000000000006")
            .cloned()
            .collect();
        let report = apply_library_read(&mut store, &remaining).unwrap();
        assert_eq!(
            report,
            LibrarySync {
                tracks: 6,
                candidates: 5,
                classical: 4,
                retired: 1
            }
        );
        assert_eq!(store.library().unwrap().len(), 7);
        let pool = pool_from_store(&store).unwrap();
        assert_eq!(pool.len(), 6, "5 candidates and the explicit one");
        assert!(pool.get("spotify:track:FakeTrack0000000000006").is_none());

        // Re-syncing the same read retires nothing more.
        assert_eq!(
            apply_library_read(&mut store, &remaining).unwrap().retired,
            0
        );
    }

    #[test]
    fn sync_library_end_to_end_against_fake_spotify() {
        let spotify = FakeSpotify::start();
        let data_dir = scratch_dir("cache-sync");
        let cache = TokenCache::in_data_dir(&data_dir);
        cache
            .store(&CachedToken {
                access_token: "access-1".into(),
                refresh_token: "refresh-1".into(),
                expires_at: i64::MAX / 2,
                scope: SCOPE.into(),
            })
            .unwrap();
        {
            let mut fake = spotify.state.lock().unwrap();
            "access-1".clone_into(&mut fake.access);
            "refresh-1".clone_into(&mut fake.refresh);
            fake.artist_genres.insert(
                "FakeArtist000000000001".into(),
                vec!["baroque".into(), "early music".into()],
            );
        }
        let endpoints = spotify.endpoints();
        let state = Arc::clone(&spotify.state);

        let gone = "spotify:album:FakeAlbumGone00000001";
        let (first, second, pool, rows, debussy, misses) = runtime().block_on(async move {
            let cx = Cx::current().expect("ambient Cx");
            let http = Client::default_for_runtime(&cx);
            let mut session = Session::open(config(), cache, http)
                .unwrap()
                .with_endpoints(endpoints);
            let mut store = MemStore::default();
            // A miss whose week is long over doesn't keep the Debussy album
            // from being read; one still waiting is kept.
            store
                .save_album_misses(&[
                    ("spotify:album:FakeAlbum0000000000003".into(), 1),
                    (gone.into(), i64::MAX),
                ])
                .unwrap();
            let first = sync_library(&mut session, &cx, &mut store).await.unwrap();
            // The liked Clair de lune comes back as its whole suite, from the
            // album list the sync cached.
            let works = works_from_store(&store).unwrap();
            let debussy = works
                .work_of("spotify:track:FakeTrack0000000000006")
                .map(|w| w.movements.len());
            // The owner un-likes everything; the next sync retires it.
            state.lock().unwrap().liked_tracks =
                Some(r#"{"items":[],"next":null,"offset":0,"limit":50,"total":0}"#.into());
            let second = sync_library(&mut session, &cx, &mut store).await.unwrap();
            (
                first,
                second,
                pool_from_store(&store).unwrap(),
                store.library().unwrap(),
                debussy,
                store.album_misses().unwrap(),
            )
        });
        spotify.stop();

        // 3 Goldberg + 1 Chopin (the other is unplayable) + the rest of the
        // long Chopin album + the liked Debussy.
        assert_eq!(
            first,
            LibrarySync {
                tracks: 6,
                candidates: 6,
                classical: 6,
                retired: 0
            }
        );
        assert_eq!(
            second,
            LibrarySync {
                tracks: 5,
                candidates: 5,
                classical: 5,
                retired: 1
            }
        );
        assert_eq!(pool.len(), 5);
        assert_eq!(debussy, Some(4), "the suite, completed from its album");
        assert_eq!(misses, [(gone.to_owned(), i64::MAX)]);
        // The artists' genres reach the cache and the pool the daemon builds.
        let aria = rows
            .iter()
            .find(|r| r.track.source_uri == "spotify:track:FakeTrack0000000000001")
            .unwrap();
        assert_eq!(aria.genres, ["baroque", "early music"]);
        let pooled = pool.get("spotify:track:FakeTrack0000000000001").unwrap();
        assert_eq!(pooled.genres, ["baroque", "early music"]);
        std::fs::remove_dir_all(&data_dir).unwrap();
    }
}
