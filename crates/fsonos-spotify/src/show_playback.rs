//! A bounded, read-only episode selection for an explicitly requested show.
//!
//! A show id is a catalog container, not an episode Sonos can start. Read its
//! embedded episode page and, when needed, bounded later pages before any speaker
//! mutation, preserving Spotify's order without claiming newest, unplayed or
//! complete. Podcast metadata stays separate from the music library and the DJ's
//! preferences.

use std::collections::HashSet;

use asupersync::Cx;
use serde::Deserialize;

use crate::SpotifyError;
use crate::client::{Paging, decode};
use crate::session::Session;

/// At most this many distinct playable episodes are returned.
pub const MAX_EPISODES: usize = 10;
/// Maximum raw episode entries accepted from each page.
pub const EPISODE_PAGE_LIMIT: u32 = 50;
/// Includes the show's embedded page, so one resolution reads at most 200 raw
/// entries using four logical catalog requests. Retries share the session policy.
pub const EPISODE_PAGE_BUDGET: usize = 4;

/// One concrete episode, ready for Sonos' existing Spotify episode renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowEpisode {
    pub episode_uri: String,
    pub title: String,
    pub duration_secs: u32,
    pub explicit: bool,
}

/// A validated provider-ordered sample, not a full show or an unplayed queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowPlayback {
    pub show_uri: String,
    pub title: String,
    pub episodes: Vec<ShowEpisode>,
}

// Get Show anchors the identity and initial counters. Later requests retain
// this same validated identity instead of trusting a returned continuation URL.
#[derive(Debug, Deserialize)]
struct Show {
    id: String,
    uri: String,
    #[serde(rename = "type")]
    kind: String,
    name: String,
    total_episodes: u32,
    episodes: Paging<Episode>,
}

#[derive(Debug, Deserialize)]
struct Episode {
    id: String,
    uri: String,
    #[serde(rename = "type")]
    kind: String,
    name: String,
    duration_ms: u64,
    explicit: bool,
    is_playable: bool,
    #[serde(default)]
    restrictions: Option<Restrictions>,
}

// Any restriction, including an unknown future reason, makes this row unsafe
// to enqueue. Do not require or interpret the optional reason string.
#[derive(Debug, Deserialize)]
struct Restrictions {}

/// Resolve a canonical `spotify:show:<id>` URI or a bare 22-character show id
/// to at most [`MAX_EPISODES`] playable episodes in Spotify's returned order.
/// This reads at most [`EPISODE_PAGE_BUDGET`] pages using [`Session::get_brief`]'s
/// existing retry, refresh and cooldown policy, stopping once ten episodes are
/// selected or the catalog ends. It neither follows paging URLs nor requests
/// listening history, downloads audio, changes preferences or starts playback.
///
/// Missing authorization, API refusal, an empty selection and malformed data
/// all fail before returning a selection. No extra OAuth scopes are requested.
pub async fn resolve(
    session: &mut Session,
    cx: &Cx,
    show_uri: &str,
) -> Result<ShowPlayback, SpotifyError> {
    let id = show_uri.strip_prefix("spotify:show:").unwrap_or(show_uri);
    if !valid_id(id) {
        return Err(SpotifyError::Config(
            "show playback requires a Spotify show id of 22 ASCII letters or digits".into(),
        ));
    }
    let url = session.endpoints().show(id);
    let body = session.get_brief(cx, &url).await?;
    let show: Show = decode(&body, "show episodes")?;
    check_identity(&show.id, &show.uri, &show.kind, "show")?;
    if show.id != id {
        return Err(SpotifyError::Decode(
            "show playback received a different Spotify show".into(),
        ));
    }
    check_title(&show.name)?;
    let mut episodes = Vec::new();
    let mut seen = HashSet::new();
    let total = show.episodes.total;
    let mut page = show.episodes;
    let mut offset = 0;
    for read in 0..EPISODE_PAGE_BUDGET {
        let next = check_page(&page, offset, total, show.total_episodes)?;
        append_episodes(page.items, &mut episodes, &mut seen)?;
        let Some(next) = next.filter(|_| episodes.len() < MAX_EPISODES) else {
            break;
        };
        if read + 1 == EPISODE_PAGE_BUDGET {
            break;
        }
        offset = next;
        let url = session.endpoints().show_episodes(id, offset);
        let body = session.get_brief(cx, &url).await?;
        page = decode(&body, "show episode page")?;
    }
    if episodes.is_empty() {
        return Err(SpotifyError::Decode(
            "no playable episodes for this show in the bounded Spotify selection".into(),
        ));
    }
    Ok(ShowPlayback {
        show_uri: show.uri,
        title: show.name,
        episodes,
    })
}

fn append_episodes(
    items: Vec<Episode>,
    episodes: &mut Vec<ShowEpisode>,
    seen: &mut HashSet<String>,
) -> Result<(), SpotifyError> {
    for episode in items {
        if !episode.is_playable || episode.restrictions.is_some() {
            continue;
        }
        check_identity(&episode.id, &episode.uri, &episode.kind, "episode")?;
        check_title(&episode.name)?;
        if !seen.insert(episode.uri.clone()) {
            continue;
        }
        let duration_secs = u32::try_from(episode.duration_ms.div_ceil(1000)).map_err(|_| {
            SpotifyError::Decode("show playback received an invalid episode duration".into())
        })?;
        episodes.push(ShowEpisode {
            episode_uri: episode.uri,
            title: episode.name,
            duration_secs,
            explicit: episode.explicit,
        });
        if episodes.len() == MAX_EPISODES {
            break;
        }
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn check_identity(id: &str, uri: &str, kind: &str, expected: &str) -> Result<(), SpotifyError> {
    if valid_id(id) && kind == expected && uri == format!("spotify:{expected}:{id}") {
        Ok(())
    } else {
        Err(SpotifyError::Decode(format!(
            "show playback received a malformed or inconsistent Spotify {expected} identity"
        )))
    }
}

fn check_title(title: &str) -> Result<(), SpotifyError> {
    if title.trim().is_empty() || title.len() > 4096 || title.chars().any(char::is_control) {
        Err(SpotifyError::Decode(
            "show playback received an invalid catalog title".into(),
        ))
    } else {
        Ok(())
    }
}

fn check_page(
    page: &Paging<Episode>,
    offset: u32,
    total: u32,
    show_total: u32,
) -> Result<Option<u32>, SpotifyError> {
    let count = u32::try_from(page.items.len()).unwrap_or(u32::MAX);
    let end = offset.checked_add(count).ok_or_else(|| {
        SpotifyError::Decode("show playback received overflowing episode page counters".into())
    })?;
    if page.offset != offset
        || !(1..=EPISODE_PAGE_LIMIT).contains(&page.limit)
        || (offset > 0 && page.limit != EPISODE_PAGE_LIMIT)
        || count > page.limit
        || page.total != total
        || end > total
        || end > show_total
        || (count == 0 && end < total)
    {
        Err(SpotifyError::Decode(
            "show playback received inconsistent episode page counters".into(),
        ))
    } else {
        Ok((end < total).then_some(end))
    }
}

#[cfg(test)]
mod tests;
