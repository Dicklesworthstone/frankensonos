use super::{houses, id, play_queue, playing, sim};
use fsonos_core::moving::{MoveError, MoveMethod, copy_playback};
use fsonos_core::{CoreError, HouseholdState, control, resolve_room};
use fsonos_proto::{ProtoError, Transport, control as soap};
use fsonos_sim::{SimHandle, SimLan};
use fsonos_types::{PlayerId, TransportState};
use std::cell::Cell;
use std::net::IpAddr;

fn grouped(sim: &SimHandle, lan: &SimLan) -> Vec<HouseholdState> {
    let initial = houses(sim, lan);
    for (follower, lead) in [("Office", "Kitchen"), ("Bedroom", "Living Room")] {
        control::join(lan, &initial, &id(&initial, follower), &id(&initial, lead)).unwrap();
    }
    houses(sim, lan)
}

#[test]
fn copy_requires_live_membership_even_for_a_cached_same_group() {
    for (departing, from, to) in [
        ("Office", "Office", "Bedroom"),
        ("Bedroom", "Office", "Bedroom"),
        ("Office", "Kitchen", "Office"),
    ] {
        let sim = sim();
        let lan = sim.lan();
        play_queue(&sim, &lan, "Kitchen");
        let planned = grouped(&sim, &lan);
        control::leave(&lan, &planned, &id(&planned, departing)).unwrap();
        let since = sim.soap_log().len();
        let result = copy_playback(
            &lan,
            &planned,
            &resolve_room(&planned, from).unwrap(),
            &resolve_room(&planned, to).unwrap(),
        );
        assert!(matches!(
            result,
            Err(MoveError::Core(CoreError::TargetChanged(_)))
        ));
        assert!(
            sim.soap_log()[since..]
                .iter()
                .all(|entry| entry.action == "GetZoneGroupState")
        );
        assert_eq!(
            playing(&lan, &planned, "Kitchen").0,
            TransportState::Playing
        );
    }
}

struct LeaveAfter {
    lan: SimLan,
    destination: IpAddr,
    action: &'static str,
    follower: IpAddr,
    id: PlayerId,
    left: Cell<bool>,
}

impl Transport for LeaveAfter {
    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.lan.http_get(url)
    }

    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let reply = self.lan.soap_post(host, path, action, body)?;
        let verb = action.trim_matches('"').rsplit('#').next().unwrap();
        if host == self.destination && verb == self.action && !self.left.replace(true) {
            soap::leave_group(&self.lan, self.follower, &self.id)?;
        }
        Ok(reply)
    }
}

#[test]
fn losing_the_source_room_during_copy_preserves_its_old_coordinator() {
    for (lead, follower, target, after) in [
        ("Kitchen", "Office", "Bedroom", "AddURIToQueue"),
        ("Living Room", "Bedroom", "Office", "Play"),
        ("Kitchen", "Office", "Bedroom", "SetAVTransportURI"),
    ] {
        let sim = sim();
        let lan = sim.lan();
        if after == "SetAVTransportURI" {
            let source = sim.player(lead).unwrap().ip;
            soap::set_av_transport_uri(
                &lan,
                source,
                "x-rincon-mp3radio://radio.example.invalid/",
                "",
            )
            .unwrap();
            soap::play(&lan, source).unwrap();
        } else {
            play_queue(&sim, &lan, lead);
        }
        let planned = grouped(&sim, &lan);
        let from = resolve_room(&planned, follower).unwrap();
        let to = resolve_room(&planned, target).unwrap();
        let t = LeaveAfter {
            lan: sim.lan(),
            destination: to.coordinator.ip,
            action: after,
            follower: from.player.ip,
            id: from.player.id.clone(),
            left: Cell::new(false),
        };
        let since = sim.soap_log().len();
        let result = copy_playback(&t, &planned, &from, &to);
        assert!(t.left.get());
        assert!(matches!(
            result,
            Err(MoveError::Core(CoreError::Uncertain(_)))
        ));
        let log = sim.soap_log();
        assert!(
            log[since..]
                .iter()
                .all(|e| e.room != lead || e.action != "Stop")
        );
        if after == "AddURIToQueue" {
            assert_eq!(log[since..].iter().filter(|e| e.action == after).count(), 1);
            assert!(
                log[since..]
                    .iter()
                    .all(|e| e.action != "RemoveTrackRangeFromQueue")
            );
        }
        if after == "SetAVTransportURI" {
            assert!(log[since..].iter().all(|e| e.action != "Play"));
        }
        assert_eq!(playing(&lan, &planned, lead).0, TransportState::Playing);
    }
}

#[test]
fn copy_between_two_stable_followers_uses_both_coordinators() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let planned = grouped(&sim, &lan);
    let report = copy_playback(
        &lan,
        &planned,
        &resolve_room(&planned, "Office").unwrap(),
        &resolve_room(&planned, "Bedroom").unwrap(),
    )
    .unwrap();
    assert_eq!(report.method, MoveMethod::Copied);
    assert_eq!(report.old_coordinator, id(&planned, "Kitchen"));
    assert_eq!(report.new_coordinator, id(&planned, "Living Room"));
    let (state, track, _, _) = playing(&lan, &planned, "Bedroom");
    assert_eq!((state, track), (TransportState::Playing, 2));
    assert_eq!(playing(&lan, &planned, "Office").0, TransportState::Stopped);
}
