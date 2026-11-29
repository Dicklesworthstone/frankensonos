//! Spotify Web API client + the DJ engine, for whatever music the owner
//! keeps (classical works are played whole).
//!
//! The client and DJ modules:
//!
//! * [`client`] — a Spotify Web API client (OAuth Authorization Code + PKCE)
//!   used **only to read the user's own library**: saved albums and liked
//!   tracks, and the catalog metadata of what is on them (album track lists,
//!   artists' genres), with no scope beyond `user-library-read`. It does NOT
//!   start playback — Sonos renders Spotify itself via
//!   SMAPI (`fsonos_proto::didl`); the Web API cannot command a Sonos.
//!
//! * [`session`] — the I/O half: the owner's authorization, the local token
//!   cache, and authorized reads over the asupersync HTTPS client.
//!
//! * [`library`] — [`library::LibraryItem`], the neutral track metadata both
//!   the Web API reads and the local library cache produce.
//!
//! * [`artist_playback`] — a bounded read-only catalog selection for explicit
//!   artist playback, resolved to concrete tracks before speaker control.
//!
//! * [`show_playback`] — a bounded read-only selection of playable episodes
//!   for a requested show, separate from the music library and DJ pool.
//!
//! * [`catalog_search`] — one read-only catalog page of canonical sources,
//!   ready to review before choosing playback or adding to a queue.
//!
//! * [`cache`] — the library cache: syncing a library read into the store
//!   and rebuilding the DJ's pool from it.
//!
//! * [`classical`] — the DJ's [`classical::CandidatePool`] (the owner's
//!   library in any genre) and the classical heuristics it applies (is it
//!   classical? composer, period, work, energy).
//!
//! * [`works`] — whole works: a piece's movements grouped and in disc/track
//!   order, with a completeness flag (the DJ's unit of selection).
//!
//! * [`steer`] — steering: structured constraints, named moods, and the
//!   session that carries them; applied as hard filters before weighting.
//!
//! * [`taste`] — the owner's taste beyond the saved library (followed and
//!   top artists, top tracks, their own playlists, recent plays), read when
//!   the grant allows and weighed into the pool.
//!
//! * [`recent`] — lightweight recent-listening reads between full refreshes,
//!   keeping the DJ's anti-repeat history current without changing its pool.
//!
//! * [`genres`] — the artists' genre tags, read once per artist at sync
//!   and cached, so songs carry genres to steer, balance and prefer by.
//!
//! * [`expand`] — completing partly-held works (a liked Adagietto) from
//!   their albums' track lists, cached in the store.
//!
//! * [`feed`] — the queue feed: puts the DJ's whole works on a coordinator's
//!   queue and keeps it fed from GENA playback state; skip and stop.
//!
//! * [`feedback`] — learning from likes, dislikes, early skips and full
//!   listens: decayed weight multipliers and a dislike exclusion window.
//!
//! * [`prefs`] — the owner's standing preferences (`preferences.toml`):
//!   favor or avoid genres, artists, eras and moods; pin or ban artists,
//!   albums and tracks; a default energy; explicit tracks.
//!
//! * [`dj`] — the DJ: given the pool plus recent play history, pick the next
//!   work for pleasant variety (spread across artists, composers, periods
//!   and works, fit the time of day, avoid recent repeats). Pure logic,
//!   fully testable without any network.
//!
//! * [`rehearse`] — the set the DJ would play from a given time, planned
//!   offline with each work's reason and an hour-by-hour summary, writing
//!   nothing.

pub mod artist_playback;
pub mod cache;
pub mod catalog_search;
pub mod classical;
pub mod client;
pub mod dj;
pub mod expand;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[allow(clippy::must_use_candidate)]
pub mod fake_spotify;
pub mod feed;
pub mod feedback;
pub mod genre_guess;
pub mod genres;
pub mod library;
pub mod prefs;
pub mod recent;
pub mod rehearse;
pub mod session;
pub mod show_playback;
#[cfg(test)]
mod song_identity_tests;
pub mod steer;
pub mod taste;
#[cfg(test)]
mod test_shelf;
pub mod works;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum SpotifyError {
    #[error("auth error: {0}")]
    Auth(String),
    #[error("api error {status}: {body}")]
    Api { status: u16, body: String },
    #[error("invalid config: {0}")]
    Config(String),
    /// A session or request named a mood that `moods.toml` and the built-ins
    /// don't define; `known` lists the ones that exist.
    #[error("no mood {name:?} (known: {})", .known.join(", "))]
    UnknownMood { name: String, known: Vec<String> },
    #[error("decode error: {0}")]
    Decode(String),
    #[error("http error: {0}")]
    Http(String),
    /// A bounded essential read retained private progress, but published no library.
    #[error(
        "saved library refresh retained {pages} validated page(s), {tracks} track(s); the next refresh continues before publishing"
    )]
    LibraryPending { pages: usize, tracks: usize },
    #[error("store error: {0}")]
    Store(#[from] fsonos_core::store::StoreError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
