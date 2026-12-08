use super::*;
use snapshot::SnapshotSource;
use std::cell::Cell;

struct Theater {
    sim: SimHandle,
    lan: SimLan,
    house: HouseholdState,
    host: IpAddr,
    tv: String,
    saved: ZoneSnapshot,
}

impl Theater {
    fn new() -> Self {
        let sim = SimHousehold::builder()
            .s2([
                SimPlayerSpec::new("Theater", SimModel::Beam),
                SimPlayerSpec::new("Kitchen", SimModel::One),
            ])
            .spawn()
            .unwrap();
        let lan = sim.lan();
        let beam = sim.player("Theater").unwrap();
        let host = beam.ip;
        let id = PlayerId(beam.uuid.clone());
        let tv = format!("x-sonos-htastream:{}:spdif", id.0);
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        soap::set_av_transport_uri(&lan, host, &tv, "").unwrap();
        let no_track = Refuse {
            inner: &lan,
            action: "GetPositionInfo",
            calls: RefCell::default(),
        };
        let saved = snapshot::capture(&no_track, std::slice::from_ref(&house), &id, 1).unwrap();
        assert!(
            matches!(&saved.source, SnapshotSource::Uri { uri, position_secs: None, .. } if uri == &tv)
        );
        assert!(
            !no_track
                .calls
                .borrow()
                .iter()
                .any(|action| action == "GetPositionInfo")
        );
        soap::set_av_transport_uri(&lan, host, OTHER, "").unwrap();
        soap::play(&lan, host).unwrap();
        Self {
            sim,
            lan,
            house,
            host,
            tv,
            saved,
        }
    }

    fn writes(&self, from: usize) -> Vec<String> {
        self.sim.soap_log()[from..]
            .iter()
            .filter(|entry| !entry.action.starts_with("Get"))
            .map(|entry| entry.action.clone())
            .collect()
    }
}

#[test]
fn old_tv_snapshots_restore_the_input_independently_of_signal_and_position() {
    let t = Theater::new();
    let houses = std::slice::from_ref(&t.house);
    let aspects = [Aspect::Source, Aspect::Position, Aspect::Transport];
    for state in [
        TransportState::Playing,
        TransportState::Paused,
        TransportState::Stopped,
    ] {
        let mut saved = t.saved.clone();
        saved.transport_state = state;
        // Older logs can include renderer-supplied metadata and a position.
        saved.source = SnapshotSource::Uri {
            uri: t.tv.clone(),
            metadata: "speaker-supplied TV metadata".into(),
            position_secs: Some(24),
        };
        let from = t.sim.soap_log().len();
        let subset = snapshot::restore_only(&t.lan, houses, &saved, &aspects[1..]).unwrap();
        assert!(subset.skipped.is_empty());
        assert!(t.writes(from).is_empty());
        let restored = snapshot::restore_only(&t.lan, houses, &saved, &aspects).unwrap();
        assert!(restored.skipped.is_empty(), "{restored:?}");
        assert_eq!(restored.restored, [Aspect::Source]);
        assert_eq!(t.writes(from), ["SetAVTransportURI"]);
        assert_eq!(soap::get_media_info(&t.lan, t.host).unwrap().uri, t.tv);
        soap::set_av_transport_uri(&t.lan, t.host, OTHER, "").unwrap();
        soap::play(&t.lan, t.host).unwrap();
    }
}

#[test]
fn tv_restore_refuses_newer_source_foreign_input_and_a_wider_audience() {
    let t = Theater::new();
    let houses = std::slice::from_ref(&t.house);
    let vetted = Cell::new(false);
    let from = t.sim.soap_log().len();
    let report = snapshot::restore_vetted(&t.lan, houses, &t.saved, &[Aspect::Source], &|op| {
        if vetted.replace(true) {
            soap::set_av_transport_uri(&t.lan, t.host, "http://example.invalid/new.mp3", "")
                .unwrap();
        }
        Ok(op.clone())
    })
    .unwrap();
    assert!(skipped(&report, Aspect::Source), "{report:?}");
    assert_eq!(t.writes(from), ["SetAVTransportURI"]); // listener's selection only
    assert_eq!(
        soap::get_media_info(&t.lan, t.host).unwrap().uri,
        "http://example.invalid/new.mp3"
    );

    let mut foreign = t.saved.clone();
    foreign.source = SnapshotSource::Uri {
        uri: "x-sonos-htastream:RINCON_OTHER:spdif".into(),
        metadata: String::new(),
        position_secs: None,
    };
    let from = t.sim.soap_log().len();
    let report = snapshot::restore_only(&t.lan, houses, &foreign, &[Aspect::Source]).unwrap();
    assert!(skipped(&report, Aspect::Source), "{report:?}");
    assert!(t.writes(from).is_empty());

    soap::join_group(
        &t.lan,
        t.sim.player("Kitchen").unwrap().ip,
        &t.saved.coordinator,
    )
    .unwrap();
    let from = t.sim.soap_log().len();
    let report = snapshot::restore_only(&t.lan, houses, &t.saved, &[Aspect::Source]).unwrap();
    assert!(
        report
            .skipped
            .iter()
            .any(|(_, why)| why.contains("captured audience")),
        "{report:?}"
    );
    assert!(t.writes(from).is_empty());
}
