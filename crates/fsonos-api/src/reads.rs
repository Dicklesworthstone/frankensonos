//! What the read tools and routes answer: a zone's live state and a
//! household's favorites.

use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::favorites::{Favorite, FavoriteKind};
use fsonos_core::search::{Hit, HitSource};
use fsonos_proto::control::PositionInfo;
use serde::{Deserialize, Serialize};

use crate::zones::ZoneDto;

/// `GET /zones/{room}/state` and the `get_zone_state` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ZoneStateDto {
    /// The group the room plays in.
    pub zone: ZoneDto,
    /// `playing`, `paused`, `stopped`, `transitioning` or `unknown`.
    pub transport_state: String,
    /// The group's renderer status, such as `OK` or `ERROR_OCCURRED`.
    /// Absent means the speaker has not reported a status; a stopped
    /// transport alone does not imply a playback failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_status: Option<String>,
    /// The room's own volume (0–100), when its player answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u8>,
    /// Whether the room is muted, when its player answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,
    /// The whole group's volume (0–100), when the room plays with others
    /// and the group's coordinator answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_volume: Option<u8>,
    /// Whether the whole group is muted, when the room plays with others
    /// and its coordinator answers. This is independent of the room's mute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_mute: Option<bool>,
    /// Whether the group shuffles its queue, when its coordinator says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle: Option<bool>,
    /// How the group repeats: `off`, `all` (the queue) or `one` (the
    /// track), when its coordinator says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<String>,
    /// The group's play mode as `set_play_mode` takes it (`NORMAL`,
    /// `SHUFFLE_NOREPEAT` and so on), when its coordinator says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_mode: Option<String>,
    /// Whether adjacent queue tracks crossfade, when the coordinator reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade: Option<bool>,
    /// What the group is on, when the speaker reports its current source.
    /// An absent track with `track_error` means the source is unknown, not empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackDto>,
    /// Why the current track/position could not be read. Other observed state
    /// remains usable; this does not mean playback failed or nothing is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_error: Option<String>,
}

impl ZoneStateDto {
    /// A reported playback problem, without treating an unknown status as
    /// either a success or an error. Wire values remain available in JSON.
    #[must_use]
    pub fn playback_notice(&self) -> Option<String> {
        match self.transport_status.as_deref() {
            None | Some("OK") => None,
            Some("ERROR_OCCURRED") => {
                Some("Playback error reported by the speaker (ERROR_OCCURRED)".into())
            }
            Some(status) => Some(format!("Renderer status: {}", status.escape_default())),
        }
    }

    /// `shuffle`, `repeat all`, `shuffle, repeat one` and so on: how the
    /// group plays its queue, when that isn't in order once through.
    #[must_use]
    pub fn play_mode_text(&self) -> Option<String> {
        let shuffle = self.shuffle == Some(true);
        match self.repeat.as_deref().filter(|r| *r != "off") {
            None if shuffle => Some("shuffle".into()),
            None => None,
            Some(repeat) if shuffle => Some(format!("shuffle, repeat {repeat}")),
            Some(repeat) => Some(format!("repeat {repeat}")),
        }
    }
}

/// The current track (or stream) of a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The artist or composer, as the speaker reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_secs: Option<u32>,
    /// 1-based position in the queue; absent when not playing from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
}

impl TrackDto {
    /// TV can stay selected without a signal. Its renderer has no music queue
    /// position or seekable clock, even if GetPositionInfo returns counters.
    pub(crate) fn from_tv_input(uri: &str, title: Option<&str>) -> Option<Self> {
        fsonos_core::tv_input::is_tv_input_uri(uri).then(|| Self {
            title: Some(
                title
                    .filter(|s| !s.is_empty())
                    .unwrap_or("TV audio")
                    .to_owned(),
            ),
            creator: None,
            album: None,
            uri: uri.to_owned(),
            duration_secs: None,
            position_secs: None,
            queue_position: None,
        })
    }

    /// The track in `position`, or `None` when the group is on nothing.
    #[must_use]
    pub fn from_position(position: &PositionInfo) -> Option<Self> {
        if position.uri.is_empty() {
            return None;
        }
        let meta = position.metadata.as_ref();
        let title = meta.map(|m| m.title.as_str()).filter(|s| !s.is_empty());
        if let Some(tv) = Self::from_tv_input(&position.uri, title) {
            return Some(tv);
        }
        Some(Self {
            title: title.map(str::to_owned),
            creator: meta.and_then(|m| m.creator.clone()),
            album: meta.and_then(|m| m.album.clone()),
            uri: position.uri.clone(),
            duration_secs: position.duration_secs,
            position_secs: position.position_secs,
            queue_position: (position.track > 0).then_some(position.track),
        })
    }
}

/// One Sonos favorite: `GET /favorites` and the `list_favorites` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FavoriteDto {
    /// `FV:2/<n>`; also accepted by `play_favorite`.
    pub id: String,
    pub title: String,
    /// `track`, `stream`, `container` (replaces the queue) or `unplayable`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art_uri: Option<String>,
}

impl From<&Favorite> for FavoriteDto {
    fn from(f: &Favorite) -> Self {
        let kind = match f.kind {
            FavoriteKind::Track => "track",
            FavoriteKind::Stream => "stream",
            FavoriteKind::Container => "container",
            FavoriteKind::Unplayable => "unplayable",
        };
        Self {
            id: f.id.clone(),
            title: f.title.clone(),
            kind: kind.to_string(),
            description: f.description.clone(),
            art_uri: f.art_uri.clone(),
        }
    }
}

/// One room: `GET /rooms`, the `list_rooms` tool and `fsonos rooms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoomDto {
    pub name: String,
    /// The household (`S1`, `S2`, or its id); `Name@<household>` names the
    /// room unambiguously.
    pub household: String,
    /// The room whose player coordinates the group this room plays in.
    pub zone: String,
    /// The owner's aliases (`aliases.toml`) that name this room, alone or
    /// with others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// One library search result: `search_library` and `GET /library/search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HitDto {
    /// `track`, `album`, `playlist` or `artist` (use `play` with `source_uri`;
    /// albums, playlists and resolved artist selections replace the group queue) or
    /// `favorite` (play it with `play_favorite` and `favorite`, in the same
    /// household).
    pub kind: String,
    pub title: String,
    /// Track or album artists, an example track by the artist, or a favorite description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Canonical Spotify track, album, playlist or artist URI for `play`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
    /// `FV:2/<n>`, for `play_favorite`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite: Option<String>,
    /// Higher is a better match.
    pub score: u32,
}

impl From<&Hit> for HitDto {
    fn from(hit: &Hit) -> Self {
        let (kind, source_uri, favorite) = match &hit.source {
            HitSource::Library { source_uri } => ("track", Some(source_uri.clone()), None),
            HitSource::Favorite { id } => ("favorite", None, Some(id.clone())),
            HitSource::Artist { source_uri } => ("artist", Some(source_uri.clone()), None),
            HitSource::Album { source_uri } => ("album", Some(source_uri.clone()), None),
            HitSource::Playlist { source_uri } => ("playlist", Some(source_uri.clone()), None),
        };
        Self {
            kind: kind.to_string(),
            title: hit.title.clone(),
            subtitle: hit.subtitle.clone(),
            source_uri,
            favorite,
            score: hit.score,
        }
    }
}

/// A bounded newest-first history page. The exclusive continuation is text so
/// browsers preserve database ids above the JavaScript safe integer limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlayPageDto {
    pub items: Vec<PlayDto>,
    pub next_before: Option<String>,
}

/// Validate an optional literal archive search before any store or daemon I/O.
pub fn history_search_query(query: Option<&str>) -> Result<Option<&str>, crate::Failure> {
    let query = query.map(str::trim).filter(|query| !query.is_empty());
    if query.is_some_and(|query| query.chars().count() > 200 || query.chars().any(char::is_control))
    {
        return Err(crate::Failure::invalid(
            "history query must contain at most 200 characters and no control characters",
        ));
    }
    Ok(query)
}

/// One recorded play: `recent_plays` and `GET /history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlayDto {
    /// The room whose group played it (its coordinator's room), when the
    /// households still have that player.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    pub source_uri: String,
    /// What it was, when the library the DJ reads knows it: the track's
    /// title, or the album's or playlist's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its artist (an album's artists), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Unix seconds.
    pub played_at: i64,
}

/// A title and an artist, each when known.
pub(crate) type Named = (Option<String>, Option<String>);

/// What each of `plays` was, by its URI, from what the store holds for the
/// DJ: a library track's title and artist, an album's name and album
/// artists, a playlist's name; failing those, what the player called it
/// while it played (a stream, a track outside the library). URIs nothing
/// names are left out.
pub(crate) fn play_names(
    store: &dyn fsonos_core::store::Store,
    plays: &[fsonos_core::store::PlayRecord],
) -> Result<std::collections::HashMap<String, Named>, fsonos_core::store::StoreError> {
    let wanted: std::collections::HashSet<&str> =
        plays.iter().map(|p| p.source_uri.as_str()).collect();
    if wanted.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let mut names = catalog_play_names(store, |uri| wanted.contains(uri))?;
    let unnamed: Vec<&str> = wanted
        .iter()
        .filter(|uri| !names.contains_key(**uri))
        .copied()
        .collect();
    for heard in store.play_names(&unnamed)? {
        names.insert(heard.source_uri, (Some(heard.title), heard.artist));
    }
    Ok(names)
}

fn catalog_play_names(
    store: &dyn fsonos_core::store::Store,
    wanted: impl Fn(&str) -> bool,
) -> Result<std::collections::HashMap<String, Named>, fsonos_core::store::StoreError> {
    let mut names = std::collections::HashMap::new();
    for entry in store.library()? {
        if wanted(&entry.track.source_uri) {
            names.insert(
                entry.track.source_uri.clone(),
                (Some(entry.track.title.clone()), entry.track.artist.clone()),
            );
        }
        if let Some(album) = entry.album_uri.as_deref().filter(|a| wanted(a)) {
            names
                .entry(album.to_string())
                .or_insert_with(|| (entry.track.album.clone(), entry.album_artists.clone()));
        }
    }
    for (uri, name) in store.playlists()? {
        if wanted(&uri) {
            names.entry(uri).or_insert((Some(name), None));
        }
    }
    Ok(names)
}

/// Matching recording occurrences and the names which established those matches.
#[derive(Debug, Default)]
pub(crate) struct HistorySearch {
    pub rows: Vec<(i64, fsonos_core::store::PlayRecord)>,
    /// Names from the same observation that matched these records. Rendering
    /// must not reread a catalog which may have changed during the request.
    pub names: std::collections::HashMap<String, Named>,
}

/// Filter before taking the page, retaining recording ids rather than offsets.
/// Index catalog names once and match only sources encountered in bounded archive
/// batches. Repeated listens never repeat metadata reads or normalization.
pub(crate) fn search_play_history(
    store: &dyn fsonos_core::store::Store,
    zone: Option<&str>,
    query: &str,
    before: Option<i64>,
    limit: usize,
) -> Result<HistorySearch, fsonos_core::store::StoreError> {
    const BATCH: usize = 500;
    let needle = query.to_lowercase();
    let matches = |uri: &str, title: Option<&str>, artist: Option<&str>| {
        [Some(uri), title, artist]
            .into_iter()
            .flatten()
            .any(|value| value.to_lowercase().contains(&needle))
    };
    let mut catalog = catalog_play_names(store, |_| true)?;
    let mut names = std::collections::HashMap::new();
    let mut sources = std::collections::HashMap::new();
    let mut cursor = before;
    let mut result = Vec::new();
    while result.len() < limit {
        let rows = store.play_history_page(zone, cursor, BATCH)?;
        if rows.is_empty() {
            break;
        }
        let unseen: std::collections::HashSet<&str> = rows
            .iter()
            .map(|(_, play)| play.source_uri.as_str())
            .filter(|uri| !sources.contains_key(*uri))
            .collect();
        let mut uris = Vec::new();
        for uri in &unseen {
            if let Some(named) = catalog.remove(*uri) {
                let matched = matches(uri, named.0.as_deref(), named.1.as_deref());
                sources.insert((*uri).to_owned(), matched);
                if matched {
                    names.insert((*uri).to_owned(), named);
                }
            } else {
                uris.push(*uri);
            }
        }
        for heard in store.play_names(&uris)? {
            let matched = matches(
                &heard.source_uri,
                Some(&heard.title),
                heard.artist.as_deref(),
            );
            if matched {
                names.insert(heard.source_uri.clone(), (Some(heard.title), heard.artist));
            }
            sources.insert(heard.source_uri, matched);
        }
        for uri in unseen {
            sources
                .entry(uri.to_owned())
                .or_insert_with(|| matches(uri, None, None));
        }
        let complete = rows.len() < BATCH;
        for (id, play) in rows {
            if id <= 0 || cursor.is_some_and(|before| id >= before) {
                return Err(fsonos_core::store::StoreError::Backend(
                    "listening history returned a non-advancing cursor".into(),
                ));
            }
            cursor = Some(id);
            if sources.get(&play.source_uri) == Some(&true) {
                result.push((id, play));
                if result.len() == limit {
                    break;
                }
            }
        }
        if complete {
            break;
        }
    }
    let wanted: std::collections::HashSet<&str> = result
        .iter()
        .map(|(_, play)| play.source_uri.as_str())
        .collect();
    names.retain(|uri, _| wanted.contains(uri.as_str()));
    Ok(HistorySearch {
        rows: result,
        names,
    })
}

#[cfg(test)]
mod history_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_status_preserves_unknown_and_future_values() {
        let legacy = serde_json::json!({
            "zone": {"household": "S2", "coordinator_room": "Room", "members": ["Room"], "transport_state": "stopped"},
            "transport_state": "stopped"
        });
        let mut state: ZoneStateDto = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(state.transport_status, None);
        assert_eq!(state.playback_notice(), None);
        assert!(
            serde_json::to_value(&state)
                .unwrap()
                .get("transport_status")
                .is_none()
        );
        for status in ["OK", "ERROR_OCCURRED", "FUTURE_STATUS"] {
            state.transport_status = Some(status.into());
            let value = serde_json::to_value(&state).unwrap();
            assert_eq!(value["transport_status"], status);
            let decoded: ZoneStateDto = serde_json::from_value(value).unwrap();
            assert_eq!(decoded, state);
            assert_eq!(decoded.playback_notice().is_some(), status != "OK");
        }
        let mut cleared = legacy;
        cleared["transport_status"] = serde_json::Value::Null;
        assert_eq!(
            serde_json::from_value::<ZoneStateDto>(cleared)
                .unwrap()
                .transport_status,
            None
        );
    }

    #[test]
    fn an_empty_transport_has_no_track() {
        let idle = PositionInfo {
            track: 0,
            duration_secs: None,
            position_secs: None,
            uri: String::new(),
            metadata: None,
        };
        assert_eq!(TrackDto::from_position(&idle), None);
        let tv_uri = "x-sonos-htastream:RINCON_TEST:spdif";
        assert_eq!(
            TrackDto::from_tv_input(tv_uri, None)
                .unwrap()
                .title
                .as_deref(),
            Some("TV audio")
        );
        assert_eq!(
            TrackDto::from_tv_input(tv_uri, Some("TV"))
                .unwrap()
                .title
                .as_deref(),
            Some("TV")
        );
        let stream = PositionInfo {
            uri: "x-rincon-mp3radio://stream.example.org/a.mp3".into(),
            ..idle
        };
        let track = TrackDto::from_position(&stream).unwrap();
        assert_eq!((track.queue_position, track.title.as_deref()), (None, None));
        let json = serde_json::to_value(&track).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "uri": "x-rincon-mp3radio://stream.example.org/a.mp3" })
        );
    }

    #[test]
    fn unavailable_track_details_are_distinct_from_an_observed_empty_source() {
        let value = serde_json::json!({
            "zone": {"household": "S2", "coordinator_room": "Room", "members": ["Room"], "transport_state": "playing"},
            "transport_state": "playing", "track_error": "position unavailable"
        });
        let state: ZoneStateDto = serde_json::from_value(value).unwrap();
        assert!(state.track.is_none());
        assert_eq!(state.track_error.as_deref(), Some("position unavailable"));
        let wire = serde_json::to_value(state).unwrap();
        assert!(wire.get("track").is_none());
        assert_eq!(wire["track_error"], "position unavailable");
        let mut old = wire;
        old.as_object_mut().unwrap().remove("track_error");
        let legacy: ZoneStateDto = serde_json::from_value(old).unwrap();
        assert!(legacy.track_error.is_none());
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("track_error")
                .is_none()
        );
    }

    #[test]
    fn favorites_name_their_kind() {
        let fav = Favorite {
            id: "FV:2/3".into(),
            title: "Sim Symphonies".into(),
            kind: FavoriteKind::Container,
            uri: Some("x-rincon-cpcontainer:abc".into()),
            metadata: String::new(),
            description: Some("Spotify".into()),
            art_uri: None,
        };
        let dto = FavoriteDto::from(&fav);
        assert_eq!(
            (dto.kind.as_str(), dto.id.as_str()),
            ("container", "FV:2/3")
        );
    }
}
