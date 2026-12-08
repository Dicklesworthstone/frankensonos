//! Direct mode: the CLI finds the speakers itself (SSDP plus any seeds) and
//! acts through the same [`Surface`] the daemon's HTTP API and MCP server
//! use, as the house policy's `cli` client.

use fsonos_api::plan::TransportAction;
use fsonos_api::surface::dj_rehearse::{DjRehearsalDto, DjRehearseRequest};
use fsonos_api::surface::eq::{EqDto, EqRequest, EqSetDto};
use fsonos_api::surface::players::DiscoverDto;
use fsonos_api::surface::players::targets::ResolvedRoomsDto;
use fsonos_api::surface::queue::{QueueAddOutcome, QueueDto, QueueRequest};
use fsonos_api::surface::schedules::{FadePauseRequest, FadeVolumeRequest};
use fsonos_api::surface::sonos_playlists::{PlaySonosPlaylistRequest, SonosPlaylistDto};
use fsonos_api::{
    ActionDto, ActionsQuery, Command, DjMoodsDto, DjStatusDto, ErrorCode, Failure, FavoriteDto,
    HitDto, LineInSourcesDto, OutcomeDto, PlayDto, PlayFavoriteRequest, PlayLineInRequest, RoomDto,
    SearchPlayRequest, SearchRequest, Surface, TransportRequest, UndoDto, ZoneDto, ZoneStateDto,
};
use fsonos_core::HouseholdState;
use fsonos_core::clock::{Clock, SystemClock};
use fsonos_core::inventory::{self, Survey};
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::{SqliteStore, Store as _};
use std::fmt::Write as _;
use std::sync::Mutex;

use crate::config::GlobalArgs;

/// A surveyed LAN, ready to take commands.
pub struct Direct {
    surface: Surface,
    survey: Survey,
}

impl Direct {
    /// Survey the LAN (SSDP for `global.wait`, plus the seeds) and load the
    /// house policy from the data directory (defaults when there is none).
    pub fn survey(global: &GlobalArgs) -> Result<Self, Failure> {
        Self::opened(global, None, true)
    }

    /// Survey the LAN including SSDP and add `doctor_checks` to the doctor's
    /// report.
    pub fn open(
        global: &GlobalArgs,
        doctor_checks: Option<fsonos_api::surface::DoctorChecks>,
    ) -> Result<Self, Failure> {
        Self::opened(global, doctor_checks, false)
    }

    /// With `known_first`, the seeds and remembered players are asked
    /// before any discovery window ([`inventory::survey_known_first`]).
    fn opened(
        global: &GlobalArgs,
        doctor_checks: Option<fsonos_api::surface::DoctorChecks>,
        known_first: bool,
    ) -> Result<Self, Failure> {
        let seeds = global.seed_addrs()?;
        let data_dir = global.data_dir();
        let wait = global.wait();
        let lan = global.lan()?;
        let survey = if known_first {
            inventory::survey_known_first(
                &*lan,
                &seeds,
                || crate::known_players::remembered(data_dir.as_deref()),
                wait,
            )?
        } else {
            inventory::survey_known(
                &*lan,
                &seeds,
                &crate::known_players::remembered_households(data_dir.as_deref()),
                wait,
            )?
        };
        crate::known_players::remember_survey(data_dir.as_deref(), &survey);
        let policy = match global.data_dir() {
            Some(dir) => crate::daemon::policy(&dir)?,
            None => Policy::default(),
        };
        // The surface starts from this survey and only surveys again if it
        // has to (after a regroup, say).
        let first = Mutex::new(Some(survey.households.clone()));
        let again: fsonos_api::surface::Survey = Box::new(move |transport| {
            if let Some(households) = first.lock().ok().and_then(|mut f| f.take()) {
                return Ok(households);
            }
            Ok(inventory::survey_known(
                transport,
                &seeds,
                &crate::known_players::remembered_households(data_dir.as_deref()),
                wait,
            )?
            .households)
        });
        let mut surface =
            Surface::new(lan, again, policy, Box::new(SystemClock)).with_dj(Box::new(
                crate::dj::SpotifyDj::new(global.data_dir().map(|d| d.join(crate::dj::MOODS_FILE))),
            ));
        if let Some(dir) = global.data_dir() {
            surface = crate::daemon::with_action_log(surface, &dir, "cli");
            surface = crate::spotify_sources::install(surface, &dir, None);
        }
        if let Some(checks) = doctor_checks {
            surface = surface.with_doctor_checks(checks);
        }
        Ok(Self { surface, survey })
    }

    /// The surveyed households, or `NOT_READY` with what the survey saw when
    /// no room answered.
    pub fn households(&self) -> Result<&[HouseholdState], Failure> {
        let households = &self.survey.households;
        if households.iter().any(|h| !h.rooms.is_empty()) {
            return Ok(households);
        }
        let mut parts = vec!["no Sonos rooms answered".to_string()];
        if let Some(err) = &self.survey.ssdp_error {
            parts.push(format!("SSDP failed: {err}"));
        }
        if !self.survey.unreachable.is_empty() {
            parts.push(format!(
                "{} player(s) found but unreadable",
                self.survey.unreachable.len()
            ));
        }
        let detail = parts.join("; ");
        Err(Failure::new(ErrorCode::NotReady, detail).with_hint(NO_PLAYERS_HINT))
    }

    /// Log an action the CLI carried out itself, outside the planned paths
    /// (setup's test play, a stream's restore).
    pub fn log_done(&self, intent: String, result: String) {
        self.surface.log_done(&Client::Cli, intent, result);
    }

    pub fn setup_test_play(
        &self,
        request: &fsonos_api::surface::setup_play::TestPlayRequest,
    ) -> Result<fsonos_api::surface::setup_play::TestPlayReport, Failure> {
        self.households()?;
        self.surface.setup_test_play(&Client::Cli, request)
    }

    /// Plan a command as `tool` and carry it out under the house policy.
    pub fn run(
        &self,
        tool: &str,
        plan: impl FnOnce(&fsonos_api::plan::Rooms<'_>) -> Result<Command, Failure>,
    ) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.control(&Client::Cli, tool, plan)
    }

    /// Ramp rooms to a volume over a fade (`volume --fade`), as the CLI.
    pub fn fade_volume(&self, req: &FadeVolumeRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.fade_volume_to(&Client::Cli, req)
    }

    /// Fade a room's group out and pause it (`pause --fade`), as the CLI.
    pub fn fade_out(&self, req: &FadePauseRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.fade_out(&Client::Cli, req)
    }

    /// [`Self::run`] for the commands that accept a set of rooms (`all`,
    /// `everywhere`, a multi-room alias): one command per room or group,
    /// carried out and logged as a single action.
    pub fn run_set(
        &self,
        tool: &str,
        plan: impl FnOnce(&fsonos_api::plan::Rooms<'_>) -> Result<Vec<Command>, Failure>,
    ) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.control_set(&Client::Cli, tool, plan)
    }

    /// Group from the requested rooms' current topology, including no-ops.
    pub fn group(&self, request: &fsonos_api::GroupRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.group(&Client::Cli, request)
    }

    /// Ungroup the original selected rooms in their current membership order.
    pub fn ungroup(&self, request: &fsonos_api::ZoneRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.ungroup(&Client::Cli, request)
    }

    /// Announce `req` as the CLI, the players fetching the clip from
    /// `announcements`' listener.
    pub fn announce(
        self,
        announcements: fsonos_api::surface::announce::Announcements,
        req: &fsonos_api::surface::announce::AnnounceRequest,
    ) -> Result<fsonos_api::surface::announce::AnnounceDto, Failure> {
        self.households()?;
        self.surface
            .with_announcements(announcements)
            .announce(&Client::Cli, req)
    }

    /// Every zone with its live transport state.
    pub fn zones(&self) -> Result<Vec<ZoneDto>, Failure> {
        self.households()?;
        self.surface.zones(&Client::Cli)
    }

    /// The zone `room` plays in.
    pub fn zone(&self, room: &str) -> Result<ZoneDto, Failure> {
        self.households()?;
        self.surface.zone(&Client::Cli, room)
    }

    pub fn now_playing(&self) -> Result<fsonos_api::NowPlayingDto, Failure> {
        self.households()?;
        self.surface.now_playing(&Client::Cli)
    }

    /// What `zone` is doing right now.
    pub fn status(&self, zone: &str) -> Result<ZoneStateDto, Failure> {
        self.households()?;
        self.surface.zone_state(&Client::Cli, zone)
    }

    /// What played lately, newest first (`recent_plays`); `zone` narrows it
    /// to that room's group.
    pub fn history(&self, zone: Option<&str>, limit: usize) -> Result<Vec<PlayDto>, Failure> {
        self.surface.recent_plays(&Client::Cli, zone, limit)
    }

    /// Read an exclusive cursor page from the local listening archive.
    pub fn history_page(
        &self,
        zone: Option<&str>,
        query: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<fsonos_api::PlayPageDto, Failure> {
        self.surface
            .search_history_page(&Client::Cli, zone, query, before, limit)
    }

    /// A page of the queue `zone`'s group plays from.
    pub fn queue(&self, zone: &str, offset: u32, limit: u32) -> Result<QueueDto, Failure> {
        self.households()?;
        self.surface.queue(&Client::Cli, zone, offset, limit)
    }

    /// Add a Spotify item or a native favorite to the selected groups' queues
    /// (`add_to_queue`), logged for `fsonos undo`.
    pub fn queue_request(&self, req: &QueueRequest) -> Result<QueueAddOutcome, Failure> {
        self.households()?;
        self.surface.queue_request_targets(&Client::Cli, req)
    }

    /// The tone of the room `zone` (`get_eq`).
    pub fn get_eq(&self, zone: &str) -> Result<EqDto, Failure> {
        self.households()?;
        self.surface.get_eq(&Client::Cli, zone)
    }

    /// Change a room's tone (`set_eq`), logged for `fsonos undo`.
    pub fn set_eq(&self, req: &EqRequest) -> Result<EqSetDto, Failure> {
        self.households()?;
        self.surface.set_eq(&Client::Cli, req)
    }

    /// The DJ in `zone`'s group (`dj_status`). The DJ runs in the daemon,
    /// so from here this shows the zone's steering, not a running DJ.
    pub fn dj_status(&self, zone: &str) -> Result<DjStatusDto, Failure> {
        self.households()?;
        self.surface.dj_status(&Client::Cli, zone)
    }

    /// The set the DJ would play in `req.zone`'s group (`dj_rehearse`),
    /// planned from the library, history and steering in the data directory.
    pub fn dj_rehearse(&self, req: &DjRehearseRequest) -> Result<DjRehearsalDto, Failure> {
        self.households()?;
        self.surface.dj_rehearse(&Client::Cli, req)
    }

    /// The independent groups of a room, alias or all, on one virtual clock.
    pub fn dj_rehearse_set(
        &self,
        req: &DjRehearseRequest,
    ) -> Result<fsonos_api::surface::dj_rehearse_set::DjRehearsalSetDto, Failure> {
        self.households()?;
        self.surface.dj_rehearse_set(&Client::Cli, req)
    }

    /// The DJ's moods and programs, and the steering now (`dj_moods`).
    pub fn dj_moods(&self, zone: Option<&str>) -> Result<DjMoodsDto, Failure> {
        if zone.is_some() {
            self.households()?;
        }
        self.surface.dj_moods(&Client::Cli, zone)
    }

    /// Search the library and `req.zone`'s favorites and play one ranked
    /// result (`search_and_play`).
    pub fn search_and_play(&self, req: &SearchPlayRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.search_and_play(&Client::Cli, req)
    }

    /// The library (and `req.zone`'s favorites) searched for `req.query`.
    pub fn search(&self, req: &SearchRequest) -> Result<Vec<HitDto>, Failure> {
        if req.zone.is_some() {
            self.households()?;
        }
        self.surface.search_library(&Client::Cli, req)
    }

    pub fn resolve_rooms(&self, target: &str) -> Result<ResolvedRoomsDto, Failure> {
        self.households()?;
        self.surface.resolve_rooms(&Client::Cli, target)
    }

    pub fn control_transport(
        &self,
        request: &TransportRequest,
        action: TransportAction,
    ) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface
            .control_transport(&Client::Cli, request, action)
    }

    /// Every room with its household, zone and aliases.
    pub fn rooms(&self) -> Result<Vec<RoomDto>, Failure> {
        self.households()?;
        self.surface.rooms(&Client::Cli)
    }

    /// The favorites of `zone`'s household.
    pub fn favorites(&self, zone: &str) -> Result<Vec<FavoriteDto>, Failure> {
        self.households()?;
        self.surface.favorites(&Client::Cli, zone)
    }

    /// Playlists saved on the selected Sonos household.
    pub fn sonos_playlists(&self, zone: &str) -> Result<Vec<SonosPlaylistDto>, Failure> {
        self.households()?;
        self.surface.sonos_playlists(&Client::Cli, zone)
    }

    /// The doctor's report, even when nothing answered.
    pub fn doctor(&self, client: &Client) -> Result<fsonos_core::doctor::Report, Failure> {
        self.surface.doctor(client)
    }

    /// Undo the newest logged action (only the CLI's own with `own_only`).
    pub fn undo(&self, own_only: bool, force: bool) -> Result<UndoDto, Failure> {
        self.households()?;
        Ok(UndoDto::from(self.surface.undo_forced(
            &Client::Cli,
            own_only,
            force,
        )?))
    }

    /// The CLI's own newest undoable action, without touching the speakers.
    pub fn preview_undo(&self) -> Result<Option<ActionDto>, Failure> {
        self.surface.preview_undo(&Client::Cli)
    }

    /// Undo exactly the CLI's action `id`, only while it is still the CLI's
    /// newest undoable one.
    pub fn undo_checked(&self, id: i64) -> Result<UndoDto, Failure> {
        self.households()?;
        self.surface.undo_checked(&Client::Cli, id)
    }

    /// Play a favorite of `req.zone`'s household.
    pub fn play_favorite(&self, req: &PlayFavoriteRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.play_favorite(&Client::Cli, req)
    }

    pub fn play_sonos_playlist(
        &self,
        req: &PlaySonosPlaylistRequest,
    ) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.play_sonos_playlist(&Client::Cli, req)
    }

    pub fn tv_input(&self, request: &fsonos_api::ZoneRequest) -> Result<OutcomeDto, Failure> {
        self.households()?;
        self.surface.tv_input(&Client::Cli, request)
    }

    /// Native inputs on the selected household, without changing playback.
    pub fn line_in_sources(&self, zone: &str) -> Result<LineInSourcesDto, Failure> {
        self.households()?;
        self.surface.line_in_sources(&Client::Cli, zone)
    }

    /// A native input uses the shared playback policy, action log and undo.
    pub fn play_line_in(&self, req: &PlayLineInRequest) -> Result<OutcomeDto, Failure> {
        req.validate()?;
        self.households()?;
        self.surface.play_line_in(&Client::Cli, req)
    }

    /// Every player found, by household then room.
    #[must_use]
    pub fn discover(&self) -> DiscoverDto {
        DiscoverDto::from(&self.survey)
    }
}

/// A full discovery pass under the CLI's house policy.
pub fn discover(global: &GlobalArgs) -> Result<DiscoverDto, Failure> {
    let policy = match global.data_dir() {
        Some(dir) => crate::daemon::policy(&dir)?,
        None => Policy::default(),
    };
    crate::daemon::surface(global, policy)?.discover(&Client::Cli)
}

/// What to try when no player answered: where seeds come from, and the
/// networks no seed gets through.
pub const NO_PLAYERS_HINT: &str = "Name one speaker per household with --seed <ip> or \
     FSONOS_SEEDS (the Sonos app shows each speaker's address under Settings > System > About \
     My System); `fsonos setup` saves them, and that is enough across routed subnets, where \
     discovery does not reach. From a guest or client-isolated Wi-Fi the speakers cannot be \
     reached at all: join the main network. Under launchd, macOS needs Local Network \
     permission (docs/DEPLOY.md).";

/// `fsonos discover` as text: one player per line, or, with none, what to
/// try.
#[must_use]
pub fn discover_text(d: &DiscoverDto) -> String {
    if d.players.is_empty() {
        return format!("no players found\n  hint: {NO_PLAYERS_HINT}\n");
    }
    d.players.iter().fold(String::new(), |mut out, p| {
        let generation = &p.generation;
        // Writing to a String cannot fail.
        let _ = writeln!(
            out,
            "{:<24} {generation}  {:<18} {:<15} {}{}",
            p.room,
            p.model,
            p.ip,
            p.household,
            p.grouped()
        );
        out
    })
}

/// `fsonos zones` as text: one group per line.
#[must_use]
pub fn zones_text(zones: &[ZoneDto]) -> String {
    zones.iter().fold(String::new(), |mut out, z| {
        let _ = write!(
            out,
            "{:<4} {:<40} {}",
            z.household,
            z.members.join(" + "),
            z.transport_state
        );
        if !z.degraded.is_empty() {
            let _ = write!(out, "  (degraded: {})", z.degraded.join(", "));
        }
        out.push('\n');
        out
    })
}

/// The action log in the data directory, newest first (no LAN needed).
pub fn actions(global: &GlobalArgs, query: &ActionsQuery) -> Result<Vec<ActionDto>, Failure> {
    let dir = crate::daemon::data_dir(global)?;
    let path = dir.join(crate::daemon::DB_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let store = SqliteStore::open(&path).map_err(|e| {
        Failure::new(
            ErrorCode::Internal,
            format!("cannot open {}: {e}", path.display()),
        )
    })?;
    let listed = store
        .recent_actions(&query.filter())
        .map_err(|e| Failure::new(ErrorCode::Internal, e.to_string()))?;
    Ok(listed.iter().map(ActionDto::from).collect())
}

/// `fsonos log` as text: one action per line, newest first.
#[must_use]
pub fn actions_text(actions: &[ActionDto]) -> String {
    if actions.is_empty() {
        return "no actions logged\n".to_string();
    }
    actions.iter().fold(String::new(), |mut out, a| {
        let undo = if a.undoable { "" } else { "  (not undoable)" };
        let _ = writeln!(
            out,
            "#{:<5} {:<12} {:<10} {} -> {} [{}]{undo}",
            a.id, a.client, a.surface, a.intent, a.result, a.decision
        );
        out
    })
}

/// `fsonos undo --preview` as text: the action, and how to undo exactly it.
#[must_use]
pub fn undo_preview_text(next: Option<&ActionDto>) -> String {
    next.map_or_else(
        || "nothing of the CLI's to undo\n".to_owned(),
        |a| {
            format!(
                "#{} {} -> {}\nundo exactly this with: fsonos undo --id {}\n",
                a.id, a.intent, a.result, a.id
            )
        },
    )
}

/// A line per play, newest first: when (local time), the room, what.
#[must_use]
pub fn history_text(plays: &[PlayDto]) -> String {
    if plays.is_empty() {
        return "no plays recorded\n".to_owned();
    }
    let offset = *SystemClock.now().offset();
    let mut text = String::new();
    for play in plays {
        let when = chrono::DateTime::from_timestamp(play.played_at, 0).map_or_else(
            || play.played_at.to_string(),
            |t| {
                t.with_timezone(&offset)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            },
        );
        let room = play.room.as_deref().unwrap_or("a room no longer seen");
        let what = match (&play.title, &play.artist) {
            (Some(title), Some(artist)) => format!("{title} — {artist}"),
            (Some(title), None) => title.clone(),
            _ => play.source_uri.clone(),
        };
        let _ = writeln!(text, "{when}  {room}: {what}");
    }
    text
}

/// Render the current page and its continuation, when older plays exist.
pub fn history_page_text(page: &fsonos_api::PlayPageDto) -> String {
    let mut text = history_text(&page.items);
    if let Some(before) = &page.next_before {
        let _ = writeln!(
            text,
            "Older plays: repeat this history command with --before {before}"
        );
    }
    text
}

/// `fsonos status` as text.
#[must_use]
pub fn status_text(state: &ZoneStateDto) -> String {
    let mut out = format!(
        "{} [{}]: {}",
        state.zone.members.join(" + "),
        state.zone.household,
        state.transport_state
    );
    if let Some(notice) = state.playback_notice() {
        let _ = write!(out, "\n  {notice}");
    }
    if let Some(error) = &state.track_error {
        let _ = write!(out, "\n  Track details unavailable: {error}");
    }
    if let Some(track) = &state.track {
        let title = track.title.as_deref().unwrap_or(&track.uri);
        let _ = write!(out, "\n  {title}");
        if let Some(by) = &track.creator {
            let _ = write!(out, " by {by}");
        }
        if let Some(n) = track.queue_position {
            let _ = write!(out, " (queue #{n})");
        }
    }
    match (state.volume, state.mute) {
        (Some(volume), Some(true)) => {
            let _ = write!(out, "\n  volume {volume} (muted)");
        }
        (Some(volume), _) => {
            let _ = write!(out, "\n  volume {volume}");
        }
        (None, Some(true)) => out.push_str("\n  muted"),
        (None, _) => {}
    }
    if let Some(group) = state.group_volume {
        let _ = write!(out, "\n  group volume {group}");
    }
    if let Some(mode) = state.play_mode_text() {
        let _ = write!(out, "\n  {mode}");
    }
    out.push('\n');
    out
}

/// One line per room: its household, its zone, and its aliases.
#[must_use]
pub fn rooms_text(rooms: &[RoomDto]) -> String {
    rooms.iter().fold(String::new(), |mut out, r| {
        let _ = write!(out, "{} [{}]", r.name, r.household);
        if r.zone != r.name {
            let _ = write!(out, " in {}'s zone", r.zone);
        }
        if !r.aliases.is_empty() {
            let _ = write!(out, "  aliases: {}", r.aliases.join(", "));
        }
        out.push('\n');
        out
    })
}

/// `fsonos favorites` as text: numbered, as `play --favorite <n>` accepts.
#[must_use]
pub fn favorites_text(favorites: &[FavoriteDto]) -> String {
    if favorites.is_empty() {
        return "no favorites in this household\n".to_string();
    }
    favorites
        .iter()
        .enumerate()
        .fold(String::new(), |mut out, (i, f)| {
            let _ = writeln!(out, "{:>3}. {}  ({})", i + 1, f.title, f.kind);
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsonos_api::surface::players::PlayerDto;

    #[test]
    fn status_distinguishes_a_renderer_error_from_an_ordinary_stop() {
        let mut value = serde_json::json!({
            "zone": zone(&["Den"], "stopped", &[]),
            "transport_state": "stopped"
        });
        for status in [
            None,
            Some("OK"),
            Some("ERROR_OCCURRED"),
            Some("FUTURE_STATUS"),
        ] {
            value["transport_status"] = serde_json::json!(status);
            let state: ZoneStateDto = serde_json::from_value(value.clone()).unwrap();
            let text = status_text(&state);
            assert!(text.starts_with("Den [S1]: stopped"));
            match status {
                Some("ERROR_OCCURRED") => {
                    assert!(text.contains("Playback error reported by the speaker"));
                }
                Some("FUTURE_STATUS") => {
                    assert!(text.contains("Renderer status: FUTURE_STATUS"));
                }
                _ => assert_eq!(text, "Den [S1]: stopped\n"),
            }
        }
    }

    #[test]
    fn status_retains_usable_state_when_track_details_are_unavailable() {
        let state: ZoneStateDto = serde_json::from_value(serde_json::json!({
            "zone": zone(&["Den"], "playing", &[]),
            "transport_state": "playing", "volume": 18, "mute": true,
            "track_error": "position read failed"
        }))
        .unwrap();
        assert_eq!(
            status_text(&state),
            "Den [S1]: playing\n  Track details unavailable: position read failed\n  volume 18 (muted)\n"
        );
    }

    #[test]
    fn history_reads_a_line_per_play_newest_first() {
        assert_eq!(history_text(&[]), "no plays recorded\n");
        let text = history_text(&[
            PlayDto {
                room: Some("Kitchen".into()),
                source_uri: "spotify:track:0SimHistory000000001".into(),
                title: Some("Aria".into()),
                artist: Some("Glenn Gould".into()),
                played_at: 1_791_403_200,
            },
            PlayDto {
                room: None,
                source_uri: "x-rincon-mp3radio://stream.example.invalid/a.mp3".into(),
                title: None,
                artist: None,
                played_at: 1_791_399_600,
            },
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].starts_with("2026-10-0"), "{text}");
        assert!(
            lines[0].ends_with("  Kitchen: Aria — Glenn Gould"),
            "{text}"
        );
        assert!(
            lines[1].ends_with(": x-rincon-mp3radio://stream.example.invalid/a.mp3")
                && lines[1].contains("a room no longer seen"),
            "{text}"
        );
    }

    fn zone(members: &[&str], state: &str, degraded: &[&str]) -> ZoneDto {
        ZoneDto {
            coordinator_room: members[0].into(),
            members: members.iter().map(|m| (*m).to_string()).collect(),
            transport_state: state.into(),
            household: "S1".into(),
            degraded: degraded.iter().map(|m| (*m).to_string()).collect(),
        }
    }

    #[test]
    fn zones_render_one_line_per_group() {
        let text = zones_text(&[
            zone(&["Den", "Kitchen"], "playing", &[]),
            zone(&["Studio"], "stopped", &["Studio"]),
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("S1   Den + Kitchen") && lines[0].ends_with("playing"));
        assert!(lines[1].ends_with("stopped  (degraded: Studio)"), "{text}");
    }

    #[test]
    fn discover_renders_players_or_says_none() {
        let d = DiscoverDto {
            players: vec![PlayerDto {
                room: "Den".into(),
                id: "RINCON_DEN".into(),
                model: "Sonos One".into(),
                generation: "S2".into(),
                ip: "192.0.2.10".into(),
                household: "S2".into(),
                coordinator_room: "Living Room".into(),
            }],
            unreachable: Vec::new(),
            ssdp_error: None,
        };
        let text = discover_text(&d);
        assert!(
            text.starts_with("Den")
                && text.contains(" S2  Sonos One")
                && text.contains("192.0.2.10")
                && text.contains("S2 (in Living Room's group)")
        );
        let empty = DiscoverDto {
            players: Vec::new(),
            ..d
        };
        let none = discover_text(&empty);
        assert!(none.starts_with("no players found\n  hint: "), "{none}");
        assert!(
            none.contains("--seed <ip>")
                && none.contains("About My System")
                && none.contains("guest or client-isolated Wi-Fi")
                && none.contains("Local Network permission"),
            "{none}"
        );
    }
}
