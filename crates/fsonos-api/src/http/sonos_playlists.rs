//! Native saved Sonos playlists: browse and play with household-local metadata.

use fastapi::core::RouteEntry;
use fastapi::{JsonSchema, Request, fastapi_openapi};

use super::{Ctx, Op, answer, body, query_param, whole_number};
use crate::surface::sonos_playlists::{
    AddTracksToSonosPlaylistRequest, AddedTracksToSonosPlaylistDto,
    AppendSonosPlaylistTracksRequest, AppendedSonosPlaylistDto, CreateSonosPlaylistRequest,
    CreatedSonosPlaylistDto, EditedSonosPlaylistDto, ManagedSonosPlaylistDto,
    MoveSonosPlaylistTracksRequest, PlaySonosPlaylistRequest, RemoveSonosPlaylistRequest,
    RemoveSonosPlaylistTracksRequest, RenameSonosPlaylistRequest, SaveSonosPlaylistRequest,
    SavedSonosPlaylistDto, SonosPlaylistContentsDto, SonosPlaylistContentsRequest,
    SonosPlaylistDto, SonosPlaylistSearchDto, SonosPlaylistSearchRequest, SonosPlaylistTrackDto,
    SonosPlaylistTrackRequest, SonosPlaylistTracksDto, SonosPlaylistTracksRequest,
};
use crate::{Failure, OutcomeDto};

const TAG: &str = "sonos-playlists";

pub(super) fn routes(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    let mut routes = vec![
        cx.route(
            &Op::get(
                "/sonos/playlists", "list_sonos_playlists", TAG,
                "The saved Sonos playlists of a room's household (list_favorites permission)",
            ),
            |s, c, req| answer(query(req).and_then(|q| s.sonos_playlists(c, &q.zone))),
        )
        .query_schema::<PlaylistQuery>(true)
        .response_schema::<Vec<SonosPlaylistDto>>(200, "The household's native saved playlists"),
        cx.route(
            &Op::get(
                "/sonos/playlists/contents", "sonos_playlist_contents", TAG,
                "Inspect ordered native saved playlist contents without changing the playing queue (list_favorites permission)",
            ),
            |s, c, req| answer(contents_query(req).and_then(|q| s.sonos_playlist_contents(c, &q))),
        )
        .query_schema::<ContentsQuery>(true)
        .response_schema::<SonosPlaylistContentsDto>(200, "A coherent native playlist page with its continuation revision"),
        cx.route(
            &Op::get(
                "/sonos/playlists/search", "search_sonos_playlist", TAG,
                "Find original saved playlist occurrences by title, artist and album (list_favorites permission)",
            ),
            |s, c, req| answer(search_query(req).and_then(|q| s.sonos_playlist_search(c, &q))),
        )
        .query_schema::<SonosPlaylistSearchRequest>(true)
        .response_schema::<SonosPlaylistSearchDto>(200, "Matching native occurrences and a revision-bound continuation"),
        cx.route(
            &Op::post(
                "/sonos/playlists/track", "sonos_playlist_track", TAG,
                "Play or queue one revision-bound native saved playlist occurrence (play_favorite or add_to_queue permission)",
            ),
            |s, c, req| answer(body::<SonosPlaylistTrackRequest>(req)
                .and_then(|r| s.sonos_playlist_track(c, &r))),
        )
        .request_schema::<SonosPlaylistTrackRequest>(true)
        .response_schema::<SonosPlaylistTrackDto>(200, "The selected native track's playback or confirmed queue insertion"),
        cx.route(
            &Op::post(
                "/sonos/playlists/tracks", "sonos_playlist_tracks", TAG,
                "Play or queue 1-10 revision-bound native saved playlist occurrences in supplied order (play_favorite or add_to_queue permission)",
            ),
            |s, c, req| answer(body::<SonosPlaylistTracksRequest>(req)
                .and_then(|r| s.sonos_playlist_tracks(c, &r))),
        )
        .request_schema::<SonosPlaylistTracksRequest>(true)
        .response_schema::<SonosPlaylistTracksDto>(200, "The ordered native selection's queue replacement or confirmed insertion"),
        cx.route(
            &Op::post(
                "/sonos/playlists/play", "play_sonos_playlist", TAG,
                "Replace the queue with a saved Sonos playlist and play it (play_favorite permission)",
            ),
            |s, c, req| answer(body::<PlaySonosPlaylistRequest>(req)
                .and_then(|r| s.play_sonos_playlist(c, &r))),
        )
        .request_schema::<PlaySonosPlaylistRequest>(true)
        .response_schema::<OutcomeDto>(200, "The native playlist is playing"),
        cx.route(
            &Op::post(
                "/sonos/playlists/save", "save_sonos_playlist", TAG,
                "Save the current group queue as a new native playlist without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<SaveSonosPlaylistRequest>(req)
                .and_then(|r| s.save_sonos_playlist(c, &r))),
        )
        .request_schema::<SaveSonosPlaylistRequest>(true)
        .response_schema::<SavedSonosPlaylistDto>(200, "A new playlist confirmed on the Sonos household"),
        cx.route(
            &Op::post(
                "/sonos/playlists/rename", "rename_sonos_playlist", TAG,
                "Rename a reviewed native playlist without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<RenameSonosPlaylistRequest>(req)
                .and_then(|r| s.rename_sonos_playlist(c, &r))),
        )
        .request_schema::<RenameSonosPlaylistRequest>(true)
        .response_schema::<ManagedSonosPlaylistDto>(200, "The renamed entry confirmed in its original household"),
        cx.route(
            &Op::post(
                "/sonos/playlists/remove", "remove_sonos_playlist", TAG,
                "Permanently remove a reviewed native playlist without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<RemoveSonosPlaylistRequest>(req)
                .and_then(|r| s.remove_sonos_playlist(c, &r))),
        )
        .request_schema::<RemoveSonosPlaylistRequest>(true)
        .response_schema::<ManagedSonosPlaylistDto>(200, "The native playlist was confirmed removed"),
    ];
    routes.extend(edit_routes(cx));
    routes
}

fn edit_routes(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.route(
            &Op::post(
                "/sonos/playlists/create", "create_sonos_playlist", TAG,
                "Create a native playlist from 1-10 selected Spotify tracks or episodes without changing playback (save_sonos_playlist permission)",
            ),
            |s, c, req| answer(body::<CreateSonosPlaylistRequest>(req)
                .and_then(|r| s.create_sonos_playlist(c, &r))),
        )
        .request_schema::<CreateSonosPlaylistRequest>(true)
        .response_schema::<CreatedSonosPlaylistDto>(200, "The new playlist's complete requested order was confirmed"),
        cx.route(
            &Op::post(
                "/sonos/playlists/add-tracks", "add_tracks_to_sonos_playlist", TAG,
                "Add 1-10 explicit Spotify tracks or episodes to a reviewed native playlist without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<AddTracksToSonosPlaylistRequest>(req)
                .and_then(|r| s.add_tracks_to_sonos_playlist(c, &r))),
        )
        .request_schema::<AddTracksToSonosPlaylistRequest>(true)
        .response_schema::<AddedTracksToSonosPlaylistDto>(200, "The saved playlist confirmed with the ordered Spotify selection added"),
        cx.route(
            &Op::post(
                "/sonos/playlists/append-tracks", "append_sonos_playlist_tracks", TAG,
                "Append 1-10 observed queue or saved-playlist occurrences to an existing native playlist without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<AppendSonosPlaylistTracksRequest>(req)
                .and_then(|r| s.append_sonos_playlist_tracks(c, &r))),
        )
        .request_schema::<AppendSonosPlaylistTracksRequest>(true)
        .response_schema::<AppendedSonosPlaylistDto>(200, "The existing saved playlist was confirmed with the selected occurrences appended"),
        cx.route(
            &Op::post(
                "/sonos/playlists/remove-tracks", "remove_sonos_playlist_tracks", TAG,
                "Remove a revision-bound contiguous saved-playlist block without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<RemoveSonosPlaylistTracksRequest>(req)
                .and_then(|r| s.remove_sonos_playlist_tracks(c, &r))),
        )
        .request_schema::<RemoveSonosPlaylistTracksRequest>(true)
        .response_schema::<EditedSonosPlaylistDto>(200, "The complete saved playlist was confirmed after removal"),
        cx.route(
            &Op::post(
                "/sonos/playlists/move-tracks", "move_sonos_playlist_tracks", TAG,
                "Move a revision-bound contiguous saved-playlist block before an original position without changing playback (house-config permission)",
            ),
            |s, c, req| answer(body::<MoveSonosPlaylistTracksRequest>(req)
                .and_then(|r| s.move_sonos_playlist_tracks(c, &r))),
        )
        .request_schema::<MoveSonosPlaylistTracksRequest>(true)
        .response_schema::<EditedSonosPlaylistDto>(200, "The complete saved playlist was confirmed in the requested order"),
    ]
}

#[derive(JsonSchema)]
struct PlaylistQuery {
    /// Any room in the household; qualify as Room@S1 or Room@S2 if needed.
    zone: String,
}

fn query(req: &Request) -> Result<PlaylistQuery, Failure> {
    let zone = query_param(req, "zone")?
        .ok_or_else(|| Failure::invalid("name the room: GET /sonos/playlists?zone=<room>"))?;
    Ok(PlaylistQuery { zone })
}

#[derive(JsonSchema)]
struct ContentsQuery {
    zone: String,
    /// An SQ: id, catalog number or unambiguous title; continuations require the exact SQ: id.
    playlist: String,
    /// Number of entries to skip (default 0).
    offset: Option<u32>,
    /// Maximum entries, 1-100 (default 100).
    limit: Option<u32>,
    /// Previous page's opaque revision; required when offset is nonzero.
    expected_revision: Option<String>,
}

fn search_query(req: &Request) -> Result<SonosPlaylistSearchRequest, Failure> {
    let fields = page_fields(req, true)?;
    let request = SonosPlaylistSearchRequest {
        zone: fields.zone,
        playlist: fields.playlist,
        query: query_param(req, "query")?
            .ok_or_else(|| Failure::invalid("search for words with query"))?,
        offset: fields.offset.unwrap_or(0),
        limit: fields.limit.unwrap_or(50),
        expected_revision: fields.expected_revision,
    };
    request.validate()?;
    Ok(request)
}

fn page_fields(req: &Request, search: bool) -> Result<ContentsQuery, Failure> {
    let raw = req.query().unwrap_or_default();
    if raw.len() > 32_768 {
        return Err(Failure::invalid(
            "the saved playlist contents query is too long",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for pair in raw.split('&').filter(|pair| !pair.is_empty()) {
        let (name, _) = pair
            .split_once('=')
            .ok_or_else(|| Failure::invalid("playlist parameters must be name=value pairs"))?;
        let allowed = ["zone", "playlist", "offset", "limit", "expected_revision"].contains(&name)
            || (search && name == "query");
        if !allowed || !seen.insert(name) {
            return Err(Failure::invalid(
                "unknown or repeated saved playlist contents parameter",
            ));
        }
    }
    let number = |name: &str| -> Result<Option<u32>, Failure> {
        whole_number(req, name)?
            .map(|n| u32::try_from(n).map_err(|_| Failure::invalid(format!("{name} is too large"))))
            .transpose()
    };
    Ok(ContentsQuery {
        zone: query_param(req, "zone")?
            .ok_or_else(|| Failure::invalid("name the room with zone"))?,
        playlist: query_param(req, "playlist")?
            .ok_or_else(|| Failure::invalid("select the saved playlist with playlist"))?,
        offset: number("offset")?,
        limit: number("limit")?,
        expected_revision: query_param(req, "expected_revision")?,
    })
}

fn contents_query(req: &Request) -> Result<SonosPlaylistContentsRequest, Failure> {
    let query = page_fields(req, false)?;
    let request = SonosPlaylistContentsRequest {
        zone: query.zone,
        playlist: query.playlist,
        offset: query.offset.unwrap_or(0),
        limit: query.limit.unwrap_or(100),
        expected_revision: query.expected_revision,
    };
    request.validate()?;
    Ok(request)
}
