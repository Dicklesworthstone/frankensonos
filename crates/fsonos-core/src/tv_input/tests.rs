//! Lost replies must not cause a second source change, even if the previous
//! activity resumes on another controller between the write and read-back.
use super::*;
use fsonos_proto::soap;
use fsonos_types::Generation;
use std::cell::Cell;
use std::net::IpAddr;

const ID: &str = "RINCON_TEST";
const TV: &str = "x-sonos-htastream:RINCON_TEST:spdif";
const MUSIC: &str = "https://example.invalid/music";

#[derive(Clone, Copy)]
enum Write {
    Acknowledged,
    Lost { applied: bool },
    Refused,
}

struct Speaker {
    source: Cell<&'static str>,
    writes: Cell<usize>,
    write: Write,
}

impl Transport for Speaker {
    fn http_get(&self, _: &str) -> Result<String, ProtoError> {
        Ok(format!(
            "<root><device><UDN>uuid:{ID}</UDN><modelName>Test</modelName><serviceList>
            <service><serviceType>{HT_CONTROL}</serviceType></service>
            <service><serviceType>{}</serviceType></service></serviceList></device></root>",
            soap::AV_TRANSPORT.service_type
        ))
    }

    fn soap_post(
        &self,
        _: IpAddr,
        _: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let action = action.trim_matches('"').rsplit('#').next().unwrap();
        let out = match action {
            "GetZoneGroupState" => soap::args_xml(&[(
                "ZoneGroupState",
                &format!(
                    "<ZoneGroups><ZoneGroup Coordinator='{ID}' ID='g'><ZoneGroupMember UUID='{ID}' ZoneName='Theater' BootSeq='2' Location='http://192.0.2.10:1400/xml/device_description.xml'/></ZoneGroup></ZoneGroups>"
                ),
            )]),
            "GetMediaInfo" => soap::args_xml(&[("CurrentURI", self.source.get())]),
            "SetAVTransportURI" => {
                assert!(body.contains(&soap::args_xml(&[
                    ("InstanceID", "0"),
                    ("CurrentURI", TV),
                    ("CurrentURIMetaData", "")
                ])));
                self.writes.set(self.writes.get() + 1);
                match self.write {
                    Write::Acknowledged => self.source.set(TV),
                    Write::Lost { applied } => {
                        if applied {
                            self.source.set(TV);
                        }
                        return Err(ProtoError::Network {
                            target: ID.into(),
                            detail: "lost reply".into(),
                        });
                    }
                    Write::Refused => {
                        return Err(ProtoError::SoapFault {
                            code: 701,
                            reason: "refused".into(),
                        });
                    }
                }
                String::new()
            }
            _ => panic!("unexpected action: {action}"),
        };
        Ok(format!(
            "<s:Envelope xmlns:s='http://schemas.xmlsoap.org/soap/envelope/'><s:Body><u:{action}Response xmlns:u='urn:x'>{out}</u:{action}Response></s:Body></s:Envelope>"
        ))
    }
}

fn fixture(write: Write) -> (Speaker, Player, Vec<HouseholdState>) {
    let speaker = Speaker {
        source: Cell::new(MUSIC),
        writes: Cell::new(0),
        write,
    };
    let player = Player {
        id: PlayerId(ID.into()),
        room_name: "Theater".into(),
        ip: IpAddr::from([192, 0, 2, 10]),
        model: "Home Theater".into(),
        generation: Generation::S2,
    };
    let houses = vec![HouseholdState {
        players: vec![player.clone()],
        ..Default::default()
    }];
    (speaker, player, houses)
}

#[test]
fn tv_selection_confirms_lost_replies_without_replaying_and_preserves_definite_faults() {
    for write in [
        Write::Acknowledged,
        Write::Lost { applied: true },
        Write::Lost { applied: false },
        Write::Refused,
    ] {
        let (speaker, player, houses) = fixture(write);
        let prepared = PreparedTvInput::prepare(&speaker, &player).unwrap();
        let result = prepared.select(&speaker, &houses, &player.id);
        match write {
            Write::Acknowledged | Write::Lost { applied: true } => result.unwrap(),
            Write::Lost { applied: false } => {
                assert!(matches!(result, Err(CoreError::Uncertain(_))))
            }
            Write::Refused => assert!(matches!(
                result,
                Err(CoreError::Proto(ProtoError::SoapFault { code: 701, .. }))
            )),
        }
        assert_eq!(speaker.writes.get(), 1);
    }
}

#[test]
fn changing_source_after_preparation_refuses_the_write() {
    let (speaker, player, houses) = fixture(Write::Acknowledged);
    let prepared = PreparedTvInput::prepare(&speaker, &player).unwrap();
    speaker.source.set("https://example.invalid/changed");
    assert!(matches!(
        prepared.select(&speaker, &houses, &player.id),
        Err(CoreError::TargetChanged(_))
    ));
    assert_eq!(speaker.writes.get(), 0);
}
