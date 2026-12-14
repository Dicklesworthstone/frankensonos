//! Read-only artist discovery when Spotify's top tracks are unavailable or empty.
//! The fallback is a catalog sample, not a substitute popularity ranking.

use super::{
    ARTIST_TRACKS, Artist, LibraryItem, Origin, Reader, TasteRead, endpoints_own, valid_taste_track,
};
use crate::SpotifyError;
use crate::client::{
    Album, FullTrack, PAGE_LIMIT, Paging, SimplifiedTrack, TrackObservation, decode,
};
use crate::expand::halts;
use crate::session::Session;
use asupersync::Cx;
use fsonos_core::store::SpotifyLibraryOwner;
use std::collections::HashSet;

/// One directory page and a bounded track sample, never a full discography.
/// Whole classical works are completed later through the normal album cache.
const CATALOG_ALBUM_LIMIT: u32 = 10;
const MAX_CATALOG_ALBUMS: usize = 3;
/// At most 200 raw rows across the three albums. Later eligible albums retain
/// one page each, so an unavailable opening cannot consume their opportunity.
const MAX_CATALOG_TRACK_PAGES: usize = 4;

// An absent list is malformed evidence, not an empty ranking that permits a
// different catalog read. Keep this stricter than legacy wire defaults.
#[derive(serde::Deserialize)]
struct RankedTracks {
    tracks: Vec<TrackObservation<FullTrack>>,
}

#[derive(serde::Deserialize)]
struct CatalogTracks {
    items: Vec<TrackObservation<SimplifiedTrack>>,
    offset: Option<u32>,
    limit: Option<u32>,
    total: Option<u32>,
    next: Option<String>,
}

impl CatalogTracks {
    fn continuation(
        &self,
        offset: u32,
        previous_total: Option<u32>,
    ) -> Result<(Option<u32>, Option<u32>), SpotifyError> {
        let count = u32::try_from(self.items.len()).unwrap_or(u32::MAX);
        let end = offset.checked_add(count).ok_or_else(|| {
            SpotifyError::Decode("artist track sample page offset overflow".into())
        })?;
        let total = self.total.or(previous_total);
        if self.offset.is_some_and(|reported| reported != offset)
            || (offset > 0 && self.offset.is_none())
            || self.limit.is_some_and(|limit| limit != PAGE_LIMIT)
            || count > PAGE_LIMIT
            || matches!((previous_total, self.total), (Some(before), Some(after)) if before != after)
            || total.is_some_and(|total| end > total)
        {
            return Err(SpotifyError::Decode(
                "invalid artist track sample page counters".into(),
            ));
        }
        let more = total.map_or(self.next.is_some(), |total| end < total);
        if more && count == 0 {
            return Err(SpotifyError::Decode(
                "artist track sample continuation made no progress".into(),
            ));
        }
        // Only raw row coverage chooses the next position. Returned URLs are
        // never requested, and an omitted counter stays unknown on old pages.
        Ok((total, more.then_some(end)))
    }
}

#[derive(Default)]
pub(crate) struct ArtistSamples {
    pub(crate) tracks: Vec<LibraryItem>,
    pub(crate) unread_names: Vec<String>,
    pub(crate) unread_ids: Vec<String>,
    pub(crate) last_attempted: Option<String>,
    pub(crate) successful: Vec<String>,
}

/// The existing sampler, with its cohort and identity already checked by the
/// cache continuation. No saved-library or personal directory reads occur here.
pub(crate) async fn read_pending_artist_samples(
    session: &mut Session,
    cx: &Cx,
    owner: &SpotifyLibraryOwner,
    artists: &[Artist],
) -> (ArtistSamples, TasteRead) {
    let mut read = TasteRead::default();
    let samples = Reader {
        session,
        cx,
        read: &mut read,
        owner: Some(&owner.owner_id),
        receipt: Some(owner),
        cache_genres: true,
    }
    .artist_tracks(&artists.iter().collect::<Vec<_>>())
    .await;
    read.artist_samples_completed = samples.successful.len();
    (samples, read)
}

impl ArtistSamples {
    fn unread(&mut self, artists: &[&Artist]) {
        for artist in artists {
            self.unread_names.push(artist.name.to_lowercase());
            if let Some(id) = &artist.id {
                self.unread_ids.push(id.clone());
            }
        }
    }
}

impl Reader<'_> {
    /// Up to three distinct playable tracks per artist. A 403/404 from the
    /// optional top-tracks endpoint selects the catalog path for the rest
    /// of this pass, avoiding a refused request for every followed artist.
    /// A valid ranking with no usable tracks samples only that artist's catalog;
    /// later artists still get their own ranking. Failed artists remain unread
    /// so the sync retains their cached tracks.
    /// Only attempted artists advance the proposed cursor; publication makes
    /// that scheduling change durable together with the accepted candidates.
    pub(super) async fn artist_tracks(&mut self, artists: &[&Artist]) -> ArtistSamples {
        let mut samples = ArtistSamples::default();
        let mut catalog = false;
        for (index, artist) in artists.iter().enumerate() {
            let Some(id) = artist.id.as_deref() else {
                continue;
            };
            if self.read.halted.is_some() {
                samples.unread(&artists[index..]);
                break;
            }
            samples.last_attempted = Some(id.to_owned());
            self.read.artist_reads += 1;
            match self.artist_sample(id, &mut catalog).await {
                Ok(sample) => {
                    self.read.artist_tracks += sample.len();
                    samples.tracks.extend(sample);
                    samples.successful.push(id.to_owned());
                }
                Err(error) if halts(&error) && !endpoints_own(&error) => {
                    self.read.halted = Some(format!("artist tracks: {error}"));
                    samples.unread(&artists[index..]);
                    break;
                }
                Err(error) => {
                    self.read
                        .artist_tracks_unread
                        .get_or_insert_with(|| error.to_string());
                    if matches!(
                        error,
                        SpotifyError::Api { status: 404, .. } | SpotifyError::Decode(_)
                    ) {
                        // One unavailable or empty artist must not starve the
                        // later artists on every full refresh.
                        samples.unread(&artists[index..=index]);
                        continue;
                    }
                    samples.unread(&artists[index..]);
                    break;
                }
            }
        }
        samples
    }

    async fn artist_sample(
        &mut self,
        artist_id: &str,
        catalog: &mut bool,
    ) -> Result<Vec<LibraryItem>, SpotifyError> {
        if !*catalog {
            let url = self.session.endpoints().artist_top_tracks(artist_id);
            match self.session.get_brief(self.cx, &url).await {
                Ok(body) => {
                    let top: RankedTracks = decode(&body, "artist top tracks")?;
                    for track in &top.tracks {
                        self.unavailable(track.unavailable_uri());
                    }
                    let mut seen = HashSet::new();
                    let mut tracks = Vec::new();
                    for track in &top.tracks {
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
                        // The ranking endpoint does not establish a credit.
                        // Namesakes and missing IDs must not fill the sample
                        // or suppress this artist's catalog fallback.
                        if !track
                            .artists
                            .iter()
                            .any(|artist| artist.id.as_deref() == Some(artist_id))
                        {
                            continue;
                        }
                        let item = track
                            .library_item(Origin::Taste, None)
                            .filter(valid_taste_track)
                            .ok_or_else(|| {
                                SpotifyError::Decode(
                                    "invalid track in the artist top-track sample".into(),
                                )
                            })?;
                        if seen.insert(item.source_uri.clone()) {
                            tracks.push(item);
                        }
                        if tracks.len() == ARTIST_TRACKS {
                            break;
                        }
                    }
                    if tracks.is_empty() {
                        // An empty ranking does not establish that the catalog
                        // has no music or that the next artist lacks rankings.
                        return self.artist_catalog(artist_id).await;
                    }
                    for track in &tracks {
                        self.available(&track.source_uri);
                    }
                    return Ok(tracks);
                }
                Err(SpotifyError::Api {
                    status: 403 | 404, ..
                }) => *catalog = true,
                Err(error) => return Err(error),
            }
        }
        self.artist_catalog(artist_id).await
    }

    async fn artist_catalog(&mut self, artist_id: &str) -> Result<Vec<LibraryItem>, SpotifyError> {
        let url = self
            .session
            .endpoints()
            .artist_albums(artist_id, CATALOG_ALBUM_LIMIT);
        let body = self.session.get_brief(self.cx, &url).await?;
        let albums: Paging<Album> = decode(&body, "artist albums")?;
        if albums.offset != 0 || albums.items.len() > CATALOG_ALBUM_LIMIT as usize {
            return Err(SpotifyError::Decode(
                "invalid artist album sample page".into(),
            ));
        }
        let mut tracks = Vec::new();
        let mut seen_tracks = HashSet::new();
        let mut seen_albums = HashSet::new();
        let albums: Vec<_> = albums
            .items
            .iter()
            .filter(|album| catalog_album(album, artist_id))
            .filter(|album| seen_albums.insert(album.id.as_str()))
            .take(MAX_CATALOG_ALBUMS)
            .collect();
        let mut pages_read = 0;
        for (index, album) in albums.iter().enumerate() {
            let reserved = albums.len() - index - 1;
            let allowance = MAX_CATALOG_TRACK_PAGES - pages_read - reserved;
            let mut offset = 0;
            let mut total = None;
            for _ in 0..allowance {
                let url = self.session.endpoints().album_tracks(&album.id, offset);
                let body = self.session.get_brief(self.cx, &url).await?;
                let page: CatalogTracks = decode(&body, "artist album tracks")?;
                let (observed_total, next) = page.continuation(offset, total)?;
                total = observed_total;
                pages_read += 1;
                for track in &page.items {
                    let TrackObservation::Track(track) = track else {
                        self.unavailable(track.unavailable_uri());
                        continue;
                    };
                    self.unavailable(crate::client::unavailable_uri(
                        &track.uri,
                        track.is_local,
                        track.is_playable,
                        track.restrictions.as_ref(),
                        None,
                    ));
                    // A shared release can contain another artist's solo tracks.
                    // Only the followed/top artist's actual credits add taste.
                    if !track
                        .artists
                        .iter()
                        .any(|artist| artist.id.as_deref() == Some(artist_id))
                    {
                        continue;
                    }
                    if let Some(mut item) = album.library_item(track)
                        && valid_taste_track(&item)
                        && seen_tracks.insert(item.source_uri.clone())
                    {
                        item.origin = Origin::Taste;
                        self.available(&item.source_uri);
                        tracks.push(item);
                        if tracks.len() == ARTIST_TRACKS {
                            return Ok(tracks);
                        }
                    }
                }
                let Some(next) = next else { break };
                offset = next;
            }
        }
        if tracks.is_empty() {
            // A bounded sample cannot prove the artist has no playable music.
            // Keep prior taste instead of retiring it on that assumption.
            return Err(SpotifyError::Decode(
                "no playable artist tracks in the bounded catalog sample".into(),
            ));
        }
        Ok(tracks)
    }
}

fn catalog_album(album: &Album, artist_id: &str) -> bool {
    album.restrictions.is_none()
        && !album.id.is_empty()
        && album.id.len() <= 128
        && album.id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && album.uri == format!("spotify:album:{}", album.id)
        && album
            .album_type
            .as_deref()
            .is_none_or(|kind| matches!(kind, "album" | "single"))
        && album
            .artists
            .iter()
            .any(|artist| artist.id.as_deref() == Some(artist_id))
}
