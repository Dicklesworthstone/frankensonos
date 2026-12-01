//! `fsonos setup --test-play <room>` plays a short sample at volume 10.
//! The explicit track probe exercises the household's Spotify renderer. With
//! no track specified, setup prefers a Spotify favorite, then another track
//! or station. Containers would replace the queue. The zone snapshot restores
//! levels, source, position and transport. A group that had nothing
//! loaded is stopped again: Sonos has no way to unload a source, so the test
//! track stays loaded but stopped, and the step says so. This is the one
//! step that changes playback, and only when asked.

use fsonos_core::doctor::Status;
use fsonos_core::favorites::{self, Favorite, FavoriteKind};
use fsonos_core::snapshot::{self, MemberLevel, SnapshotSource, ZoneSnapshot};
use fsonos_core::{HouseholdState, control, resolve_room};
use fsonos_proto::Transport;
use fsonos_types::{PlayerId, TransportState};
use std::time::Duration;

use super::{Step, StepOutcome};

/// The level every room of the group plays the test at.
pub const TEST_VOLUME: u8 = 10;
/// How long the test plays before the group is put back.
pub const LISTEN: Duration = Duration::from_secs(5);

/// Prefer a Spotify track, then another track, then a station. Containers replace the queue, whose contents a snapshot cannot restore.
#[must_use]
pub fn pick(favorites: &[Favorite]) -> Option<&Favorite> {
    let spotify = |f: &&Favorite| f.uri.as_deref().is_some_and(|u| u.contains("spotify"));
    let of = |kind: FavoriteKind| move |f: &&Favorite| f.kind == kind && f.uri.is_some();
    favorites
        .iter()
        .filter(of(FavoriteKind::Track))
        .find(spotify)
        .or_else(|| favorites.iter().find(of(FavoriteKind::Track)))
        .or_else(|| favorites.iter().find(of(FavoriteKind::Stream)))
}

fn outcome(status: Status, summary: impl Into<String>, remedy: Option<&str>) -> StepOutcome {
    let mut outcome = StepOutcome::new(Step::TestPlay, status, summary);
    outcome.remedies = remedy.map(str::to_owned).into_iter().collect();
    outcome
}

/// Volume writes can lose their reply after taking effect. Restore only rooms
/// we attempted, and only when they still show the level requested by setup.
fn restore_test_levels<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    attempted: &[MemberLevel],
) -> Vec<String> {
    let mut errors = Vec::new();
    for level in attempted.iter().rev().filter(|l| l.volume != TEST_VOLUME) {
        let result = control::volume(t, households, &level.player).and_then(|current| {
            if current == TEST_VOLUME {
                control::set_volume(t, households, &level.player, level.volume)?;
            }
            Ok(())
        });
        if let Err(e) = result {
            errors.push(format!(
                "could not restore volume for {}: {e}",
                level.player.0
            ));
        }
    }
    errors
}

fn prepare_levels<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    before: &ZoneSnapshot,
) -> Result<(), String> {
    let mut attempted = 0;
    let mut prepare = || -> Result<(), String> {
        for level in &before.levels {
            attempted += 1;
            if level.volume != TEST_VOLUME {
                control::set_volume(t, households, &level.player, TEST_VOLUME)
                    .map_err(|e| format!("setting the volume for {}: {e}", level.player.0))?;
            }
        }
        // A successful SetVolume acknowledgement can arrive even if the
        // level did not change. Include rooms that joined during preparation.
        let ready = snapshot::capture(t, households, &before.coordinator, before.captured_at)
            .map_err(|e| format!("checking the group's test volume: {e}"))?;
        if ready.household != before.household
            || ready.members.len() != before.members.len()
            || !ready.members.iter().all(|p| before.members.contains(p))
            || ready.levels.iter().any(|level| level.volume != TEST_VOLUME)
        {
            return Err("the group's membership or test volume changed".into());
        }
        Ok(())
    };
    if let Err(why) = prepare() {
        let mut errors = vec![why];
        errors.extend(restore_test_levels(
            t,
            households,
            &before.levels[..attempted],
        ));
        return Err(errors.join("; "));
    }
    Ok(())
}

/// Use the same canonical track identity as ordinary CLI and API playback.
pub(super) fn spotify_track(input: &str) -> Result<String, String> {
    let uri = fsonos_api::source::normalize_source_uri(input).map_err(|failure| failure.detail)?;
    if uri.starts_with("spotify:track:") {
        Ok(uri)
    } else {
        Err("test playback requires one Spotify track URI or track share link".into())
    }
}

fn identifies_track(observed: &str, requested: &str) -> bool {
    observed == requested
        || fsonos_proto::didl::spotify_uri_from_renderer_uri(observed).as_deref() == Some(requested)
}

enum Sample<'a> {
    Favorite(Favorite),
    Spotify(&'a str),
}

impl Sample<'_> {
    fn title(&self) -> &str {
        match self {
            Self::Favorite(f) => &f.title,
            Self::Spotify(uri) => uri,
        }
    }

    /// Streams can expose a different track URI for each song. The transport
    /// source identifies the station, while a requested Spotify track must
    /// also match the renderer position.
    fn source_matches(&self, observed: &str) -> bool {
        match self {
            Self::Favorite(favorite) => favorite.uri.as_deref() == Some(observed),
            Self::Spotify(uri) => identifies_track(observed, uri),
        }
    }

    fn start<T: Transport + ?Sized>(
        &self,
        t: &T,
        households: &[HouseholdState],
        coordinator: &PlayerId,
    ) -> Result<(), String> {
        match self {
            Self::Favorite(favorite) => favorites::play(t, households, coordinator, favorite)
                .map_err(|e| e.to_string()),
            Self::Spotify(uri) => control::play_spotify_track(t, households, coordinator, uri, uri)
                .map_err(|e| e.to_string()),
        }
    }
}

/// Play a favorite softly in `room`'s group for `listen`, then put the group
/// back.
pub fn test_play<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    room: &str,
    test_track: Option<&str>,
    listen: Duration,
    now: i64,
) -> StepOutcome {
    let target = match resolve_room(households, room) {
        Ok(target) => target,
        Err(e) => {
            return outcome(
                Status::Fail,
                e.to_string(),
                Some("Name a room that fsonos rooms lists."),
            );
        }
    };
    let (room, coordinator) = (target.room.name.clone(), target.coordinator.id.clone());
    let sample = if let Some(uri) = test_track {
        if let Err(e) = control::check_spotify_source(t, households, &coordinator, uri) {
            return outcome(
                Status::Fail,
                format!("cannot render {uri} in {room}'s household: {e}"),
                Some("Link Spotify and save a Spotify track favorite in this household."),
            );
        }
        Sample::Spotify(uri)
    } else {
        let favorites = match favorites::list(t, households, &coordinator) {
            Ok(found) => found,
            Err(e) => return outcome(Status::Fail, format!("the favorites: {e}"), None),
        };
        let Some(favorite) = pick(&favorites) else {
            return outcome(
                Status::Warn,
                format!("{room}'s household needs a track or station favorite for test playback"),
                Some("In the Sonos app, add a Spotify track or station to My Sonos."),
            );
        };
        Sample::Favorite(favorite.clone())
    };
    let before = match snapshot::capture(t, households, &coordinator, now) {
        Ok(snap) => snap,
        Err(e) => {
            return outcome(
                Status::Fail,
                format!("could not record what {room}'s group is doing first: {e}"),
                None,
            );
        }
    };
    if let Err(why) = prepare_levels(t, households, &before) {
        return outcome(
            Status::Fail,
            format!("test playback did not start in {room}'s group: {why}"),
            Some("Check the group's volumes and members before trying again."),
        );
    }
    let mut trouble = Vec::new();
    let played = sample.start(t, households, &coordinator);
    let observed = played.as_ref().ok().and_then(|()| {
        std::thread::sleep(listen);
        control::playback(t, households, &coordinator).ok()
    });
    let state = observed.as_ref().map(|p| p.transport.state);
    let mut observation_error = None;
    // Even a failed Play reply can follow an accepted source selection.
    // Prove that our source and audience still own the test before restoring
    // transport. A listener may have selected radio or regrouped the room.
    let current = snapshot::capture(t, households, &coordinator, now);
    let ownership_error = match &current {
        Ok(current) if current.household != before.household
            || current.members.len() != before.members.len()
            || !current.members.iter().all(|member| before.members.contains(member)) =>
        {
            Some("the group changed during test playback".to_owned())
        }
        Ok(current) if matches!(&current.source, SnapshotSource::Uri { uri, .. } if sample.source_matches(uri)) => None,
        Ok(_) => Some(format!("another source replaced or prevented {} during test playback", sample.title())),
        Err(error) => Some(format!("could not confirm the test source and group: {error}")),
    };
    if let Some(why) = ownership_error {
        let mut details = vec![why];
        if let Err(error) = &played {
            details.push(format!("playback request failed: {error}"));
        }
        details.extend(restore_test_levels(t, households, &before.levels));
        return outcome(
            Status::Fail,
            details.join("; "),
            Some("Inspect the room's current playback before repeating the test."),
        );
    }
    if let Some(uri) = test_track && played.is_ok()
        && !observed.as_ref().is_some_and(|p| identifies_track(&p.position.uri, uri))
    {
        observation_error = Some(format!("the player did not confirm {uri} as its current track"));
    }
    if observed.as_ref().is_some_and(|p| p.transport.status == "ERROR_OCCURRED") {
        observation_error = Some("the renderer reported ERROR_OCCURRED during test playback".into());
    }
    // Setup never changed grouping or mute. A listener's volume adjustment
    // during the sample also belongs to the listener.
    let restored = snapshot::restore_vetted(
        t, households, &before,
        &[snapshot::Aspect::Source, snapshot::Aspect::Position, snapshot::Aspect::Transport, snapshot::Aspect::Volume],
        &|op| {
            if let snapshot::RestoreOp::SetVolume { player, level } = op {
                let current = control::volume(t, households, player).map_err(|e| e.to_string())?;
                if current != TEST_VOLUME && current != *level {
                    return Err("the room volume changed during test playback".into());
                }
            }
            Ok(op.clone())
        },
    );
    match restored {
        Ok(report) if !report.skipped.is_empty() => trouble.extend(
            report
                .skipped
                .iter()
                .map(|(aspect, why)| format!("not restored: {aspect:?} ({why})")),
        ),
        Ok(_) => {}
        Err(e) => trouble.push(format!("not restored: {e}")),
    }
    let title = sample.title();
    let back = if matches!(before.source, SnapshotSource::Nothing) {
        "then stopped it again (the group had nothing loaded, so the test track stays loaded, stopped)"
    } else {
        "then put it back"
    };
    let cleanup = if trouble.is_empty() {
        String::new()
    } else {
        format!("; {}", trouble.join("; "))
    };
    if let Some(why) = observation_error {
        return outcome(
            Status::Fail,
            format!("{why}{cleanup}"),
            Some("Check the group's current track and Spotify linkage before repeating the test."),
        );
    }
    match (played, state) {
        (Err(why), _) => outcome(
            Status::Fail,
            format!("{title:?} did not start in {room}'s group: {why}{cleanup}"),
            Some("Check the Spotify steps above; then try another room."),
        ),
        (Ok(()), Some(TransportState::Playing)) if trouble.is_empty() => outcome(
            Status::Pass,
            format!(
                "played {title:?} in {room}'s group at volume {TEST_VOLUME} for {} s, {back}",
                listen.as_secs()
            ),
            None,
        ),
        (Ok(()), Some(TransportState::Playing)) => outcome(
            Status::Warn,
            format!(
                "played {title:?} in {room}'s group, but {}",
                trouble.join("; ")
            ),
            Some("Check the room in the Sonos app, and undo anything left behind."),
        ),
        (Ok(()), other) => outcome(
            Status::Fail,
            format!(
                "{title:?} was sent to {room}'s group but it is {}{cleanup}",
                other.map_or_else(
                    || "not answering".to_owned(),
                    |s| format!("{s:?}").to_lowercase()
                )
            ),
            Some("Check the Spotify steps above; then try another room."),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn favorite(id: &str, kind: FavoriteKind, uri: Option<&str>) -> Favorite {
        Favorite {
            id: id.to_owned(),
            title: id.to_owned(),
            kind,
            uri: uri.map(str::to_owned),
            metadata: String::new(),
            description: None,
            art_uri: None,
        }
    }

    #[test]
    fn test_favorites_prefer_spotify_tracks_and_preserve_the_queue() {
        let listed = vec![
            favorite("shortcut", FavoriteKind::Unplayable, None),
            favorite(
                "album",
                FavoriteKind::Container,
                Some("x-rincon-cpcontainer:album"),
            ),
            favorite(
                "station",
                FavoriteKind::Stream,
                Some("x-rincon-mp3radio://stream.example.invalid/a.mp3"),
            ),
            favorite(
                "local",
                FavoriteKind::Track,
                Some("x-file-cifs://nas.example.invalid/a.flac"),
            ),
            favorite(
                "spotify",
                FavoriteKind::Track,
                Some("x-sonos-spotify:spotify%3atrack%3aabc"),
            ),
        ];
        assert_eq!(pick(&listed).map(|f| f.id.as_str()), Some("spotify"));
        assert_eq!(pick(&listed[..4]).map(|f| f.id.as_str()), Some("local"));
        assert_eq!(pick(&listed[..3]).map(|f| f.id.as_str()), Some("station"));
        assert_eq!(pick(&listed[..2]), None);
        assert_eq!(pick(&listed[..1]), None);
    }

    #[test]
    fn explicit_track_tests_the_household_renderer_and_restores_playback() {
        use fsonos_proto::{control as soap, topology::get_zone_group_state};
        use fsonos_sim::SimHousehold;

        let uri = "spotify:track:0123456789ABCDEFGHIJKL";
        let share = "https://open.spotify.com/track/0123456789ABCDEFGHIJKL?si=example";
        assert_eq!(spotify_track(share).unwrap(), uri);
        assert!(spotify_track("spotify:album:0123456789ABCDEFGHIJKL").is_err());
        assert!(identifies_track(
            "x-sonos-spotify:spotify%3atrack%3a0123456789ABCDEFGHIJKL?sid=9",
            uri
        ));
        assert!(!identifies_track("x-rincon-queue:example#0", uri));
        assert!(!identifies_track("spotify:track:1123456789ABCDEFGHIJKL", uri));
        let sim = SimHousehold::standard().spawn().unwrap();
        for room in ["Kitchen", "Living Room"] {
            let host = sim.player(room).unwrap().ip;
            let lan = sim.lan();
            let mut house = HouseholdState::default();
            house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
            let stream = "x-rincon-mp3radio://stream.example.invalid/probe.mp3";
            soap::set_av_transport_uri(&lan, host, stream, "").unwrap();
            soap::play(&lan, host).unwrap();
            let volume = soap::get_volume(&lan, host).unwrap();
            let result = test_play(&lan, &[house], room, Some(uri), Duration::ZERO, 0);
            assert_eq!(result.status, Status::Pass, "{}", result.summary);
            assert!(result.summary.contains(uri));
            assert_eq!(soap::get_media_info(&lan, host).unwrap().uri, stream);
            assert_eq!(soap::get_volume(&lan, host).unwrap(), volume);
            assert_eq!(
                soap::get_transport_info(&lan, host).unwrap().state,
                TransportState::Playing
            );
        }
    }

    #[test]
    fn a_listener_replacing_a_favorite_or_explicit_track_keeps_the_new_source() {
        use fsonos_proto::{ProtoError, control as soap, topology::get_zone_group_state};
        use fsonos_sim::{SimHousehold, SimLan};
        use std::cell::Cell;
        use std::net::IpAddr;

        const STREAM: &str = "x-rincon-mp3radio://stream.example.invalid/takeover.mp3";

        struct Takeover {
            lan: SimLan,
            started: Cell<bool>,
            changed: Cell<bool>,
            queue: Option<String>,
        }

        impl Transport for Takeover {
            fn soap_post(
                &self,
                host: IpAddr,
                path: &str,
                action: &str,
                body: &str,
            ) -> Result<String, ProtoError> {
                let name = action.trim_matches('"').rsplit('#').next().unwrap();
                if name == "GetPositionInfo" && self.started.get() && !self.changed.replace(true) {
                    if let Some(queue) = &self.queue {
                        let source = soap::get_media_info(&self.lan, host)?;
                        let added = soap::enqueue_uri(
                            &self.lan,
                            host,
                            &source.uri,
                            &source.uri_metadata,
                            0,
                            false,
                        )?;
                        soap::set_av_transport_uri(&self.lan, host, queue, "")?;
                        soap::seek_track(&self.lan, host, added.first)?;
                    } else {
                        soap::set_av_transport_uri(&self.lan, host, STREAM, "")?;
                    }
                    soap::play(&self.lan, host)?;
                }
                let reply = self.lan.soap_post(host, path, action, body)?;
                if name == "Play" {
                    self.started.set(true);
                }
                Ok(reply)
            }
        }

        for (same_track, explicit) in [(false, true), (true, true), (false, false)] {
            let sim = SimHousehold::standard().spawn().unwrap();
            let host = sim.player("Kitchen").unwrap().ip;
            let t = Takeover {
                lan: sim.lan(),
                started: Cell::new(false),
                changed: Cell::new(false),
                queue: same_track.then(|| format!("x-rincon-queue:{}#0", sim.player("Kitchen").unwrap().uuid)),
            };
            let mut house = HouseholdState::default();
            house.apply_topology(&get_zone_group_state(&t.lan, host).unwrap());
            let volume = soap::get_volume(&t.lan, host).unwrap();
            let uri = "spotify:track:0123456789ABCDEFGHIJKL";
            let result = test_play(&t, &[house], "Kitchen", explicit.then_some(uri), Duration::ZERO, 0);
            assert!(t.changed.get());
            assert_eq!(result.status, Status::Fail);
            assert!(result.summary.contains("another source replaced"));
            assert_eq!(soap::get_media_info(&t.lan, host).unwrap().uri, t.queue.as_deref().unwrap_or(STREAM));
            if same_track {
                assert!(identifies_track(&soap::get_position_info(&t.lan, host).unwrap().uri, uri));
            }
            assert_eq!(soap::get_volume(&t.lan, host).unwrap(), volume);
        }
    }

    #[test]
    fn a_renderer_error_during_the_listen_interval_fails_the_probe() {
        use fsonos_proto::{ProtoError, control as soap, topology::get_zone_group_state};
        use fsonos_sim::{SimHousehold, SimLan};
        use std::cell::Cell;
        use std::net::IpAddr;

        struct DelayedError {
            lan: SimLan,
            started: Cell<bool>,
            read_once: Cell<bool>,
            injected: Cell<bool>,
        }

        impl Transport for DelayedError {
            fn soap_post(
                &self,
                host: IpAddr,
                path: &str,
                action: &str,
                body: &str,
            ) -> Result<String, ProtoError> {
                let name = action.trim_matches('"').rsplit('#').next().unwrap();
                let reply = self.lan.soap_post(host, path, action, body)?;
                if name == "Play" {
                    self.started.set(true);
                }
                if name == "GetTransportInfo"
                    && self.started.get()
                    && self.read_once.replace(true)
                    && !self.injected.replace(true)
                {
                    return Ok(reply.replace(
                        "<CurrentTransportStatus>OK",
                        "<CurrentTransportStatus>ERROR_OCCURRED",
                    ));
                }
                Ok(reply)
            }
        }

        let sim = SimHousehold::standard().spawn().unwrap();
        let host = sim.player("Kitchen").unwrap().ip;
        let t = DelayedError {
            lan: sim.lan(),
            started: Cell::new(false),
            read_once: Cell::new(false),
            injected: Cell::new(false),
        };
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&t.lan, host).unwrap());
        let volume = soap::get_volume(&t.lan, host).unwrap();
        let uri = "spotify:track:0123456789ABCDEFGHIJKL";
        let result = test_play(&t, &[house], "Kitchen", Some(uri), Duration::ZERO, 0);
        assert!(t.injected.get());
        assert_eq!(result.status, Status::Fail);
        assert!(result.summary.contains("ERROR_OCCURRED"));
        assert_eq!(soap::get_volume(&t.lan, host).unwrap(), volume);
    }

    #[test]
    fn unconfirmed_volume_never_starts_music_and_restores_attempted_rooms() {
        use fsonos_proto::{ProtoError, control as soap, topology::get_zone_group_state};
        use fsonos_sim::{SimHousehold, SimLan};
        use fsonos_types::PlayerId;
        use std::cell::Cell;
        use std::net::IpAddr;

        struct Fault {
            lan: SimLan,
            peer: IpAddr,
            lose_reply: bool,
            injected: Cell<bool>,
            playback_writes: Cell<usize>,
        }

        impl Transport for Fault {
            fn soap_post(
                &self,
                host: IpAddr,
                path: &str,
                action: &str,
                body: &str,
            ) -> Result<String, ProtoError> {
                let name = action.trim_matches('"').rsplit('#').next().unwrap();
                if matches!(name, "Play" | "Stop" | "Pause" | "SetAVTransportURI") {
                    self.playback_writes.set(self.playback_writes.get() + 1);
                }
                if name == "SetVolume" && host == self.peer && !self.injected.replace(true) {
                    if self.lose_reply {
                        self.lan.soap_post(host, path, action, body)?;
                        return Err(ProtoError::Network {
                            target: host.to_string(),
                            detail: "test volume reply lost".into(),
                        });
                    }
                    // Acknowledged without changing the room's level.
                    return self.lan.soap_post(
                        host,
                        path,
                        action,
                        &body.replace(
                            "<DesiredVolume>10</DesiredVolume>",
                            "<DesiredVolume>37</DesiredVolume>",
                        ),
                    );
                }
                self.lan.soap_post(host, path, action, body)
            }
        }

        for (leader, peer_name) in [("Kitchen", "Office"), ("Living Room", "Bedroom")] {
            for lose_reply in [false, true] {
                let sim = SimHousehold::standard().spawn().unwrap();
                let player = sim.player(leader).unwrap();
                let host = player.ip;
                let peer = sim.player(peer_name).unwrap().ip;
                let lan = sim.lan();
                soap::join_group(&lan, peer, &PlayerId(player.uuid.clone())).unwrap();
                soap::set_volume(&lan, host, 24).unwrap();
                soap::set_volume(&lan, peer, 37).unwrap();
                let mut house = HouseholdState::default();
                house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
                let fault = Fault {
                    lan,
                    peer,
                    lose_reply,
                    injected: Cell::new(false),
                    playback_writes: Cell::new(0),
                };
                let result = test_play(&fault, &[house], leader, None, Duration::ZERO, 0);
                assert_eq!(result.status, Status::Fail, "{}", result.summary);
                assert!(fault.injected.get());
                assert_eq!(fault.playback_writes.get(), 0);
                assert_eq!(soap::get_volume(&fault.lan, host).unwrap(), 24);
                assert_eq!(soap::get_volume(&fault.lan, peer).unwrap(), 37);
            }
        }
    }
}
