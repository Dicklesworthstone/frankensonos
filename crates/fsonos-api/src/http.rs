//! The HTTP routes, over a shared [`Surface`].
//!
//! | Route | Body | Answer |
//! |---|---|---|
//! | `GET /health` | | [`crate::HealthDto`] |
//! | `GET /openapi.json` | | the OpenAPI document of every other route |
//! | `GET /events?since=<id>` | | server-sent events as the house changes ([`crate::events`]); resumes after `Last-Event-ID` or `since` |
//! | `GET /zones` | | `[ZoneDto]` |
//! | `GET /players` | | `[PlayerDto]`: every player, by household and room |
//! | `POST /discovery/refresh` | `{}` | [`crate::surface::players::DiscoverDto`]: freshly discovered players, unreachable addresses and multicast diagnostics |
//! | `GET /rooms` | | `[RoomDto]`: every room, its household and zone, and the aliases that name it |
//! | `GET /rooms/resolve` | | `ResolvedRoomsDto`: the rooms and whole groups a target (a room, an alias, `all`) addresses |
//! | `GET /zones/{room}` | | [`crate::ZoneDto`] (`room` is percent-decoded) |
//! | `GET /zones/{room}/state` | | [`crate::ZoneStateDto`] |
//! | `GET /zones/{room}/queue?offset=<n>&limit=<n>` | | [`crate::surface::queue::QueueDto`] |
//! | `GET /zones/{room}/queue/search?q=<words>` | | revision-bound metadata matches and the examined range; continue with `next_offset` and `expected_revision` |
//! | `GET /zones/{room}/eq` | | [`crate::surface::eq::EqDto`]: the room's bass, treble and loudness |
//! | `GET /zones/{room}/play-mode` | | the group's shuffle and repeat, and whether the DJ owns its queue |
//! | `GET /zones/{room}/crossfade` | | the coordinator's crossfade setting and queue selection |
//! | `POST /crossfade` | [`crate::surface::queue::CrossfadeRequest`] | confirmed crossfade without changing playback |
//! | `GET /favorites?zone=<room>` | | `[FavoriteDto]` of the room's household |
//! | `GET /favorites/current?zone=<room>` | | observed current track/station and a revision for saving |
//! | `GET /favorites/inspect?zone=<room>&favorite=<id>` | | exact native favorite and a revision for editing |
//! | `POST /favorites/save` | [`crate::surface::favorite_management::SaveFavoriteRequest`] | confirmed native favorite, without playback changes |
//! | `POST /favorites/rename` | [`crate::surface::favorite_management::RenameFavoriteRequest`] | renamed native favorite at its observed revision |
//! | `POST /favorites/remove` | [`crate::surface::favorite_management::RemoveFavoriteRequest`] | exact favorite confirmed absent from its household |
//! | `GET /line-in?zone=<room>` | | [`crate::LineInSourcesDto`]: native inputs in the destination household |
//! | `POST /tv-input` | [`crate::ZoneRequest`] | [`crate::OutcomeDto`]: select the home-theater room's local TV input |
//! | `POST /line-in/play` | [`crate::PlayLineInRequest`] | [`crate::OutcomeDto`]: play a native input while retaining the queue |
//! | `POST /play/favorite` | [`crate::PlayFavoriteRequest`] | [`crate::OutcomeDto`] |
//! | `GET /sonos/playlists?zone=<room>` | | native saved Sonos playlists, with household-local SQ: ids |
//! | `GET /sonos/playlists/contents?zone=<room>&playlist=<id>` | | ordered native saved contents with revision-bound continuation; changes no playback |
//! | `GET /sonos/playlists/search?zone=<room>&playlist=<id>&query=<words>` | | find original track occurrences by title, artist and album with revision-bound continuation |
//! | `POST /sonos/playlists/play` | [`crate::surface::sonos_playlists::PlaySonosPlaylistRequest`] | [`crate::OutcomeDto`]: replaces the queue and plays the saved playlist |
//! | `POST /sonos/playlists/track` | [`crate::surface::sonos_playlists::SonosPlaylistTrackRequest`] | [`crate::surface::sonos_playlists::SonosPlaylistTrackDto`]: plays or queues one observed native track |
//! | `POST /sonos/playlists/tracks` | [`crate::surface::sonos_playlists::SonosPlaylistTracksRequest`] | [`crate::surface::sonos_playlists::SonosPlaylistTracksDto`]: plays or queues an ordered native occurrence selection |
//! | `POST /sonos/playlists/save` | [`crate::surface::sonos_playlists::SaveSonosPlaylistRequest`] | [`crate::surface::sonos_playlists::SavedSonosPlaylistDto`]: saves the current queue as a new native playlist |
//! | `POST /sonos/playlists/rename` | [`crate::surface::sonos_playlists::RenameSonosPlaylistRequest`] | [`crate::surface::sonos_playlists::ManagedSonosPlaylistDto`]: renames an exact native playlist at its observed revision |
//! | `POST /sonos/playlists/remove` | [`crate::surface::sonos_playlists::RemoveSonosPlaylistRequest`] | [`crate::surface::sonos_playlists::ManagedSonosPlaylistDto`]: permanently removes an exact native playlist, leaving playback unchanged |
//! | `POST /library/play` | [`crate::SearchPlayRequest`] | [`crate::OutcomeDto`] |
//! | `GET /library/search?q=<text>&zone=<room>&limit=<n>` | | `[HitDto]`: the owner's library, and the room's favorites |
//! | `GET /spotify/search` | | Spotify catalog results for the signed-in account; changes no playback |
//! | `GET /library/browse` | | the synced library's tracks, albums or playlists, with no Spotify or speaker request |
//! | `GET /library/playlist?playlist_uri=<uri>` | | a synced playlist's tracks in order, and how much of it is cached, with no Spotify or speaker request |
//! | `GET /history?zone=<room>&limit=<n>` | | `[PlayDto]`: what played, newest first |
//! | `GET /history/page?limit=<n>&before=<cursor>` | | a page of recorded plays with its next cursor |
//! | `POST /setup/test-play` | `{ "room", "track"? }` | Five-second setup probe, with verified playback and restoration |
//! | `GET /doctor` | | the doctor report (`schema`, `exit_code`, `counts`, `checks`) |
//! | `GET /diagnostics/warnings` | | the daemon's own warnings: storming kinds and every kind this day with per-hour counts ([`crate::WarningsHealth`]) |
//! | `GET /actions?client=&since=&limit=` | | `[ActionDto]`, newest first |
//! | `POST /undo` | [`crate::UndoRequest`] | [`crate::UndoDto`] |
//! | `GET /undo/preview` | | the `ActionDto` an undo would put back, or `null`; changes nothing |
//! | `POST /undo/checked` | the previewed action's id | [`crate::UndoDto`]: undoes it only while it is still the newest |
//! | `GET /policy` | | [`crate::surface::house_policy::PolicyDto`]: the house policy, and the caller under it |
//! | `GET /rooms/configuration` | | [`crate::surface::room_config::RoomConfigurationDto`]: all saved aliases/defaults and their revision |
//! | `POST /rooms/configuration` | [`crate::surface::room_config::RoomConfigureRequest`] | [`crate::surface::room_config::RoomConfiguredDto`]: one revision-bound alias/default edit without speaker I/O |
//! | `POST /play` | [`crate::PlayRequest`] | [`OutcomeDto`] |
//! | `POST /sources/control` | [`crate::surface::source_control::ReviewedSourceRequest`] | playback or insertion receipts for the exact audience reviewed with `/rooms/resolve` |
//! | `POST /play/tracks` | [`crate::surface::queue::PlayTracksRequest`] | [`OutcomeDto`]: replace the queue with 1–10 ordered tracks or episodes and start at the first |
//! | `POST /queue` | [`crate::surface::queue::QueueRequest`] | [`crate::surface::queue::QueueAddedDto`] |
//! | `POST /queue/tracks` | [`crate::surface::queue::QueueTracksRequest`] | quietly inserts 1–10 ordered tracks or episodes next or at the end |
//! | `POST /queue/play`, `/queue/remove`, `/queue/move` | the entries, by position and URI, at the queue's revision | play one, remove a run, or move them without restarting playback; edits report whether a complete undo backup was saved |
//! | `POST /play-mode` | the zone and its shuffle and repeat | [`crate::OutcomeDto`], undoable |
//! | `POST /pause`, `/resume`, `/next`, `/previous` | [`crate::TransportRequest`] | [`crate::OutcomeDto`], optionally bound to a room resolution revision |
//! | `POST /ungroup` | [`crate::ZoneRequest`] | [`crate::OutcomeDto`] |
//! | `POST /seek` | [`crate::SeekRequest`] | [`crate::OutcomeDto`] |
//! | `POST /volume` | [`crate::VolumeRequest`] | [`crate::OutcomeDto`] |
//! | `POST /mute` | [`crate::MuteRequest`] | [`crate::OutcomeDto`] |
//! | `POST /volume/fade`, `/pause/fade` | `FadeVolumeRequest`, `FadePauseRequest` | [`crate::OutcomeDto`]: when the fade is done (a ramp with no fade: once each speaker has started) |
//! | `POST /eq` | [`crate::surface::eq::EqRequest`] | [`crate::surface::eq::EqSetDto`] |
//! | `POST /group` | [`crate::GroupRequest`] | [`crate::OutcomeDto`] |
//! | `POST /move` | `MoveRequest` | [`crate::OutcomeDto`]: the music moves to another room |
//! | `POST /party` | `PartyRequest` | [`crate::OutcomeDto`]: every room of a household in one zone |
//! | `POST /dj/start` | [`crate::DjStartRequest`] | [`crate::OutcomeDto`] |
//! | `GET /scenes` | | `[SceneDto]` ([`crate::surface::scenes`]) |
//! | `GET /scenes/{name}` | | [`crate::surface::scenes::SceneDto`] |
//! | `PUT /scenes/{name}` | none, or a [`crate::surface::scenes::SceneDefinition`] | the `SceneDto` saved from the house as it is, or as the body writes it |
//! | `POST /scenes/{name}/apply` | `{}` | [`crate::surface::scenes::SceneApplyDto`] |
//! | `DELETE /scenes/{name}` | | [`crate::surface::scenes::SceneDeletedDto`] |
//! | `POST /dj/skip`, `/dj/stop` | [`crate::ZoneRequest`] | [`crate::OutcomeDto`] |
//! | `POST /dj/steer` | [`crate::DjSteerRequest`] | [`crate::OutcomeDto`] |
//! | `POST /dj/rehearse` | `DjRehearseRequest` | `DjRehearsalDto`: the set the DJ would play from a time, with each work's reason; plays nothing |
//! | `POST /dj/rehearse-set` | `DjRehearseRequest` | `DjRehearsalSetDto`: independent room-set DJs on one virtual clock, with every group's preview or failure; plays nothing |
//! | `GET /zones/{room}/dj` | | [`crate::DjStatusDto`] |
//! | `GET /dj/moods?zone=<room>` | | [`crate::DjMoodsDto`] (`now` is the room's steering, else the house's program) |
//! | `GET`/`POST /dj/configuration` | `DjConfigureRequest` for writes | editable and effective owner-wide moods/programs; atomic revision-checked saves for future picks |
//! | `GET`/`POST /sleep`, `GET`/`POST /schedules`, `POST /schedules/remove`, `/schedules/pause`, `/schedules/resume` | | sleep timers and schedules: see [`schedules`] |
//! | `POST /schedules/update` | [`crate::surface::schedules::UpdateScheduleRequest`] | [`crate::surface::schedules::ScheduleDto`]: edit a reviewed routine in place for future runs |
//! | `GET`/`POST /announcements`, `GET /announcements/{id}`, `POST /announcements/{id}/cancel` | announcement request, or `{}` to cancel | bounded job status and ownership-checked cancellation; asynchronous delivery |
//! | `POST /announce` | [`crate::surface::announce::AnnounceRequest`] | [`crate::surface::announce::AnnounceDto`] |
//! | `POST /dj/feedback` | [`crate::surface::dj_feedback::DjFeedbackRequest`] | [`crate::surface::dj_feedback::DjFeedbackDto`] |
//! | `GET /dj/preferences` | | [`crate::surface::dj_prefs::PreferencesDto`] |
//! | `POST /dj/preferences` | [`crate::surface::dj_prefs::DjPreferRequest`] | [`crate::surface::dj_prefs::PreferredDto`] |
//! | `GET /dj/sync` | | [`crate::surface::dj_sync::LibrarySyncDto`]: the DJ's library refresh from Spotify |
//! | `POST /dj/sync` | `{}` | [`crate::surface::dj_sync::LibrarySyncDto`]: a refresh started in the background |
//! | `GET /auth/spotify` | | `SignInDto`: whether the daemon is signed in to the owner's Spotify |
//! | `POST /auth/spotify/configure` | `{client_id}` | `SignInDto`: configure the initial app without restarting |
//! | `POST /auth/spotify/begin` | `{}` | `SignInStartDto`: the consent page to open |
//! | `POST /auth/spotify/complete` | `{redirect}`: the address the browser landed on | `SignInDto` |
//! | `GET /auth/spotify/callback` | | where Spotify sends the browser back (the registered redirect URI) |
//! | `GET /` (and `/remote.js`, `/remote.css`) | | the web remote: a page that controls the speakers from a browser ([`remote`]) |
//! | `GET /art?zone=<room>` | | the album art of what the room's group plays: from its own player, or a `302` to a service's public `https` image (`204` when none) |
//! | `GET /dashboard` (and `/dashboard.js`, `/dashboard.css`) | | the listening dashboard |
//! | `GET /studio.js`, `/studio.css` | | the listening studio's script and style |
//! | `GET /icon.svg`, `/apple-touch-icon.png` | | the remote's icons: the page's own, and a phone's home-screen one |
//!
//! Every route first passes the listener's [`WebPolicy`] (a present Origin
//! must be the daemon's own; POSTs must be JSON); the listener itself admits
//! only its own Host names. Failures answer with the code's status and an
//! [`crate::ApiError`] body
//! (`docs/ERRORS.md`). An operation id in the OpenAPI document that names
//! an MCP tool is that tool's, doing the same (the web pages and Spotify's
//! browser callback have ids of their own). Every call runs as its caller ([`Identity`]) under the
//! house policy. Speaker I/O is synchronous inside the handler.

use fastapi::core::{AppConfig, BoxFuture, RouteEntry};
use fastapi::fastapi_openapi;
use fastapi::{
    App, AppBuilder, JsonSchema, Method, OpenApiConfig, PathParams, Request, Response,
    ResponseBody, Route,
};
use fsonos_core::policy::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::future::ready;
use std::sync::Arc;
use std::time::Duration;

use crate::dj::{DjMoodsDto, DjStatusDto};
use crate::failure::{ErrorCode, Failure};
use crate::identity::Identity;
use crate::log::{ActionDto, ActionsQuery, UndoDto, UndoRequest};
use crate::plan::{
    self, Command, DjAction, Rooms, TransportAction, plan_mute_set, plan_play_set, plan_volume_set,
};
use crate::reads::{FavoriteDto, HitDto, PlayDto, RoomDto, ZoneStateDto};
use crate::request::{
    DjStartRequest, DjSteerRequest, GroupRequest, MoveRequest, MuteRequest, PartyRequest,
    PlayFavoriteRequest, PlayRequest, SearchPlayRequest, SearchRequest, TransportRequest,
    VolumeRequest, ZoneRequest,
};
use crate::surface::Surface;
use crate::surface::dj_rehearse::{DjRehearsalDto, DjRehearseRequest};
use crate::web::WebPolicy;
use crate::{ApiError, HealthDto, OutcomeDto, ZoneDto};

mod house_policy;

mod eq;
mod line_in;

mod queue;

mod dj_config;
mod dj_feedback;
mod dj_prefs;
mod dj_sync;
mod schedules;

mod favorite_management;
mod sonos_playlists;
mod spotify_auth;
mod spotify_search;

mod scenes;

mod announce;

pub mod bridge;

mod players;
mod room_config;

mod remote;

/// The API application over `surface`, answering every caller as `client`,
/// with the listener's browser-safety rules (`web`, see [`crate::web`]).
#[must_use]
pub fn app(surface: &Arc<Surface>, identity: &Identity, web: &WebPolicy) -> App {
    let web = Arc::new(web.clone());
    let entries = routes(&Ctx {
        surface,
        identity,
        web: &web,
    });
    let spec = openapi_document(&entries);
    let openapi = Op::get(
        "/openapi.json",
        "openapi",
        DAEMON,
        "This API's OpenAPI document",
    )
    .entry(&web, Box::new(move |_| json_text(&spec)));
    entries
        .into_iter()
        .chain([openapi])
        .fold(
            App::builder().config(
                AppConfig::new()
                    .max_body_size(crate::surface::announce::MAX_ANNOUNCE_REQUEST_BYTES)
                    .request_timeout_ms(crate::surface::announce::ANNOUNCE_TIMEOUT_SECS * 1000),
            ),
            AppBuilder::route_entry,
        )
        .build()
}

/// The OpenAPI document describing `entries`.
fn openapi_document(entries: &[RouteEntry]) -> String {
    let config = OpenApiConfig::new()
        .title("FrankenSonos")
        .version(env!("CARGO_PKG_VERSION"))
        .description(
            "Control the Sonos players of your own households from anywhere on your \
             tailnet. Failures carry a stable `code` (docs/ERRORS.md); an operation id \
             that names an MCP tool is that tool's, doing the same.",
        );
    let documented = entries
        .iter()
        .cloned()
        .fold(App::builder().openapi(config), AppBuilder::route_entry)
        .build();
    documented.openapi_spec().unwrap_or("{}").to_string()
}

const DAEMON: &str = "daemon";
const ZONES: &str = "zones";
const FAVORITES: &str = "favorites";
const CONTROL: &str = "control";
const DJ: &str = "dj";
const LOG: &str = "log";

/// Every route but `/openapi.json`.
fn routes(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    let mut routes = reads(cx);
    routes.extend(house(cx));
    routes.extend(diagnostics(cx));
    routes.extend(house_policy::routes(cx));
    routes.extend(controls(cx));
    routes.extend(eq::routes(cx));
    routes.extend(line_in::routes(cx));
    routes.extend(queue::routes(cx));
    routes.extend(house_verbs(cx));
    routes.extend(announce::routes(cx));
    routes.extend(players::routes(cx));
    routes.extend(room_config::routes(cx));
    routes.extend(scenes::routes(cx));
    routes.extend(dj(cx));
    routes.extend(dj_config::routes(cx));
    routes.extend(dj_feedback::routes(cx));
    routes.extend(dj_prefs::routes(cx));
    routes.extend(dj_sync::routes(cx));
    routes.extend(schedules::routes(cx));
    routes.extend(spotify_auth::routes(cx));
    routes.extend(spotify_search::routes(cx));
    routes.extend(sonos_playlists::routes(cx));
    routes.extend(favorite_management::routes(cx));
    routes.extend(remote::routes(cx));
    routes
}

/// The DJ: start, skip, stop, steer; its status and moods.
fn dj(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    let mut routes = vec![
        cx.route(
            &Op::post(
                "/dj/control",
                "dj_control",
                DJ,
                "Apply one DJ action to the exact room set reviewed with /rooms/resolve",
            ),
            |s, c, req| {
                answer(body::<crate::surface::dj_control::ReviewedDjRequest>(req)
                    .and_then(|request| s.control_reviewed_dj(c, &request)))
            },
        )
        .request_schema::<crate::surface::dj_control::ReviewedDjRequest>(true)
        .response_schema::<OutcomeDto>(200, "Per-group results for the reviewed audience"),
        cx.control_set(
            Op::post(
                "/dj/start",
                "dj_start",
                DJ,
                "Start independent DJs in a room, alias or all selected groups; checks every start before changes",
            ),
            |h, r: &DjStartRequest| plan::plan_dj_start_set(h, r),
        ),
        cx.control_set(
            Op::post(
                "/dj/steer",
                "dj_steer",
                DJ,
                "Steer or clear the DJ direction in each group named by a room, alias or all",
            ),
            |h, r: &DjSteerRequest| plan::plan_dj_steer_set(h, r),
        ),
        cx.route(
            &Op::get(
                "/zones/{room}/dj",
                "dj_status",
                DJ,
                "What the DJ plays in a room's zone, why, what comes next, and how it is steered",
            ),
            |s, c, req| answer(path_room(req).and_then(|room| s.dj_status(c, &room))),
        )
        .response_schema::<DjStatusDto>(200, "The DJ in that zone"),
        cx.route(
            &Op::get(
                "/dj/moods",
                "dj_moods",
                DJ,
                "The DJ's moods and time-of-day programs, and the steering in effect now",
            ),
            |s, c, req| answer(dj_moods_query(req).and_then(|q| s.dj_moods(c, q.zone.as_deref()))),
        )
        .query_schema::<DjMoodsQuery>(false)
        .response_schema::<DjMoodsDto>(200, "The moods and programs"),
        cx.route(
            &Op::post(
                "/dj/rehearse",
                "dj_rehearse",
                DJ,
                "The set the DJ would play in a room's zone from a given time, with each work's reason; it plays and records nothing",
            ),
            |s, c, req| answer(body::<DjRehearseRequest>(req).and_then(|b| s.dj_rehearse(c, &b))),
        )
        .request_schema::<DjRehearseRequest>(true)
        .response_schema::<DjRehearsalDto>(200, "The rehearsed set and its hours"),
        cx.route(
            &Op::post(
                "/dj/rehearse-set", "dj_rehearse_set", DJ,
                "Rehearse every independent group in a room, alias or all target together, with cross-group repeat avoidance; plays and records nothing",
            ),
            |s, c, req| answer(body::<DjRehearseRequest>(req).and_then(|b| s.dj_rehearse_set(c, &b))),
        )
        .request_schema::<DjRehearseRequest>(true)
        .response_schema::<crate::surface::dj_rehearse_set::DjRehearsalSetDto>(200, "Every group's preview or failure"),
    ];
    for (path, id, summary, action) in [
        (
            "/dj/skip",
            "dj_skip",
            "Skip the DJ's current pick in each selected group",
            DjAction::Skip,
        ),
        (
            "/dj/stop",
            "dj_stop",
            "Stop the DJ in each selected group",
            DjAction::Stop,
        ),
    ] {
        routes.push(cx.control_set(
            Op::post(path, id, DJ, summary),
            move |h, r: &ZoneRequest| plan::plan_dj_set(h, r, action),
        ));
    }
    routes
}

/// `GET /dj/moods?zone=<room>`.
#[derive(JsonSchema)]
struct DjMoodsQuery {
    /// A room: `now` is its zone's steering rather than the house's
    /// program.
    zone: Option<String>,
}

fn dj_moods_query(req: &Request) -> Result<DjMoodsQuery, Failure> {
    Ok(DjMoodsQuery {
        zone: query_param(req, "zone")?,
    })
}

/// Moving the music between rooms, and the whole-house party.
fn house_verbs(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.control(
            Op::post(
                "/move",
                "move_playback",
                CONTROL,
                "Move the music a room plays to another room",
            ),
            |h, r: &MoveRequest| plan::plan_move(h, r),
        ),
        cx.control(
            Op::post(
                "/party",
                "group_all",
                CONTROL,
                "Group every room of a household into one zone",
            ),
            |h, r: &PartyRequest| plan::plan_party(h, r),
        ),
    ]
}

/// The daemon's own warnings, for an agent (co55.7).
fn diagnostics(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.route(
            &Op::get(
                "/diagnostics/warnings",
                "diagnostics",
                DAEMON,
                "The daemon's own warnings: the kinds storming now and every kind logged in the \
                 last day, with per-hour counts. Reads no speakers (unlike `doctor`)",
            ),
            |s, c, _| answer(s.warnings(c)),
        )
        .response_schema::<crate::WarningsHealth>(200, "The warnings view"),
    ]
}

/// The daemon and the zones.
fn reads(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.route(
            &Op::get(
                "/events",
                "events",
                DAEMON,
                "The house's changes as server-sent events (text/event-stream); with `?wait=<secs>` (at most 60), the events after `since` as one JSON answer, waiting up to that long for one",
            ),
            |s, c, req| events_route(s, c, req),
        )
        .query_schema::<EventsQuery>(false),
        // Inline and without naming the caller (no tailnet lookup): the
        // probe the CLI tells a running daemon by, answered even when busy.
        Op::get(
            "/health",
            "health",
            DAEMON,
            "Whether the daemon is up, its version, and how its last self-test went",
        )
        .inline()
        .entry(cx.web, {
            let surface = Arc::clone(cx.surface);
            Box::new(move |_| {
                health(
                    surface.data_dir(),
                    surface.live_health(),
                    &surface.room_names(),
                )
            })
        })
        .response_schema::<HealthDto>(200, "The daemon answers"),
        cx.route(
            &Op::post("/setup/test-play", "setup_test_play", DAEMON, "Play a five-second sample in a room and restore the group"),
            |s, c, req| {
                answer(body::<crate::surface::setup_play::TestPlayRequest>(req)
                    .and_then(|request| s.setup_test_play(c, &request)))
            },
        )
        .request_schema::<crate::surface::setup_play::TestPlayRequest>(true),
        cx.route(
            &Op::get(
                "/doctor",
                "doctor",
                DAEMON,
                "Check this setup; each problem names its fix",
            ),
            |s, c, _| answer(s.doctor(c).map(|r| r.to_json())),
        )
        .response_schema::<serde_json::Value>(
            200,
            "The doctor report: `schema`, `exit_code`, `counts`, `checks`",
        ),
        cx.route(
            &Op::get(
                "/zones",
                "list_zones",
                ZONES,
                "Every zone (playing group), both households",
            ),
            |s, c, _| answer(s.zones(c)),
        )
        .response_schema::<Vec<ZoneDto>>(200, "The zones"),
        cx.route(
            &Op::get(
                "/now-playing",
                "get_now_playing",
                ZONES,
                "Current track and transport for every group across the house",
            ),
            |s, c, _| answer(s.now_playing(c)),
        )
        .response_schema::<crate::NowPlayingDto>(200, "Playback by group"),
        cx.route(
            &Op::get(
                "/rooms",
                "list_rooms",
                ZONES,
                "Every room, its household and zone, and the aliases that name it",
            ),
            |s, c, _| answer(s.rooms(c)),
        )
        .response_schema::<Vec<RoomDto>>(200, "The rooms"),
        cx.route(
            &Op::get(
                "/zones/{room}",
                "get_zone",
                ZONES,
                "The zone a room plays in",
            ),
            |s, c, req| answer(path_room(req).and_then(|room| s.zone(c, &room))),
        )
        .response_schema::<ZoneDto>(200, "The room's zone"),
        cx.route(
            &Op::get(
                "/zones/{room}/state",
                "get_zone_state",
                ZONES,
                "What a room's zone plays, and how loud the room is",
            ),
            |s, c, req| answer(path_room(req).and_then(|room| s.zone_state(c, &room))),
        )
        .response_schema::<ZoneStateDto>(200, "The zone's live state"),
        cx.route(
            &Op::get(
                "/zones/{room}/queue",
                crate::surface::queue::TOOL,
                ZONES,
                "The queue a room's group plays from, a page at a time",
            ),
            |s, c, req| {
                answer(path_room(req).and_then(|room| {
                    let q = queue_query(req)?;
                    s.queue(c, &room, q.offset.unwrap_or(0), q.limit.unwrap_or(50))
                }))
            },
        )
        .query_schema::<QueueQuery>(false)
        .response_schema::<crate::surface::queue::QueueDto>(200, "A page of the queue"),
    ]
}

/// Favorites, the action log and undo.
fn house(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.route(
            &Op::get(
                "/library/search",
                "search_library",
                FAVORITES,
                "Search the owner's library (and a room's favorites) for music",
            ),
            |s, c, req| answer(search_query(req).and_then(|q| s.search_library(c, &q))),
        )
        .query_schema::<SearchQuery>(true)
        .response_schema::<Vec<HitDto>>(200, "The best matches, best first"),
        cx.route(
            &Op::get(
                "/history",
                "recent_plays",
                LOG,
                "What played recently, newest first",
            ),
            |s, c, req| {
                answer(
                    history_query(req)
                        .and_then(|q| s.recent_plays(c, q.zone.as_deref(), q.limit.unwrap_or(20))),
                )
            },
        )
        .query_schema::<HistoryQuery>(false)
        .response_schema::<Vec<PlayDto>>(200, "The recorded plays"),
        cx.route(
            &Op::get(
                "/history/page",
                "listening_history_page",
                LOG,
                "Browse older recorded plays",
            ),
            |s, c, req| {
                answer(history_page_query(req).and_then(|q| {
                    s.search_history_page(
                        c,
                        q.zone.as_deref(),
                        q.query.as_deref(),
                        q.before,
                        q.limit.unwrap_or(20),
                    )
                }))
            },
        )
        .query_schema::<HistoryPageQuery>(false)
        .response_schema::<crate::reads::PlayPageDto>(
            200,
            "Recorded plays and an exclusive continuation",
        ),
        cx.route(
            &Op::get(
                "/favorites",
                "list_favorites",
                FAVORITES,
                "The Sonos favorites of a room's household",
            ),
            |s, c, req| answer(favorites_query(req).and_then(|q| s.favorites(c, &q.zone))),
        )
        .query_schema::<FavoritesQuery>(true)
        .response_schema::<Vec<FavoriteDto>>(200, "The favorites, in the household's order"),
        cx.route(
            &Op::post(
                "/play/favorite",
                "play_favorite",
                FAVORITES,
                "Play one of the household's Sonos favorites",
            ),
            |s, c, req| {
                answer(body::<PlayFavoriteRequest>(req).and_then(|b| s.play_favorite(c, &b)))
            },
        )
        .request_schema::<PlayFavoriteRequest>(true)
        .response_schema::<OutcomeDto>(200, "What was done"),
        cx.route(
            &Op::post(
                "/library/play",
                "search_and_play",
                FAVORITES,
                "Search the library and the room's favorites, then play one ranked result",
            ),
            |s, c, req| {
                answer(body::<SearchPlayRequest>(req).and_then(|b| s.search_and_play(c, &b)))
            },
        )
        .request_schema::<SearchPlayRequest>(true)
        .response_schema::<OutcomeDto>(200, "The selected search result is playing"),
        cx.route(
            &Op::get(
                "/actions",
                "recent_actions",
                LOG,
                "The action log, newest first",
            ),
            |s, c, req| {
                let listed = actions_query(req).and_then(|q| s.recent_actions(c, &q.filter()));
                answer(listed.map(|a| a.iter().map(ActionDto::from).collect::<Vec<_>>()))
            },
        )
        .query_schema::<ActionsQuery>(false)
        .response_schema::<Vec<ActionDto>>(200, "The logged actions"),
        cx.route(
            &Op::post("/undo", "undo_last", LOG, "Undo the newest undoable action"),
            |s, c, req| {
                let plain = UndoRequest {
                    own_only: true,
                    force: false,
                };
                let undone = body_or_default::<UndoRequest>(req, plain)
                    .and_then(|r| s.undo_forced(c, r.own_only, r.force));
                answer(undone.map(UndoDto::from))
            },
        )
        .request_schema::<UndoRequest>(false)
        .response_schema::<UndoDto>(200, "What was undone, if anything"),
    ]
}

/// The speaker controls and the DJ.
fn controls(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    let mut routes = vec![
        cx.route(
            &Op::post(
                "/sources/control",
                "control_source",
                CONTROL,
                "Play or queue one source in the exact room set reviewed with /rooms/resolve",
            ),
            |s, c, req| {
                answer(
                    body::<crate::surface::source_control::ReviewedSourceRequest>(req)
                        .and_then(|request| s.control_reviewed_source(c, &request)),
                )
            },
        )
        .request_schema::<crate::surface::source_control::ReviewedSourceRequest>(true)
        .response_schema::<crate::surface::source_control::ReviewedSourceOutcome>(
            200,
            "Per-group playback or queue insertion results for the reviewed audience",
        ),
        cx.route(
            &Op::post(
                "/tv-input",
                "tv_input",
                CONTROL,
                "Select a home-theater room's TV input (play permission)",
            ),
            |s, c, req| {
                answer(body::<ZoneRequest>(req).and_then(|request| s.tv_input(c, &request)))
            },
        )
        .request_schema::<ZoneRequest>(true)
        .response_schema::<OutcomeDto>(200, "TV input selected"),
        cx.control_set(
            Op::post(
                "/play",
                "play",
                CONTROL,
                "Play a Spotify item, link or stream in every selected group",
            ),
            |h, r: &PlayRequest| plan_play_set(h, r),
        ),
        cx.control_set(
            Op::post(
                "/volume",
                "set_volume",
                CONTROL,
                "Set or change a room's volume, or its group's",
            ),
            |h, r: &VolumeRequest| plan_volume_set(h, r),
        ),
        cx.control_set(
            Op::post("/mute", "mute", CONTROL, "Mute or unmute a room"),
            |h, r: &MuteRequest| plan_mute_set(h, r),
        ),
        cx.route(
            &Op::post(
                "/group",
                "group",
                CONTROL,
                "Move a room into another room's group",
            ),
            |s, c, req| answer(body::<GroupRequest>(req).and_then(|request| s.group(c, &request))),
        )
        .request_schema::<GroupRequest>(true)
        .response_schema::<OutcomeDto>(200, "What was done"),
        cx.control(
            Op::post(
                "/seek",
                "seek",
                CONTROL,
                "Move within the track a zone is on",
            ),
            |h, r: &crate::request::SeekRequest| plan::plan_seek(h, r),
        ),
        cx.route(
            &Op::post(
                "/ungroup",
                "ungroup",
                CONTROL,
                "Take a room, or every room of a set, out of its group",
            ),
            |s, c, req| answer(body::<ZoneRequest>(req).and_then(|request| s.ungroup(c, &request))),
        )
        .request_schema::<ZoneRequest>(true)
        .response_schema::<OutcomeDto>(200, "What was done"),
    ];
    for (path, id, summary, action) in [
        (
            "/pause",
            "pause",
            "Pause a room's zone",
            TransportAction::Pause,
        ),
        (
            "/resume",
            "resume",
            "Resume a room's zone",
            TransportAction::Resume,
        ),
        (
            "/next",
            "next",
            "Skip to the next track",
            TransportAction::Next,
        ),
        (
            "/previous",
            "previous",
            "Go back a track",
            TransportAction::Previous,
        ),
    ] {
        routes.push(
            cx.route(&Op::post(path, id, CONTROL, summary), move |s, c, req| {
                answer(
                    body::<TransportRequest>(req).and_then(|r| s.control_transport(c, &r, action)),
                )
            })
            .request_schema::<TransportRequest>(true)
            .response_schema::<OutcomeDto>(200, "What was done"),
        );
    }
    routes
}

/// What every route works with.
struct Ctx<'a> {
    surface: &'a Arc<Surface>,
    identity: &'a Identity,
    web: &'a Arc<WebPolicy>,
}

impl Ctx<'_> {
    /// The route `op`, doing `work` on the surface as the listener's caller.
    fn route<F>(&self, op: &Op, work: F) -> RouteEntry
    where
        F: Fn(&Surface, &Client, &mut Request) -> Response + Send + Sync + 'static,
    {
        self.route_shared(op, move |surface, client, request| {
            work(surface, client, request)
        })
    }

    /// A bounded background operation retains the admitted shared surface.
    fn route_shared<F>(&self, op: &Op, work: F) -> RouteEntry
    where
        F: Fn(&Arc<Surface>, &Client, &mut Request) -> Response + Send + Sync + 'static,
    {
        let (surface, identity) = (Arc::clone(self.surface), self.identity.clone());
        op.entry(
            self.web,
            Box::new(move |req| {
                let client = identity.of(req);
                work(&surface, &client, req)
            }),
        )
    }

    /// A control route: parse the JSON body as `B`, plan it, carry it out.
    /// The action is logged under the operation id (the MCP tool's name).
    fn control<B, P>(&self, op: Op, plan: P) -> RouteEntry
    where
        B: DeserializeOwned + fastapi_openapi::JsonSchema + 'static,
        P: Fn(&Rooms<'_>, &B) -> Result<Command, Failure> + Send + Sync + 'static,
    {
        let tool = op.id;
        self.route(&op, move |surface, client, req| {
            answer(body::<B>(req).and_then(|b| surface.control(client, tool, |h| plan(h, &b))))
        })
        .request_schema::<B>(true)
        .response_schema::<OutcomeDto>(200, "What was done")
    }

    /// A control route for the verbs that accept a *set* of rooms
    /// (`all`/`everywhere` or a multi-room alias): the plan resolves to one
    /// command per room or group, carried out as a single logged action.
    fn control_set<B, P>(&self, op: Op, plan: P) -> RouteEntry
    where
        B: DeserializeOwned + fastapi_openapi::JsonSchema + 'static,
        P: Fn(&Rooms<'_>, &B) -> Result<Vec<Command>, Failure> + Send + Sync + 'static,
    {
        let tool = op.id;
        self.route(&op, move |surface, client, req| {
            answer(body::<B>(req).and_then(|b| surface.control_set(client, tool, |h| plan(h, &b))))
        })
        .request_schema::<B>(true)
        .response_schema::<OutcomeDto>(200, "What was done")
    }
}

/// One route as the OpenAPI document names it.
#[derive(Clone, Copy)]
struct Op {
    method: Method,
    path: &'static str,
    /// The operation id: the name of the MCP tool doing the same, if any.
    id: &'static str,
    tag: &'static str,
    summary: &'static str,
    /// Answered on the worker that took it rather than on a thread of its
    /// own: only for a call that cannot take long, so it is answered even
    /// when every off-thread place is taken (`/health`).
    inline: bool,
}

impl Op {
    const fn get(
        path: &'static str,
        id: &'static str,
        tag: &'static str,
        summary: &'static str,
    ) -> Self {
        Self {
            method: Method::Get,
            path,
            id,
            tag,
            summary,
            inline: false,
        }
    }

    /// Mark the route inline (see the `inline` field).
    const fn inline(self) -> Self {
        Self {
            inline: true,
            ..self
        }
    }

    const fn post(
        path: &'static str,
        id: &'static str,
        tag: &'static str,
        summary: &'static str,
    ) -> Self {
        Self {
            method: Method::Post,
            ..Self::get(path, id, tag, summary)
        }
    }

    /// The route: `handle` behind `web`'s checks (a `POST` must also be
    /// JSON), documented with the error answers it can give.
    fn entry(&self, web: &Arc<WebPolicy>, handle: Handler) -> RouteEntry {
        let write = self.method == Method::Post;
        let may_have_mutated = (self.method != Method::Get && self.id != "refresh_discovery")
            || self.id == "spotify_sign_in_callback";
        let web = Arc::clone(web);
        let route = Route::new(self.method, self.path)
            .operation_id(self.id)
            .summary(self.summary)
            .tag(self.tag);
        let (handle, inline) = (Arc::new(handle), self.inline);
        let entry = RouteEntry::from_route(route, move |_, req| {
            if let Err(refused) = web.admit(req, write) {
                return Box::pin(ready(refused.http_response())) as BoxFuture<'_, Response>;
            }
            if inline {
                return Box::pin(ready(handle(req))) as BoxFuture<'_, Response>;
            }
            // The work runs on a thread of its own (see `crate::off_thread`):
            // a call that takes long holds none of the listener's workers.
            let stand_in = Request::new(req.method(), req.path().to_owned());
            let mut owned = std::mem::replace(req, stand_in);
            let handle = Arc::clone(&handle);
            match crate::off_thread::off_thread(move || handle(&mut owned)) {
                Ok(working) => Box::pin(async move {
                    working.await.unwrap_or_else(|| {
                        crate::off_thread::interrupted(may_have_mutated).http_response()
                    })
                }) as BoxFuture<'_, Response>,
                Err(busy) => Box::pin(ready(busy.http_response())) as BoxFuture<'_, Response>,
            }
        });
        error_answers(entry, matches!(self.method, Method::Post | Method::Put))
    }
}

/// A route's work, after the browser-safety checks passed.
type Handler = Box<dyn Fn(&mut Request) -> Response + Send + Sync>;

/// Document each status the API can fail with and the codes it carries
/// (only writes are refused for their media type).
fn error_answers(mut entry: RouteEntry, write: bool) -> RouteEntry {
    let mut by_status: BTreeMap<u16, Vec<&str>> = BTreeMap::new();
    for code in ErrorCode::ALL {
        if write || code != ErrorCode::UnsupportedMediaType {
            by_status
                .entry(code.status())
                .or_default()
                .push(code.as_str());
        }
    }
    for (status, codes) in by_status {
        let codes = codes.join(", ");
        entry = entry.response_schema::<ApiError>(status, format!("{codes} (docs/ERRORS.md)"));
    }
    entry
}

fn health(
    data_dir: Option<&std::path::Path>,
    live: Option<crate::LiveHealth>,
    rooms: &[String],
) -> Response {
    let body = HealthDto {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        selftest: data_dir
            .and_then(fsonos_core::selftest::last_run)
            .map(|(at, passed)| crate::SelftestHealth { at, passed }),
        live,
        disk: data_dir
            .and_then(|dir| fsonos_core::doctor::disk::space(dir).ok())
            .map(|space| crate::DiskHealth {
                verdict: space.verdict().into(),
                free_bytes: space.free,
                total_bytes: space.total,
            }),
        store: fsonos_core::store::faults::last().map(|fault| crate::StoreHealth {
            kind: fault.kind.as_str().into(),
            failures: fault.count,
            last_secs_ago: fault.ago.as_secs(),
        }),
        warnings: warnings(rooms),
    };
    Response::json(&body).expect("HealthDto serializes")
}

/// The daemon's warnings for `/health`: the always-present view
/// ([`crate::surface::warnings_view`]), or absent while none was logged in
/// the last day.
fn warnings(rooms: &[String]) -> Option<crate::WarningsHealth> {
    let view = crate::surface::warnings_view(rooms);
    (!view.storming.is_empty() || !view.kinds.is_empty()).then_some(view)
}

fn json_text(text: &str) -> Response {
    Response::ok()
        .header("content-type", b"application/json".to_vec())
        .body(ResponseBody::Bytes(text.as_bytes().to_vec()))
}

fn body<B: DeserializeOwned>(req: &mut Request) -> Result<B, Failure> {
    let bytes = req.take_body().into_bytes();
    serde_json::from_slice(&bytes).map_err(|e| {
        Failure::invalid(format!("the request body is not valid for this route: {e}"))
            .with_hint("Send a JSON object with the fields docs/ERRORS.md and the API docs name.")
    })
}

fn path_room(req: &Request) -> Result<String, Failure> {
    let raw = req
        .get_extension::<PathParams>()
        .and_then(|p| p.get("room"))
        .unwrap_or_default();
    percent_decode(raw)
        .ok_or_else(|| Failure::invalid(format!("room {raw:?} is not valid percent-encoded UTF-8")))
}

/// A query parameter, percent-decoded (`+` is a space); `Ok(None)` when it
/// is absent.
fn query_param(req: &Request, name: &str) -> Result<Option<String>, Failure> {
    let prefix = format!("{name}=");
    let Some(raw) = req
        .query()
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix(prefix.as_str()))
    else {
        return Ok(None);
    };
    percent_decode(&raw.replace('+', " "))
        .map(Some)
        .ok_or_else(|| {
            Failure::invalid(format!("{name} {raw:?} is not valid percent-encoded UTF-8"))
        })
}

/// `GET /favorites?zone=<room>`.
#[derive(JsonSchema)]
struct FavoritesQuery {
    /// Any room of the household.
    zone: String,
}

fn favorites_query(req: &Request) -> Result<FavoritesQuery, Failure> {
    let zone = query_param(req, "zone")?.ok_or_else(|| {
        Failure::invalid("name the room: GET /favorites?zone=<room>")
            .with_hint("Add ?zone=<room>; any room of the household will do.")
    })?;
    Ok(FavoritesQuery { zone })
}

/// `GET /library/search?q=<words>&zone=<room>&limit=<n>`.
#[derive(JsonSchema)]
struct SearchQuery {
    /// What to look for (see `SearchRequest::query`).
    q: String,
    /// A room: its household's favorites are searched too.
    zone: Option<String>,
    /// 1 to 50, default 10.
    limit: Option<usize>,
}

fn search_query(req: &Request) -> Result<SearchRequest, Failure> {
    let q = SearchQuery {
        q: query_param(req, "q")?.ok_or_else(|| {
            Failure::invalid("say what to look for: GET /library/search?q=<words>")
        })?,
        zone: query_param(req, "zone")?,
        limit: whole_number(req, "limit")?,
    };
    Ok(SearchRequest {
        query: q.q,
        zone: q.zone,
        limit: q.limit,
    })
}

/// `GET /history?zone=<room>&limit=<n>`: one zone's plays, or everyone's.
#[derive(JsonSchema)]
struct HistoryQuery {
    /// A room: only its group's plays.
    zone: Option<String>,
    /// At most this many, newest first (default 20, at most 500).
    limit: Option<usize>,
}

fn history_query(req: &Request) -> Result<HistoryQuery, Failure> {
    let limit = whole_number(req, "limit")?;
    if limit.is_some_and(|n| n == 0 || n > 500) {
        return Err(Failure::invalid("limit must be 1 to 500"));
    }
    Ok(HistoryQuery {
        zone: query_param(req, "zone")?,
        limit,
    })
}

#[derive(JsonSchema)]
struct HistoryPageQuery {
    zone: Option<String>,
    limit: Option<usize>,
    /// Literal title, artist or source match across the retained archive (at most 200 characters).
    query: Option<String>,
    /// Exclusive recording id from the preceding page.
    before: Option<i64>,
}

fn history_page_query(req: &Request) -> Result<HistoryPageQuery, Failure> {
    let window = history_query(req)?;
    let before = query_param(req, "before")?
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| Failure::invalid("before must be a positive history cursor"))
        })
        .transpose()?;
    let query = query_param(req, "query")?;
    let query = crate::reads::history_search_query(query.as_deref())?.map(str::to_owned);
    Ok(HistoryPageQuery {
        zone: window.zone,
        limit: window.limit,
        query,
        before,
    })
}

/// `GET /zones/{room}/queue?offset=<n>&limit=<n>`.
#[derive(JsonSchema)]
struct QueueQuery {
    /// Tracks to skip from the start (default 0).
    offset: Option<u32>,
    /// At most this many (default 50, at most 100).
    limit: Option<u32>,
}

fn queue_query(req: &Request) -> Result<QueueQuery, Failure> {
    let number = |name: &str| -> Result<Option<u32>, Failure> {
        whole_number(req, name)?
            .map(|n| u32::try_from(n).map_err(|_| Failure::invalid(format!("{name} is too large"))))
            .transpose()
    };
    let limit = number("limit")?;
    if limit.is_some_and(|n| n == 0 || n > crate::surface::queue::MAX_PAGE) {
        return Err(Failure::invalid(format!(
            "limit must be 1 to {}",
            crate::surface::queue::MAX_PAGE
        )));
    }
    Ok(QueueQuery {
        offset: number("offset")?,
        limit,
    })
}

/// A non-negative whole-number query parameter.
fn whole_number(req: &Request, name: &str) -> Result<Option<usize>, Failure> {
    query_param(req, name)?
        .map(|v| {
            v.parse::<usize>()
                .map_err(|_| Failure::invalid(format!("{name} must be a whole number, got {v:?}")))
        })
        .transpose()
}

/// `GET /events?since=<id>`: resume after event `since` (or the
/// `Last-Event-ID` header); by default only events from now on.
#[derive(JsonSchema)]
struct EventsQuery {
    /// The last event id the client has seen.
    since: Option<u64>,
    /// Answer once, as JSON, waiting up to this many seconds (at most 60)
    /// for an event, instead of streaming.
    wait: Option<u64>,
}

/// `GET /events`: the server-sent events, or with `?wait=<secs>` one JSON
/// answer (a long poll; see [`Surface::events_after`]).
fn events_route(s: &Surface, c: &Client, req: &Request) -> Response {
    match s
        .events(c)
        .and_then(|bus| Ok((events_query(req, &bus)?, bus)))
    {
        Ok((
            EventsQuery {
                since,
                wait: Some(wait),
            },
            bus,
        )) => {
            crate::events::poll_response(bus, since.unwrap_or_default(), Duration::from_secs(wait))
        }
        Ok((q, bus)) => crate::events::response(bus, q.since.unwrap_or_default()),
        Err(failure) => failure.http_response(),
    }
}

fn events_query(req: &Request, bus: &crate::events::EventBus) -> Result<EventsQuery, Failure> {
    let header = req
        .headers()
        .get("last-event-id")
        .map(|v| String::from_utf8_lossy(v).trim().to_string());
    let since = match header.or(query_param(req, "since")?) {
        None => bus.last_id(),
        Some(raw) => raw.parse().map_err(|_| {
            Failure::invalid(format!(
                "since / Last-Event-ID must be an event id, got {raw:?}"
            ))
        })?,
    };
    let wait = whole_number(req, "wait")?.map(|n| u64::try_from(n).unwrap_or(u64::MAX));
    Ok(EventsQuery {
        since: Some(since),
        wait,
    })
}

/// `GET /actions`' optional `client`, `since` and `limit`.
fn actions_query(req: &Request) -> Result<ActionsQuery, Failure> {
    let number = |name: &str| -> Result<Option<i64>, Failure> {
        query_param(req, name)?
            .map(|v| {
                v.parse::<i64>().map_err(|_| {
                    Failure::invalid(format!("{name} must be a whole number, got {v:?}"))
                })
            })
            .transpose()
    };
    Ok(ActionsQuery {
        client: query_param(req, "client")?,
        since: number("since")?,
        limit: number("limit")?.map(|n| usize::try_from(n.max(0)).unwrap_or(0)),
    })
}

/// A JSON body, or `default` when the body is empty.
fn body_or_default<B: DeserializeOwned>(req: &mut Request, default: B) -> Result<B, Failure> {
    let json = crate::web::sends_json(req);
    let bytes = req.take_body().into_bytes();
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(default);
    }
    // A POST was held to this already; a PUT with a body is held here.
    if !json {
        return Err(Failure::new(
            ErrorCode::UnsupportedMediaType,
            "a request body must be sent as Content-Type: application/json",
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| Failure::invalid(format!("the request body is not valid for this route: {e}")))
}

/// Decode `%XX` escapes (and nothing else) into UTF-8 text.
#[must_use]
pub fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn answer<T: Serialize>(result: Result<T, Failure>) -> Response {
    match result {
        Ok(value) => Response::json(&value).unwrap_or_else(|e| {
            Failure::new(crate::ErrorCode::Internal, e.to_string()).http_response()
        }),
        Err(failure) => failure.http_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding_handles_room_names() {
        assert_eq!(percent_decode("Kitchen").unwrap(), "Kitchen");
        assert_eq!(percent_decode("Living%20Room").unwrap(), "Living Room");
        assert_eq!(
            percent_decode("Ada%E2%80%99s%20Studio").unwrap(),
            "Ada\u{2019}s Studio"
        );
        assert_eq!(percent_decode("Den%40S1").unwrap(), "Den@S1");
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
        assert_eq!(percent_decode("%FF"), None);
    }
}
