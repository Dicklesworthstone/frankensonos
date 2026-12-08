//! Announcements against `fsonos-sim` over real loopback sockets, in both
//! generations: the clip plays in the target rooms only, and every zone is
//! put back as it was.

use fsonos_core::announce::{Announcer, Clip, Ending, HouseholdAnnouncement};
use fsonos_core::{HouseholdState, Room, control, resolve_room};
use fsonos_proto::ProtoError;
use fsonos_proto::Transport;
use fsonos_proto::control as soap;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec, SoapLogEntry};
use fsonos_types::{PlayerId, TransportState};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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

fn clip(name: &str, secs: u64) -> Clip {
    Clip {
        url: format!("http://192.0.2.250:3400/media/{name}.wav"),
        title: name.into(),
        duration: Duration::from_secs(secs),
    }
}

fn no_cap(_: &Room) -> u8 {
    100
}

fn fast() -> Announcer {
    Announcer::with_timing(Duration::from_millis(5), Duration::from_secs(5))
}

/// Run `f` while the simulator's clock runs about 10 times faster than
/// real time, so clips reach their end.
fn with_clock_running<R: Send>(sim: &SimHandle, f: impl FnOnce() -> R + Send) -> R {
    let clock = sim.clock();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let job = s.spawn(|| {
            let r = f();
            done.store(true, Ordering::SeqCst);
            r
        });
        while !done.load(Ordering::SeqCst) {
            clock.advance(Duration::from_millis(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        job.join().unwrap()
    })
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
            ("spotify:track:0SimAnnounceA000000001", "First"),
            ("spotify:track:0SimAnnounceB000000002", "Second"),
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

/// Each room's (coordinator, volume, mute).
fn levels(lan: &SimLan, h: &[HouseholdState], rooms: &[&str]) -> Vec<(PlayerId, u8, bool)> {
    rooms
        .iter()
        .map(|room| {
            let target = resolve_room(h, room).unwrap();
            let ip = target.player.ip;
            (
                target.coordinator.id.clone(),
                soap::get_volume(lan, ip).unwrap(),
                soap::get_mute(lan, ip).unwrap(),
            )
        })
        .collect()
}

/// The values of argument `arg` that `room` was sent with `action`.
fn sent(log: &[SoapLogEntry], room: &str, action: &str, arg: &str) -> Vec<String> {
    log.iter()
        .filter(|e| e.room == room && e.action == action)
        .filter_map(|e| {
            e.args
                .iter()
                .find(|(k, _)| k == arg)
                .map(|(_, v)| v.clone())
        })
        .collect()
}

#[test]
fn announcement_returns_a_silent_theater_to_its_tv_input() {
    let sim = SimHousehold::builder()
        .s2([SimPlayerSpec::new("Theater", SimModel::Beam)])
        .spawn()
        .unwrap();
    let lan = sim.lan();
    let beam = sim.player("Theater").unwrap();
    let tv = format!("x-sonos-htastream:{}:spdif", beam.uuid);
    soap::set_av_transport_uri(&lan, beam.ip, &tv, "").unwrap();
    soap::set_volume(&lan, beam.ip, 20).unwrap();
    let mut house = HouseholdState::default();
    house.apply_topology(&get_zone_group_state(&lan, beam.ip).unwrap());
    let targets = [resolve_room(std::slice::from_ref(&house), "Theater").unwrap()];
    let chime = clip("doorbell", 2);
    let from = sim.soap_log().len();
    let report = with_clock_running(&sim, || {
        fast().announce(&lan, &targets, &chime, 35, &no_cap)
    })
    .unwrap();
    let result = &report.households[0];
    assert_eq!(result.outcome, Ok(Ending::Finished), "{report:#?}");
    assert!(result.restore_failed.is_empty(), "{report:#?}");
    assert!(
        result.restored.iter().all(|(_, r)| r.skipped.is_empty()),
        "{report:#?}"
    );
    assert_eq!(soap::get_media_info(&lan, beam.ip).unwrap().uri, tv);
    assert_eq!(soap::get_volume(&lan, beam.ip).unwrap(), 20);
    let log = &sim.soap_log()[from..];
    assert_eq!(
        sent(log, "Theater", "SetAVTransportURI", "CurrentURI"),
        [chime.url, tv]
    );
    assert_eq!(log.iter().filter(|entry| entry.action == "Play").count(), 1);
    let restored = log
        .iter()
        .rposition(|entry| entry.action == "SetAVTransportURI")
        .unwrap();
    assert!(
        log[restored..]
            .iter()
            .all(|entry| !matches!(entry.action.as_str(), "Play" | "Pause" | "Stop" | "Seek"))
    );
}

#[test]
fn an_announcement_plays_in_its_rooms_and_everything_is_put_back() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    for (room, level) in [("Kitchen", 20), ("Office", 50), ("Den", 10)] {
        control::set_volume(&lan, &h, &id(&h, room), level).unwrap();
    }
    control::set_mute(&lan, &h, &id(&h, "Den"), true).unwrap();
    let h = houses(&sim, &lan);
    let rooms = ["Kitchen", "Office", "Den"];
    let before = levels(&lan, &h, &rooms);
    let (_, _, _, kitchen_uri) = playing(&lan, &h, "Kitchen");
    let log_from = sim.soap_log().len();

    // Office (in Kitchen's group) and the Den; the Den is capped at 30.
    let targets = [
        resolve_room(&h, "Office").unwrap(),
        resolve_room(&h, "Den").unwrap(),
    ];
    let chime = clip("chime", 2);
    let cap = |room: &Room| if room.name == "Den" { 30 } else { 100 };
    let report =
        with_clock_running(&sim, || fast().announce(&lan, &targets, &chime, 35, &cap)).unwrap();
    let house = &report.households[0];
    assert_eq!(house.outcome, Ok(Ending::Finished), "{report:#?}");
    assert!(house.restore_failed.is_empty(), "{report:#?}");
    assert_eq!(house.lead, id(&h, "Den"), "the Den leads where it is");
    assert_eq!(
        house.levels,
        [("Office".to_string(), 35), ("Den".to_string(), 30)]
    );

    // The Den played the clip with Office joined to it (out of Kitchen's
    // group), both loud enough and the Den unmuted; Kitchen never stopped.
    let log = &sim.soap_log()[log_from..];
    let den_sources = sent(log, "Den", "SetAVTransportURI", "CurrentURI");
    assert!(den_sources.contains(&chime.url), "{den_sources:?}");
    assert_eq!(
        sent(log, "Office", "SetAVTransportURI", "CurrentURI").first(),
        Some(&format!("x-rincon:{}", id(&h, "Den").0))
    );
    assert!(sent(log, "Office", "SetVolume", "DesiredVolume").contains(&"35".into()));
    assert!(sent(log, "Den", "SetVolume", "DesiredVolume").contains(&"30".into()));
    assert_eq!(
        sent(log, "Den", "SetMute", "DesiredMute").first(),
        Some(&"0".into())
    );
    assert!(sent(log, "Kitchen", "SetAVTransportURI", "CurrentURI").is_empty());
    assert!(
        !log.iter()
            .any(|e| e.room == "Kitchen" && e.action == "Stop")
    );

    // Back as it was: Office in Kitchen's group, the levels, the Den muted,
    // and Kitchen still on track 2 of its queue.
    let h = houses(&sim, &lan);
    assert_eq!(levels(&lan, &h, &rooms), before);
    let (state, track, position, uri) = playing(&lan, &h, "Kitchen");
    assert_eq!(
        (state, track, uri),
        (TransportState::Playing, 2, kitchen_uri)
    );
    assert!(position >= 40, "not rewound: {position}");
    assert_ne!(playing(&lan, &h, "Den").0, TransportState::Playing);
}

#[test]
fn a_member_steps_out_to_announce_and_back_in_while_its_group_plays_on() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    let h = houses(&sim, &lan);
    let rooms = ["Kitchen", "Office"];
    let before = levels(&lan, &h, &rooms);
    let log_from = sim.soap_log().len();

    let office = [resolve_room(&h, "Office").unwrap()];
    let report = with_clock_running(&sim, || {
        fast().announce(&lan, &office, &clip("office", 2), 35, &no_cap)
    })
    .unwrap();
    let house = &report.households[0];
    assert_eq!(house.outcome, Ok(Ending::Finished), "{report:#?}");
    assert!(house.restore_failed.is_empty(), "{report:#?}");
    assert_eq!(house.lead, id(&h, "Office"));
    let log = &sim.soap_log()[log_from..];
    // The Office left the Kitchen's group by joining itself.
    let own = format!("x-rincon:{}", id(&h, "Office").0);
    assert!(sent(log, "Office", "SetAVTransportURI", "CurrentURI").contains(&own));
    assert!(sent(log, "Kitchen", "SetAVTransportURI", "CurrentURI").is_empty());
    let h = houses(&sim, &lan);
    assert_eq!(
        levels(&lan, &h, &rooms),
        before,
        "Office is back with Kitchen"
    );
    let (state, track, position, _) = playing(&lan, &h, "Kitchen");
    assert_eq!((state, track), (TransportState::Playing, 2));
    assert!(position >= 40, "not rewound: {position}");
}

#[test]
fn s2_a_whole_group_announces_in_place_and_a_stuck_clip_is_stopped() {
    let sim = sim();
    let lan = sim.lan();
    let h = houses(&sim, &lan);
    let living = id(&h, "Living Room");
    let (uri, didl) = control::spotify_track_source(
        &lan,
        &h,
        &living,
        "spotify:track:0SimAnnounceS200000001",
        "Aria",
    )
    .unwrap()
    .unwrap();
    control::play_uri(&lan, &h, &living, &uri, &didl).unwrap();
    control::join(&lan, &h, &id(&h, "Bedroom"), &living).unwrap();
    let h = houses(&sim, &lan);
    let rooms = ["Living Room", "Bedroom"];
    let before = levels(&lan, &h, &rooms);
    let log_from = sim.soap_log().len();

    // The clock stands still, so the clip never ends: at its length plus
    // the grace it is stopped, and the group's own music comes back.
    let targets = [
        resolve_room(&h, "Bedroom").unwrap(),
        resolve_room(&h, "Living Room").unwrap(),
    ];
    let announcer = Announcer::with_timing(Duration::from_millis(5), Duration::from_millis(300));
    let started = Instant::now();
    let report = announcer
        .announce(&lan, &targets, &clip("stuck", 1), 35, &no_cap)
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1300));
    let house = &report.households[0];
    assert_eq!(house.outcome, Ok(Ending::Deadline), "{report:#?}");
    assert!(house.restore_failed.is_empty(), "{report:#?}");
    assert_eq!(house.lead, living, "the group leads in place");
    let log = &sim.soap_log()[log_from..];
    assert!(sent(log, "Bedroom", "SetAVTransportURI", "CurrentURI").is_empty());
    assert!(
        log.iter()
            .any(|e| e.room == "Living Room" && e.action == "Stop")
    );
    let h = houses(&sim, &lan);
    assert_eq!(levels(&lan, &h, &rooms), before);
    let (state, _, _, now_uri) = playing(&lan, &h, "Living Room");
    assert_eq!((state, now_uri), (TransportState::Playing, uri));

    // A step that fails still puts everything back: the Bedroom cannot
    // play, so it never announces, and rejoins the Living Room.
    sim.upnp_fault("Bedroom", "Play", 701).unwrap();
    let report = announcer
        .announce(
            &lan,
            &[resolve_room(&h, "Bedroom").unwrap()],
            &clip("refused", 1),
            35,
            &no_cap,
        )
        .unwrap();
    let house = &report.households[0];
    assert!(
        house.outcome.as_ref().is_err_and(|e| e.contains("701")),
        "{report:#?}"
    );
    assert!(house.restore_failed.is_empty(), "{report:#?}");
    let h = houses(&sim, &lan);
    assert_eq!(levels(&lan, &h, &rooms), before);
    assert_eq!(playing(&lan, &h, "Living Room").0, TransportState::Playing);
}

#[test]
fn announcements_take_turns_per_household_and_households_run_side_by_side() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    let announcer = fast();
    let kitchen = [resolve_room(&h, "Kitchen").unwrap()];
    let (a, b) = (clip("first", 2), clip("second", 2));
    let log_from = sim.soap_log().len();
    let reports = with_clock_running(&sim, || {
        std::thread::scope(|s| {
            let one = s.spawn(|| announcer.announce(&lan, &kitchen, &a, 35, &no_cap));
            let two = s.spawn(|| announcer.announce(&lan, &kitchen, &b, 35, &no_cap));
            [one.join().unwrap().unwrap(), two.join().unwrap().unwrap()]
        })
    });
    for r in &reports {
        assert_eq!(r.households[0].outcome, Ok(Ending::Finished), "{r:#?}");
    }
    assert_eq!(announcer.pending(), 0);

    // Kitchen's sources in order: one clip, its queue back, the other clip,
    // its queue back. The second never cut into the first.
    let queue = format!("x-rincon-queue:{}#0", id(&h, "Kitchen").0);
    let sources = sent(
        &sim.soap_log()[log_from..],
        "Kitchen",
        "SetAVTransportURI",
        "CurrentURI",
    );
    assert_eq!(sources.len(), 4, "{sources:?}");
    assert_eq!([&sources[1], &sources[3]], [&queue, &queue], "{sources:?}");
    let mut clips = [sources[0].clone(), sources[2].clone()];
    clips.sort();
    assert_eq!(clips, [a.url.clone(), b.url.clone()]);

    // Both households in one call: each announces and is put back.
    let h = houses(&sim, &lan);
    let both = [
        resolve_room(&h, "Kitchen").unwrap(),
        resolve_room(&h, "Bedroom").unwrap(),
    ];
    let report = with_clock_running(&sim, || {
        announcer.announce(&lan, &both, &clip("both", 2), 35, &no_cap)
    })
    .unwrap();
    assert_eq!(report.households.len(), 2);
    assert!(
        report
            .households
            .iter()
            .all(|x| x.outcome == Ok(Ending::Finished) && x.restore_failed.is_empty()),
        "{report:#?}"
    );
    let h = houses(&sim, &lan);
    let (state, track, _, _) = playing(&lan, &h, "Kitchen");
    assert_eq!((state, track), (TransportState::Playing, 2));
    assert_ne!(playing(&lan, &h, "Bedroom").0, TransportState::Playing);
}

/// Delegates everything to the inner `Lan`, but refuses the first
/// queue-source restore (`SetAVTransportURI` of an `x-rincon-queue:` URI)
/// with the transient 402 a player mid-teardown serves after a clip (bead
/// frankensonos-p9f), then lets it through.
struct TransientSetUriRefusal<'a> {
    inner: &'a SimLan,
    refused: std::sync::atomic::AtomicBool,
}

impl Transport for TransientSetUriRefusal<'_> {
    fn soap_post(
        &self,
        host: std::net::IpAddr,
        control_path: &str,
        soap_action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if soap_action.contains("#SetAVTransportURI")
            && body.contains("<CurrentURI>x-rincon-queue:")
            && !self.refused.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ProtoError::SoapFault {
                code: 402,
                reason: "transient teardown refusal".into(),
            });
        }
        self.inner.soap_post(host, control_path, soap_action, body)
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }

    fn http_get_bytes(&self, url: &str) -> Result<fsonos_proto::HttpBody, ProtoError> {
        self.inner.http_get_bytes(url)
    }

    fn ssdp_search(
        &self,
        mx_secs: u8,
        wait: std::time::Duration,
    ) -> Result<Vec<fsonos_proto::ssdp::Advert>, ProtoError> {
        self.inner.ssdp_search(mx_secs, wait)
    }

    fn mdns_search(
        &self,
        wait: std::time::Duration,
    ) -> Result<Vec<fsonos_proto::mdns::SonosAdvert>, ProtoError> {
        self.inner.mdns_search(wait)
    }

    fn discover(&self, mx_secs: u8, wait: std::time::Duration) -> fsonos_proto::Discovered {
        self.inner.discover(mx_secs, wait)
    }
}

#[test]
fn a_transient_402_on_the_source_restore_is_retried_once() {
    let sim = sim();
    let lan = sim.lan();
    play_queue(&sim, &lan, "Kitchen");
    let h = houses(&sim, &lan);
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    let h = houses(&sim, &lan);
    let office = [resolve_room(&h, "Office").unwrap()];

    let flaky = TransientSetUriRefusal {
        inner: &lan,
        refused: std::sync::atomic::AtomicBool::new(false),
    };
    let report = with_clock_running(&sim, || {
        fast().announce(&flaky, &office, &clip("office", 2), 35, &no_cap)
    })
    .unwrap();

    let house = &report.households[0];
    assert_eq!(house.outcome, Ok(Ending::Finished), "{report:#?}");
    assert!(
        house.restore_failed.is_empty(),
        "the transient refusal is retried, not reported: {report:#?}"
    );
    // And the house really is back: the Kitchen still leads the queue.
    let h = houses(&sim, &lan);
    let (state, track, _, _) = playing(&lan, &h, "Kitchen");
    assert_eq!((state, track), (TransportState::Playing, 2));
}

/// Delegates to the inner `Lan`, but plays a Wi-Fi drop like the one that
/// left the owner's house regrouped on 2026-10-14 (bead co55.6): after the
/// `nth` `GetTransportInfo` answer of `state` once the clip is installed,
/// at the `skip + 1`th `then` request, no player answers for `lasting`.
/// `meanwhile` runs once as the players fall silent.
struct Outage<'a> {
    inner: &'a SimLan,
    state: (&'static str, usize),
    then: (&'static str, usize),
    lasting: Duration,
    meanwhile: Option<Box<dyn Fn() + Send + Sync + 'a>>,
    installed: AtomicBool,
    seen: AtomicUsize,
    passed: AtomicUsize,
    began: Mutex<Option<Instant>>,
}

impl<'a> Outage<'a> {
    fn new(
        inner: &'a SimLan,
        state: (&'static str, usize),
        then: (&'static str, usize),
        outage: Duration,
    ) -> Self {
        Self {
            inner,
            state,
            then,
            lasting: outage,
            meanwhile: None,
            installed: AtomicBool::new(false),
            seen: AtomicUsize::new(0),
            passed: AtomicUsize::new(0),
            began: Mutex::new(None),
        }
    }

    fn happened(&self) -> bool {
        self.began.lock().unwrap().is_some()
    }

    fn silent(&self, soap_action: &str) -> bool {
        let mut began = self.began.lock().unwrap();
        if began.is_none()
            && self.seen.load(Ordering::SeqCst) >= self.state.1
            && soap_action.contains(self.then.0)
            && self.passed.fetch_add(1, Ordering::SeqCst) >= self.then.1
        {
            *began = Some(Instant::now());
            if let Some(meanwhile) = &self.meanwhile {
                meanwhile();
            }
        }
        began.is_some_and(|at| at.elapsed() < self.lasting)
    }
}

impl Transport for Outage<'_> {
    fn soap_post(
        &self,
        host: std::net::IpAddr,
        control_path: &str,
        soap_action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if self.silent(soap_action) {
            return Err(ProtoError::Network {
                target: host.to_string(),
                detail: "synthetic Wi-Fi drop".into(),
            });
        }
        let result = self.inner.soap_post(host, control_path, soap_action, body);
        if let Ok(reply) = &result {
            if soap_action.contains("#SetAVTransportURI") && body.contains("/media/") {
                self.installed.store(true, Ordering::SeqCst);
            }
            if self.installed.load(Ordering::SeqCst)
                && soap_action.contains("#GetTransportInfo")
                && reply.contains(&format!(">{}<", self.state.0))
            {
                self.seen.fetch_add(1, Ordering::SeqCst);
            }
        }
        result
    }
}

/// The Kitchen plays its queue with the Office in its group; the Office
/// steps out to announce over `t`. Returns the report and the rooms' levels
/// (coordinator, volume, mute) from before.
fn office_steps_out(
    sim: &SimHandle,
    announcer: &Announcer,
    t: &(dyn Transport + Sync),
) -> (HouseholdAnnouncement, Vec<(PlayerId, u8, bool)>) {
    let lan = sim.lan();
    play_queue(sim, &lan, "Kitchen");
    let h = houses(sim, &lan);
    control::join(&lan, &h, &id(&h, "Office"), &id(&h, "Kitchen")).unwrap();
    let h = houses(sim, &lan);
    let before = levels(&lan, &h, &["Kitchen", "Office"]);
    let office = [resolve_room(&h, "Office").unwrap()];
    let report = with_clock_running(sim, || {
        announcer.announce(t, &office, &clip("office", 2), 35, &no_cap)
    })
    .unwrap();
    (report.households[0].clone(), before)
}

/// The house came back whole: the Office with the Kitchen, the queue on.
fn back_whole(sim: &SimHandle, house: &HouseholdAnnouncement, before: &[(PlayerId, u8, bool)]) {
    assert_eq!(house.outcome, Ok(Ending::Finished), "{house:#?}");
    assert!(house.is_clean(), "{house:#?}");
    let lan = sim.lan();
    let h = houses(sim, &lan);
    assert_eq!(
        levels(&lan, &h, &["Kitchen", "Office"]),
        before,
        "Office is back with Kitchen"
    );
    let (state, track, _, _) = playing(&lan, &h, "Kitchen");
    assert_eq!((state, track), (TransportState::Playing, 2));
}

#[test]
fn players_that_stop_answering_while_the_clip_plays_are_waited_for() {
    let sim = sim();
    let lan = sim.lan();
    // The second PLAYING answer is the clip's first poll (play_uri's start
    // check had the first); then 300 ms of silence (3 s on the simulator's
    // clock), through the clip's end.
    let outage = Outage::new(
        &lan,
        ("PLAYING", 2),
        ("#GetTransportInfo", 0),
        Duration::from_millis(300),
    );
    let (house, before) = office_steps_out(&sim, &fast(), &outage);
    assert!(outage.happened());
    back_whole(&sim, &house, &before);
}

#[test]
fn players_that_stop_answering_while_the_house_is_put_back_are_tried_again() {
    let sim = sim();
    let lan = sim.lan();
    // The clip ends; the put-back's first topology read meets a second of
    // silence.
    let outage = Outage::new(
        &lan,
        ("STOPPED", 1),
        ("#GetZoneGroupState", 0),
        Duration::from_secs(1),
    );
    let patient = fast().with_patience(Duration::from_secs(20));
    let (house, before) = office_steps_out(&sim, &patient, &outage);
    assert!(outage.happened());
    back_whole(&sim, &house, &before);
}

#[test]
fn music_started_while_the_players_were_silent_is_not_put_back_over() {
    const NEWER: &str = "x-rincon-mp3radio://stream.example.invalid/newer";
    let sim = sim();
    let lan = sim.lan();
    let office_ip = sim.player("Office").unwrap().ip;
    // The put-back owns the Office's clip and starts restoring; its second
    // topology read meets silence, during which the owner starts a station
    // on the Office. The retry must see that and leave the station alone.
    let mut outage = Outage::new(
        &lan,
        ("STOPPED", 1),
        ("#GetZoneGroupState", 1),
        Duration::from_millis(500),
    );
    let owner = sim.lan();
    outage.meanwhile = Some(Box::new(move || {
        soap::set_av_transport_uri(&owner, office_ip, NEWER, "").unwrap();
        soap::play(&owner, office_ip).unwrap();
    }));
    let patient = fast().with_patience(Duration::from_secs(20));
    let (house, _) = office_steps_out(&sim, &patient, &outage);
    assert!(outage.happened());
    assert!(!house.is_clean(), "{house:#?}");
    assert!(
        house.restored.iter().any(|(_, r)| !r.skipped.is_empty()),
        "{house:#?}"
    );
    let lan = sim.lan();
    assert_eq!(soap::get_media_info(&lan, office_ip).unwrap().uri, NEWER);
    let h = houses(&sim, &lan);
    assert_eq!(
        resolve_room(&h, "Office").unwrap().coordinator.id,
        id(&h, "Office"),
        "the Office plays on alone"
    );
}
