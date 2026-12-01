//! Moving playback between rooms and whole-house mode, against `fsonos-sim`
//! over real loopback sockets, in both generations.

use fsonos_core::moving::{self, MoveError, MoveMethod};
use fsonos_core::{HouseholdState, control, resolve_room};
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimError, SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::{PlayerId, TransportState};
use std::time::{Duration, Instant};

#[path = "moving_sim/copy_rooms.rs"]
mod copy_rooms;

fn sim() -> SimHandle {
    SimHousehold::builder()
        .s1([
            SimPlayerSpec::new("Kitchen", SimModel::Play5Gen1),
            SimPlayerSpec::new("Office", SimModel::Play5Gen1),
            SimPlayerSpec::new("Den", SimModel::Play5Gen1),
        ])
        .s2([
            SimPlayerSpec::new("Living Room", SimModel::One),
            SimPlayerSpec::new("Bedroom", SimModel::Play1),
        ])
        .spawn()
        .unwrap()
}

fn houses(sim: &SimHandle, lan: &SimLan) -> Vec<HouseholdState> {
    ["Kitchen", "Living Room"]
        .iter()
        .map(|room| {
            let mut st = HouseholdState::default();
            st.apply_topology(&get_zone_group_state(lan, sim.player(room).unwrap().ip).unwrap());
            st
        })
        .collect()
}

fn id(h: &[HouseholdState], room: &str) -> PlayerId {
    resolve_room(h, room).unwrap().player.id.clone()
}

/// `room` plays a two-track Spotify queue, at track 2, 40 s in.
fn play_queue(sim: &SimHandle, lan: &SimLan, room: &str) {
    let h = houses(sim, lan);
    let coord = resolve_room(&h, room).unwrap().coordinator.id.clone();
    control::queue_spotify_tracks(
        lan,
        &h,
        &coord,
        &[
            ("spotify:track:0SimMoveA0000000000001", "First"),
            ("spotify:track:0SimMoveB0000000000002", "Second"),
        ],
    )
    .unwrap()
    .unwrap();
    control::play_queue_from(lan, &h, &coord, 2).unwrap();
    sim.clock().advance(Duration::from_secs(40));
}

/// What `room`'s group is playing: (state, track, position, track URI).
fn playing(lan: &SimLan, h: &[HouseholdState], room: &str) -> (TransportState, u32, u32, String) {
    let coord = resolve_room(h, room).unwrap().coordinator.id.clone();
    let now = control::playback(lan, h, &coord).unwrap();
    (
        now.transport.state,
        now.position.track,
        now.position.position_secs.unwrap_or(0),
        now.position.uri,
    )
}

#[test]
fn moving_a_coordinator_delegates_and_playback_follows() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    let (_, _, _, uri) = playing(&lan, &h, "Kitchen");

    let report = moving::move_playback(
        &lan,
        &h,
        &resolve_room(&h, "Kitchen").unwrap(),
        &resolve_room(&h, "Office").unwrap(),
    )
    .unwrap();
    assert_eq!(report.method, MoveMethod::Delegated);
    assert_eq!(
        (report.old_coordinator, report.new_coordinator.clone()),
        (id(&h, "Kitchen"), id(&h, "Office"))
    );

    let h = houses(&sim, &lan);
    let (state, track, position, now_uri) = playing(&lan, &h, "Office");
    assert_eq!((state, track, now_uri), (TransportState::Playing, 2, uri));
    assert!(position.abs_diff(40) <= 2);
    assert_eq!(
        resolve_room(&h, "Office").unwrap().coordinator.id,
        id(&h, "Office")
    );
    assert_eq!(
        resolve_room(&h, "Kitchen").unwrap().coordinator.id,
        id(&h, "Kitchen"),
        "the source left"
    );
    assert_ne!(playing(&lan, &h, "Kitchen").0, TransportState::Playing);
}

#[test]
fn a_slow_join_is_waited_for_and_one_that_never_lands_moves_nothing() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    sim.join_lag("Office", Duration::from_millis(400)).unwrap();
    let h = houses(&sim, &lan);
    let started = Instant::now();
    let report = moving::move_playback(
        &lan,
        &h,
        &resolve_room(&h, "Kitchen").unwrap(),
        &resolve_room(&h, "Office").unwrap(),
    )
    .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert_eq!(report.method, MoveMethod::Delegated);
    let h = houses(&sim, &lan);
    assert_eq!(playing(&lan, &h, "Office").0, TransportState::Playing);

    // The Den's join would land long after the deadline: Office keeps the
    // music and its group.
    sim.join_lag("Den", Duration::from_secs(60)).unwrap();
    let waiting = Instant::now();
    let err = moving::move_playback_within(
        &lan,
        &h,
        &resolve_room(&h, "Office").unwrap(),
        &resolve_room(&h, "Den").unwrap(),
        Duration::from_millis(300),
    )
    .unwrap_err();
    assert!(
        matches!(&err, MoveError::Core(fsonos_core::CoreError::Uncertain(message))
            if message.contains("group join")),
        "{err}"
    );
    assert!(
        waiting.elapsed() < Duration::from_secs(3),
        "the move uses its short budget, without a second default join wait"
    );
    let h = houses(&sim, &lan);
    assert_eq!(playing(&lan, &h, "Office").0, TransportState::Playing);
    assert_eq!(
        resolve_room(&h, "Office").unwrap().coordinator.id,
        id(&h, "Office")
    );
    assert_eq!(
        resolve_room(&h, "Den").unwrap().coordinator.id,
        id(&h, "Den")
    );
}

#[test]
fn without_delegation_the_music_is_replayed_on_the_target() {
    let sim = sim();
    let lan = sim.lan();
    sim.upnp_fault("Kitchen", "DelegateGroupCoordinationTo", 401)
        .unwrap();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    let (_, _, _, uri) = playing(&lan, &h, "Kitchen");

    let report = moving::move_playback(
        &lan,
        &h,
        &resolve_room(&h, "Kitchen").unwrap(),
        &resolve_room(&h, "Office").unwrap(),
    )
    .unwrap();
    assert_eq!(report.method, MoveMethod::Copied);
    let h = houses(&sim, &lan);
    let (state, track, position, now_uri) = playing(&lan, &h, "Office");
    assert_eq!((state, track), (TransportState::Playing, 2));
    assert!(position.abs_diff(40) <= 2);
    assert_eq!(
        now_uri, uri,
        "the same track, re-rendered for this household"
    );
    assert_ne!(
        playing(&lan, &h, "Kitchen").0,
        TransportState::Playing,
        "the source stopped"
    );
    assert_ne!(
        resolve_room(&h, "Kitchen").unwrap().coordinator.id,
        id(&h, "Office")
    );
}

#[test]
fn a_delegation_that_does_nothing_or_is_refused_moves_by_replaying() {
    // A player that answers DelegateGroupCoordinationTo with success and
    // does nothing (grouping verbs can, docs/PROTOCOL.md §6), and one that
    // refuses it with another code than 401.
    type Setup = fn(&SimHandle) -> Result<(), SimError>;
    let setups: [Setup; 2] = [
        |sim| sim.ignore_action("Kitchen", "DelegateGroupCoordinationTo"),
        |sim| sim.upnp_fault("Kitchen", "DelegateGroupCoordinationTo", 1023),
    ];
    for (n, setup) in setups.iter().enumerate() {
        let sim = sim();
        let lan = sim.lan();
        setup(&sim).unwrap();
        play_queue(&sim, &lan, "Kitchen");
        let h = houses(&sim, &lan);
        let report = moving::move_playback_within(
            &lan,
            &h,
            &resolve_room(&h, "Kitchen").unwrap(),
            &resolve_room(&h, "Office").unwrap(),
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(report.method, MoveMethod::Copied, "case {n}");
        let h = houses(&sim, &lan);
        assert_eq!(
            playing(&lan, &h, "Office").0,
            TransportState::Playing,
            "case {n}: the music plays on in the Office"
        );
        assert_eq!(
            resolve_room(&h, "Office").unwrap().coordinator.id,
            id(&h, "Office"),
            "case {n}: the Office leads its group"
        );
    }
}

#[test]
fn s2_moves_a_single_track_and_a_member_can_move_out() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    let living = id(&h, "Living Room");
    let (uri, didl) = control::spotify_track_source(
        &lan,
        &h,
        &living,
        "spotify:track:0SimMoveS2000000000001",
        "Aria",
    )
    .unwrap()
    .unwrap();
    control::play_uri(&lan, &h, &living, &uri, &didl).unwrap();
    let report = moving::move_playback(
        &lan,
        &h,
        &resolve_room(&h, "Living Room").unwrap(),
        &resolve_room(&h, "Bedroom").unwrap(),
    )
    .unwrap();
    assert_eq!(report.method, MoveMethod::Delegated);
    let h = houses(&sim, &lan);
    let (state, _, _, now_uri) = playing(&lan, &h, "Bedroom");
    assert_eq!((state, now_uri), (TransportState::Playing, uri));

    // S1: Office plays as a member of Kitchen's group; moving it to the Den
    // brings the Den in and takes the Office out, and Kitchen keeps leading.
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    let h = houses(&sim, &lan);
    let report = moving::move_playback(
        &lan,
        &h,
        &resolve_room(&h, "Office").unwrap(),
        &resolve_room(&h, "Den").unwrap(),
    )
    .unwrap();
    assert_eq!(report.method, MoveMethod::Regrouped);
    assert_eq!(report.new_coordinator, id(&h, "Kitchen"));
    let h = houses(&sim, &lan);
    assert_eq!(
        resolve_room(&h, "Den").unwrap().coordinator.id,
        id(&h, "Kitchen")
    );
    assert_eq!(
        resolve_room(&h, "Office").unwrap().coordinator.id,
        id(&h, "Office")
    );
}

#[test]
fn across_households_moving_is_refused_and_copying_works() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    let kitchen = resolve_room(&h, "Kitchen").unwrap();
    let living = resolve_room(&h, "Living Room").unwrap();
    let err = moving::move_playback(&lan, &h, &kitchen, &living).unwrap_err();
    assert!(matches!(err, MoveError::CrossHousehold { .. }));
    assert!(err.to_string().contains("never be grouped"));

    // Copy: the S2 household renders the same tracks with its own
    // parameters (the simulator refuses S1's), at the same place.
    let report = moving::copy_playback(&lan, &h, &kitchen, &living).unwrap();
    assert_eq!(report.method, MoveMethod::Copied);
    let (state, track, position, uri) = playing(&lan, &h, "Living Room");
    assert_eq!((state, track), (TransportState::Playing, 2));
    assert!(position.abs_diff(40) <= 2);
    let s2 = sim.render_params(2).unwrap();
    assert!(uri.ends_with(&format!("sn={}", s2.sn)), "{uri}");
    assert_ne!(playing(&lan, &h, "Kitchen").0, TransportState::Playing);
}

#[test]
fn party_groups_the_household_under_the_playing_zone() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Office");
    let h = houses(&sim, &lan);
    let outcome = moving::party(&lan, &h, &h[0], None).unwrap();
    assert!(outcome.is_complete());
    assert_eq!(outcome.moved.len(), 2, "{outcome:?}");
    let h = houses(&sim, &lan);
    let office = id(&h, "Office");
    for room in ["Kitchen", "Office", "Den"] {
        assert_eq!(
            resolve_room(&h, room).unwrap().coordinator.id,
            office,
            "{room}"
        );
    }
    assert_eq!(h[1].groups.len(), 2, "the other household is untouched");
}

#[test]
fn moving_a_follower_refuses_its_former_group_before_touching_the_destination() {
    let sim = sim();
    let lan = sim.lan();
    let initial = houses(&sim, &lan);
    let office = id(&initial, "Office");
    control::join(&lan, &initial, &office, &id(&initial, "Kitchen")).unwrap();
    let planned = houses(&sim, &lan);
    control::leave(&lan, &planned, &office).unwrap();

    let since = sim.soap_log().len();
    let result = moving::move_playback(
        &lan,
        &planned,
        &resolve_room(&planned, "Office").unwrap(),
        &resolve_room(&planned, "Den").unwrap(),
    );
    assert!(matches!(
        result,
        Err(MoveError::Core(fsonos_core::CoreError::TargetChanged(_)))
    ));
    assert!(
        sim.soap_log()[since..]
            .iter()
            .all(|entry| entry.action.starts_with("Get"))
    );
}

#[test]
fn moving_between_grouped_followers_keeps_the_source_if_the_destination_left() {
    let sim = sim();
    let lan = sim.lan();
    let initial = houses(&sim, &lan);
    let kitchen = id(&initial, "Kitchen");
    for room in ["Office", "Den"] {
        control::join(&lan, &initial, &id(&initial, room), &kitchen).unwrap();
    }
    let planned = houses(&sim, &lan);
    control::leave(&lan, &planned, &id(&planned, "Den")).unwrap();

    let since = sim.soap_log().len();
    let result = moving::move_playback(
        &lan,
        &planned,
        &resolve_room(&planned, "Office").unwrap(),
        &resolve_room(&planned, "Den").unwrap(),
    );
    assert!(matches!(
        result,
        Err(MoveError::Core(fsonos_core::CoreError::TargetChanged(_)))
    ));
    assert!(
        sim.soap_log()[since..]
            .iter()
            .all(|entry| entry.action.starts_with("Get"))
    );
    let current = houses(&sim, &lan);
    assert_eq!(
        resolve_room(&current, "Office").unwrap().coordinator.id,
        kitchen
    );
}

#[test]
fn copying_keeps_the_original_playing_if_the_destination_changes_during_release() {
    use fsonos_proto::{ProtoError, Transport};
    use std::cell::Cell;
    use std::net::IpAddr;

    struct EditDuringRelease {
        inner: SimLan,
        origin: IpAddr,
        destination: IpAddr,
        started: Cell<bool>,
        edited: Cell<bool>,
        append: bool,
    }

    impl Transport for EditDuringRelease {
        fn http_get(&self, url: &str) -> Result<String, ProtoError> {
            self.inner.http_get(url)
        }

        fn soap_post(
            &self,
            host: IpAddr,
            path: &str,
            action: &str,
            body: &str,
        ) -> Result<String, ProtoError> {
            let name = action.trim_matches('"').rsplit('#').next().unwrap();
            if host == self.origin
                && name.starts_with("Get")
                && self.started.get()
                && !self.edited.replace(true)
            {
                if self.append {
                    fsonos_proto::control::add_uri_to_queue(
                        &self.inner,
                        self.destination,
                        "x-file-cifs://example.invalid/new-track.flac",
                        "",
                        false,
                    )?;
                } else {
                    fsonos_proto::control::pause(&self.inner, self.destination)?;
                }
            }
            let reply = self.inner.soap_post(host, path, action, body)?;
            if host == self.destination && name == "Play" {
                self.started.set(true);
            }
            Ok(reply)
        }
    }

    for append in [false, true] {
        let sim = sim();
        let lan = sim.lan();
        play_queue(&sim, &lan, "Kitchen");
        let h = houses(&sim, &lan);
        let from = resolve_room(&h, "Kitchen").unwrap();
        let to = resolve_room(&h, "Living Room").unwrap();
        let t = EditDuringRelease {
            inner: sim.lan(),
            origin: from.coordinator.ip,
            destination: to.coordinator.ip,
            started: Cell::new(false),
            edited: Cell::new(false),
            append,
        };
        let since = sim.soap_log().len();
        assert!(moving::copy_playback(&t, &h, &from, &to).is_err());
        assert!(t.edited.get());
        assert_eq!(playing(&lan, &h, "Kitchen").0, TransportState::Playing);
        assert!(
            sim.soap_log()[since..]
                .iter()
                .all(|entry| entry.room != "Kitchen" || entry.action != "Stop")
        );
    }
}
