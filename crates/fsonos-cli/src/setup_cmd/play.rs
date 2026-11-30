//! `fsonos setup --test-play <room>`: proof the house plays, softly. A
//! favorite plays in the room's group at volume 10 for a few seconds. A
//! Spotify track comes first, since a household needs one for the DJ;
//! otherwise any track, then a station. Containers would replace the queue. Then
//! core's zone snapshot puts the group back exactly as it was: members,
//! levels, source and position, and transport. A group that had nothing
//! loaded is stopped again: Sonos has no way to unload a source, so the test
//! track stays loaded but stopped, and the step says so. This is the one
//! step that changes playback, and only when asked.

use fsonos_core::doctor::Status;
use fsonos_core::favorites::{self, Favorite, FavoriteKind};
use fsonos_core::snapshot::{self, MemberLevel, SnapshotSource, ZoneSnapshot};
use fsonos_core::{HouseholdState, control, resolve_room};
use fsonos_proto::Transport;
use fsonos_types::TransportState;
use std::time::Duration;

use super::{Step, StepOutcome};

/// The level every room of the group plays the test at.
pub const TEST_VOLUME: u8 = 10;
/// How long the test plays before the group is put back.
pub const LISTEN: Duration = Duration::from_secs(5);

/// The favorite to test with: a Spotify track first, then any track, a
/// station. Containers replace the queue, whose contents a snapshot cannot restore.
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

/// Play a favorite softly in `room`'s group for `listen`, then put the group
/// back.
pub fn test_play<T: Transport + ?Sized>(
    t: &T,
    households: &[HouseholdState],
    room: &str,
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
    let favorites = match favorites::list(t, households, &coordinator) {
        Ok(found) => found,
        Err(e) => return outcome(Status::Fail, format!("the favorites: {e}"), None),
    };
    let Some(favorite) = pick(&favorites) else {
        return outcome(
            Status::Warn,
            format!("{room}'s household needs a track or station favorite for test playback"),
            Some(
                "In the Sonos app, add a Spotify track (or any station) to My Sonos, then run setup again.",
            ),
        );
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
    let played = favorites::play(t, households, &coordinator, favorite).map_err(|e| e.to_string());
    let state = played.as_ref().ok().and_then(|()| {
        std::thread::sleep(listen);
        control::playback(t, households, &coordinator)
            .ok()
            .map(|p| p.transport.state)
    });
    let restored = snapshot::restore(t, households, &before);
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
    let title = &favorite.title;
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
                let result = test_play(&fault, &[house], leader, Duration::ZERO, 0);
                assert_eq!(result.status, Status::Fail, "{}", result.summary);
                assert!(fault.injected.get());
                assert_eq!(fault.playback_writes.get(), 0);
                assert_eq!(soap::get_volume(&fault.lan, host).unwrap(), 24);
                assert_eq!(soap::get_volume(&fault.lan, peer).unwrap(), 37);
            }
        }
    }
}
