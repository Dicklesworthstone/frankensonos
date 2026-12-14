//! A bounded, read-only catalog selection for an explicitly requested artist.
//!
//! Sonos cannot start an artist from a Spotify artist id alone. Resolve that
//! request to concrete tracks before the control layer changes a speaker. This
//! is neither a complete discography nor a DJ pick: provider order and explicit
//! metadata are retained, without applying or changing the owner's taste.

use std::collections::HashSet;

use asupersync::Cx;

use crate::SpotifyError;
use crate::client::{
    Album, FullTrack, PAGE_LIMIT, Paging, SimplifiedArtist, SimplifiedTrack, TrackObservation,
    decode,
};
use crate::library::{LibraryItem, Origin};
use crate::session::Session;

/// At most this many distinct playable tracks are returned.
pub const MAX_TRACKS: usize = 10;
/// The catalog fallback examines only the first ten albums and singles.
pub const CATALOG_ALBUM_LIMIT: u32 = 10;
/// At most this many distinct credited albums have their tracks read.
pub const MAX_CATALOG_ALBUMS: usize = 3;
/// Shared across those albums: at most 200 raw entries and six logical reads
/// including the top-track read and album directory. Each later album keeps
/// one page of the budget before an earlier album can use extra pages.
pub const MAX_CATALOG_TRACK_PAGES: usize = 4;

/// Where the ordered selection came from. Neither variant means full coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    /// Spotify's returned top-track order, limited to [`MAX_TRACKS`].
    TopTracks,
    /// Provider album/track order from the bounded catalog fallback, not a
    /// popularity ranking or a complete album/artist discography.
    CatalogSample,
}

/// A fully resolved selection, ready for the caller's normal playback policy.
/// Resolving reads metadata only; it does not publish library rows or play music.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistPlayback {
    pub artist_uri: String,
    pub tracks: Vec<LibraryItem>,
    pub source: SelectionSource,
    /// Distinct albums read by the catalog fallback; zero for top tracks.
    pub albums_read: usize,
}

// An omitted list is a malformed response, not an empty ranking that permits
// the catalog fallback. Retain that distinction before selecting any music.
#[derive(serde::Deserialize)]
struct TopTracks {
    tracks: Vec<TrackObservation<FullTrack>>,
}

/// Resolve a canonical `spotify:artist:<id>` URI or a bare 22-character artist
/// id. The top-tracks endpoint is tried first; a 403/404 or a validated list
/// with no usable tracks selects the bounded catalog fallback. Authentication,
/// transport, cooldown and malformed-response failures propagate. An empty
/// catalog selection is an error before playback.
///
/// All URLs are built from the active session's endpoints. Returned `next`
/// links are never followed. Each logical read uses [`Session::get_brief`]'s
/// existing retry/deadline policy and server-requested cooldown. The fallback
/// spends at most [`MAX_CATALOG_TRACK_PAGES`] album-track pages, stopping at
/// ten playable tracks and retaining album/track order within that sample.
pub async fn resolve(
    session: &mut Session,
    cx: &Cx,
    artist_uri: &str,
) -> Result<ArtistPlayback, SpotifyError> {
    let id = artist_uri
        .strip_prefix("spotify:artist:")
        .unwrap_or(artist_uri);
    if !valid_id(id) {
        return Err(SpotifyError::Config(
            "artist playback requires a Spotify artist id of 22 ASCII letters or digits".into(),
        ));
    }
    let url = session.endpoints().artist_top_tracks(id);
    match session.get_brief(cx, &url).await {
        Ok(body) => {
            let top: TopTracks = decode(&body, "artist top tracks")?;
            let mut tracks = Vec::new();
            let mut seen = HashSet::new();
            for track in top.tracks {
                let TrackObservation::Track(track) = track else {
                    continue;
                };
                if track.is_local
                    || track.is_playable == Some(false)
                    || track.restrictions.is_some()
                    || track.album.restrictions.is_some()
                {
                    continue;
                }
                check_identity(track.id.as_deref(), &track.uri, "track")?;
                check_identity(
                    track.album.id.as_deref(),
                    track.album.uri.as_deref().unwrap_or(""),
                    "album",
                )?;
                if !credited(&track.artists, id) || !seen.insert(track.uri.clone()) {
                    continue;
                }
                if let Some(item) = track.library_item(Origin::Taste, None) {
                    tracks.push(item);
                }
                if tracks.len() == MAX_TRACKS {
                    break;
                }
            }
            if tracks.is_empty() {
                catalog(session, cx, id).await
            } else {
                selection(id, tracks, SelectionSource::TopTracks, 0)
            }
        }
        Err(SpotifyError::Api {
            status: 403 | 404, ..
        }) => catalog(session, cx, id).await,
        Err(error) => Err(error),
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn check_identity(id: Option<&str>, uri: &str, kind: &str) -> Result<(), SpotifyError> {
    if id.is_some_and(|id| valid_id(id) && uri == format!("spotify:{kind}:{id}")) {
        Ok(())
    } else {
        Err(SpotifyError::Decode(format!(
            "artist playback received a malformed or inconsistent Spotify {kind} identity"
        )))
    }
}

fn credited(artists: &[SimplifiedArtist], artist_id: &str) -> bool {
    artists
        .iter()
        .any(|artist| artist.id.as_deref() == Some(artist_id))
}

fn check_page<T>(page: &Paging<T>, limit: u32) -> Result<(), SpotifyError> {
    if page.offset != 0
        || page.items.len() > limit as usize
        || page.items.len() > page.total as usize
    {
        return Err(SpotifyError::Decode(
            "artist playback received inconsistent catalog page counters".into(),
        ));
    }
    Ok(())
}

fn track_page<T>(
    page: &Paging<T>,
    offset: u32,
    total: Option<u32>,
) -> Result<Option<u32>, SpotifyError> {
    let count = u32::try_from(page.items.len()).unwrap_or(u32::MAX);
    let end = offset.checked_add(count).ok_or_else(|| {
        SpotifyError::Decode("artist playback received overflowing track page counters".into())
    })?;
    if page.offset != offset
        || page.limit != PAGE_LIMIT
        || count > page.limit
        || total.is_some_and(|total| page.total != total)
        || end > page.total
        || (count == 0 && end < page.total)
    {
        return Err(SpotifyError::Decode(
            "artist playback received inconsistent track page counters".into(),
        ));
    }
    Ok((end < page.total).then_some(end))
}

fn eligible_album(album: &Album, artist_id: &str) -> bool {
    album.restrictions.is_none()
        && credited(&album.artists, artist_id)
        && album
            .album_type
            .as_deref()
            .is_none_or(|kind| matches!(kind, "album" | "single"))
}

fn selection(
    id: &str,
    tracks: Vec<LibraryItem>,
    source: SelectionSource,
    albums_read: usize,
) -> Result<ArtistPlayback, SpotifyError> {
    if tracks.is_empty() {
        return Err(SpotifyError::Decode(
            "no playable tracks for this artist in the bounded Spotify selection".into(),
        ));
    }
    Ok(ArtistPlayback {
        artist_uri: format!("spotify:artist:{id}"),
        tracks,
        source,
        albums_read,
    })
}

async fn catalog(
    session: &mut Session,
    cx: &Cx,
    artist_id: &str,
) -> Result<ArtistPlayback, SpotifyError> {
    let url = session
        .endpoints()
        .artist_albums(artist_id, CATALOG_ALBUM_LIMIT);
    let body = session.get_brief(cx, &url).await?;
    let albums: Paging<Album> = decode(&body, "artist albums")?;
    check_page(&albums, CATALOG_ALBUM_LIMIT)?;
    let mut tracks = Vec::new();
    let mut seen_tracks = HashSet::new();
    let mut seen_albums = HashSet::new();
    let mut albums_read = 0;
    let mut pages_read = 0;
    for (index, album) in albums.items.iter().enumerate() {
        if !eligible_album(album, artist_id) {
            continue;
        }
        check_identity(Some(&album.id), &album.uri, "album")?;
        if !seen_albums.insert(album.id.clone()) {
            continue;
        }
        albums_read += 1;
        // Preserve the old opportunity to sample each of three albums. An
        // unplayable box set must not spend the pages of later eligible albums.
        let remaining: HashSet<_> = albums.items[index + 1..]
            .iter()
            .filter(|album| eligible_album(album, artist_id) && !seen_albums.contains(&album.id))
            .map(|album| &album.id)
            .collect();
        let reserved = remaining.len().min(MAX_CATALOG_ALBUMS - albums_read);
        let allowance = MAX_CATALOG_TRACK_PAGES - pages_read - reserved;
        let mut offset = 0;
        let mut total = None;
        for _ in 0..allowance {
            let url = session.endpoints().album_tracks(&album.id, offset);
            let body = session.get_brief(cx, &url).await?;
            let page: Paging<TrackObservation<SimplifiedTrack>> =
                decode(&body, "artist album tracks")?;
            let next = track_page(&page, offset, total)?;
            total = Some(page.total);
            pages_read += 1;
            for track in page.items {
                let TrackObservation::Track(track) = track else {
                    continue;
                };
                if track.is_local
                    || track.is_playable == Some(false)
                    || track.restrictions.is_some()
                {
                    continue;
                }
                check_identity(track.id.as_deref(), &track.uri, "track")?;
                if !credited(&track.artists, artist_id) || !seen_tracks.insert(track.uri.clone()) {
                    continue;
                }
                if let Some(mut item) = album.library_item(&track) {
                    item.origin = Origin::Taste;
                    tracks.push(item);
                }
                if tracks.len() == MAX_TRACKS {
                    return selection(
                        artist_id,
                        tracks,
                        SelectionSource::CatalogSample,
                        albums_read,
                    );
                }
            }
            let Some(next) = next else { break };
            offset = next;
        }
        if albums_read == MAX_CATALOG_ALBUMS {
            break;
        }
    }
    selection(
        artist_id,
        tracks,
        SelectionSource::CatalogSample,
        albums_read,
    )
}

#[cfg(test)]
mod tests;
