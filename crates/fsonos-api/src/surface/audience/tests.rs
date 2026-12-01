use super::*;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::Policy;
use fsonos_proto::control;
use fsonos_proto::topology::parse_zone_group_state;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const GROUPS: &str = r#"<ZoneGroups>
    <ZoneGroup Coordinator="main" ID="one">
        <ZoneGroupMember UUID="main" ZoneName="Main" Location="http://192.0.2.1:1400/"/>
        <ZoneGroupMember UUID="member" ZoneName="Member" Location="http://192.0.2.2:1400/"/>
    </ZoneGroup>
    <ZoneGroup Coordinator="other" ID="two">
        <ZoneGroupMember UUID="other" ZoneName="Other" Location="http://192.0.2.3:1400/"/>
    </ZoneGroup>
</ZoneGroups>"#;

struct Speakers(Arc<AtomicUsize>);

impl Transport for Speakers {
    fn soap_post(&self, _: IpAddr, _: &str, action: &str, _: &str) -> Result<String, ProtoError> {
        let verb = action.trim_matches('"').rsplit('#').next().unwrap();
        if verb == "GetZoneGroupState" {
            let args = soap::args_xml(&[("ZoneGroupState", GROUPS)]);
            return Ok(format!(
                "<Envelope><Body><GetZoneGroupStateResponse>{args}</GetZoneGroupStateResponse></Body></Envelope>"
            ));
        }
        self.0.fetch_add(1, Ordering::Relaxed);
        match verb {
            "SetVolume" => Ok("<Envelope><Body><SetVolumeResponse/></Body></Envelope>".into()),
            "Next" | "Pause" => Err(ProtoError::SoapFault {
                code: if verb == "Next" { 701 } else { 800 },
                reason: "refused".into(),
            }),
            "Previous" => Ok(concat!(
                "<Envelope><Body><Fault><detail><UPnPError><errorCode>711</errorCode>",
                "</UPnPError></detail></Fault></Body></Envelope>"
            )
            .into()),
            "Play" => Ok("<incomplete".into()),
            "Stop" => Err(ProtoError::Network {
                target: "original speaker".into(),
                detail: "lost reply".into(),
            }),
            _ => panic!("unexpected action {verb}"),
        }
    }
}

fn fixture() -> (Surface, [HouseholdState; 1], Arc<AtomicUsize>) {
    let mut house = HouseholdState::default();
    house.apply_topology(&parse_zone_group_state(GROUPS).unwrap());
    let writes = Arc::new(AtomicUsize::new(0));
    let surface = Surface::new(
        Box::new(Speakers(Arc::clone(&writes))),
        Box::new(|_| unreachable!("a reviewed command cannot resurvey")),
        Policy::default(),
        Box::new(SystemClock),
    );
    (surface, [house], writes)
}

#[test]
fn an_outside_write_is_refused_and_a_later_step_cannot_resume() {
    let (surface, houses, writes) = fixture();
    let id = PlayerId("main".into());
    let fence = AudienceTransport::new(&surface, &houses, &id);
    assert!(control::set_volume(&fence, "192.0.2.3".parse().unwrap(), 10).is_err());
    assert!(control::pause(&fence, "192.0.2.1".parse().unwrap()).is_err());
    assert_eq!(
        fence.finish(Ok(())).unwrap_err().code,
        ErrorCode::NotCoordinator
    );
    assert_eq!(writes.load(Ordering::Relaxed), 0);
}

#[test]
fn definite_first_refusals_keep_the_speaker_code_but_cannot_erase_a_member_volume_change() {
    let (surface, houses, _) = fixture();
    let id = PlayerId("main".into());
    let host = "192.0.2.1".parse().unwrap();
    for cap_written in [false, true] {
        for code in [701, 711, 800] {
            let fence = AudienceTransport::new(&surface, &houses, &id);
            if cap_written {
                control::set_volume(&fence, "192.0.2.2".parse().unwrap(), 10).unwrap();
            }
            let result = match code {
                701 => control::next(&fence, host),
                711 => control::previous(&fence, host),
                _ => control::pause(&fence, host),
            };
            let failure = fence.finish(result.map_err(Failure::from)).unwrap_err();
            if cap_written {
                assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
            } else {
                assert_eq!(failure.code, ErrorCode::UpnpFault);
                assert_eq!(failure.upnp_code, Some(code));
            }
        }
    }
}

#[test]
fn a_lost_or_malformed_first_reply_remains_uncertain() {
    let (surface, houses, _) = fixture();
    let id = PlayerId("main".into());
    let host = "192.0.2.1".parse().unwrap();
    for lost in [false, true] {
        let fence = AudienceTransport::new(&surface, &houses, &id);
        let result = if lost {
            control::stop(&fence, host)
        } else {
            control::play(&fence, host)
        };
        let failure = fence.finish(result.map_err(Failure::from)).unwrap_err();
        assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
    }
}
