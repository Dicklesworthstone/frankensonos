//! Recovery uses the contacted coordinator's identity when its advertised
//! address is stale, without accepting a different player or changing group.

use super::*;
use fsonos_proto::soap::{ZONE_GROUP_TOPOLOGY, args_xml, envelope, parse_response};
use fsonos_proto::ssdp::description_url;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    DifferentPlayer,
    BootDuringDescription,
    DuplicatePlayer,
    BootAfterSeek,
}

struct Endpoint<'a> {
    observed: Observed<'a>,
    host: IpAddr,
    coordinator: &'a PlayerId,
    fault: Fault,
    descriptions: Cell<usize>,
}

impl<'a> Endpoint<'a> {
    fn new(rig: &'a Rig, fault: Fault) -> Self {
        Self {
            observed: Observed::new(&rig.lan),
            host: rig.host(),
            coordinator: &rig.coordinator,
            fault,
            descriptions: Cell::new(0),
        }
    }
}

impl Transport for Endpoint<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let response = self.observed.soap_post(host, path, action, body)?;
        if !action.trim_matches('"').ends_with("#GetZoneGroupState") {
            return Ok(response);
        }
        let parsed = parse_response(&response, "GetZoneGroupState")?;
        let document = parsed.require("ZoneGroupState")?;
        let mut stale = document.replace(
            &description_url(self.host),
            "http://192.0.2.250:1400/xml/device_description.xml",
        );
        assert_ne!(stale, document, "fixture must advertise a stale endpoint");
        if (self.fault == Fault::BootDuringDescription && self.descriptions.get() > 0)
            || (self.fault == Fault::BootAfterSeek && self.observed.sought.get())
        {
            let prefix = "BootSeq=\"";
            let start = stale.find(prefix).unwrap() + prefix.len();
            let end = start + stale[start..].find('"').unwrap();
            let boot = stale[start..end].parse::<u32>().unwrap();
            stale.replace_range(start..end, &boot.wrapping_add(1).to_string());
        }
        if self.fault == Fault::DuplicatePlayer {
            stale = stale.replace(
                "</ZoneGroup>",
                &format!(
                    "<ZoneGroupMember UUID=\"{}\" \
                     Location=\"http://192.0.2.249:1400/xml/device_description.xml\" \
                     ZoneName=\"Conflicting duplicate\"/></ZoneGroup>",
                    self.coordinator.0
                ),
            );
        }
        Ok(envelope(
            &ZONE_GROUP_TOPOLOGY,
            "GetZoneGroupStateResponse",
            &args_xml(&[("ZoneGroupState", &stale)]),
        ))
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        assert_eq!(url, description_url(self.host));
        self.descriptions.set(self.descriptions.get() + 1);
        let description = self.observed.inner.http_get(url)?;
        if self.fault == Fault::DifferentPlayer {
            assert!(description.contains(&self.coordinator.0));
            return Ok(description.replace(&self.coordinator.0, "DifferentPhysicalPlayer"));
        }
        Ok(description)
    }
}

#[test]
fn a_verified_live_endpoint_recovers_despite_its_stale_advertised_address() {
    for s2 in [false, true] {
        let (rig, pool, mut store, mut feed) = started(s2, 1);
        let next = feed.queued()[1].first().unwrap();
        let heard = plays(&store);
        let queue = rig.queue();
        rig.sim.playback_error(ROOM).unwrap();
        let event = sample(&rig);
        let endpoint = Endpoint::new(&rig, Fault::None);
        deliver(
            &rig,
            &mut feed,
            &pool,
            &mut store,
            &endpoint,
            &event,
            MIDNIGHT + 1,
        )
        .unwrap();
        assert_eq!(endpoint.observed.writes(), ["Seek", "Play"]);
        assert!(endpoint.descriptions.get() > 0);
        assert_eq!(rig.position(), next);
        assert_eq!(rig.queue(), queue);
        assert_eq!(plays(&store), heard);
        assert!(feed.take_recovery_notice().unwrap().playing);
        assert!(feed.is_active());
        // Queue reconciliation and the next ordinary refill use the same
        // endpoint proof; recovering once must not leave a stalled feeder.
        let playing = sample(&rig);
        assert_eq!(
            deliver(
                &rig,
                &mut feed,
                &pool,
                &mut store,
                &endpoint,
                &playing,
                MIDNIGHT + 2,
            )
            .unwrap(),
            1
        );
        assert!(
            endpoint
                .observed
                .writes()
                .iter()
                .any(|action| action == "AddURIToQueue")
        );
    }
}

#[test]
fn unverified_or_changed_endpoint_evidence_never_authorizes_recovery_play() {
    for s2 in [false, true] {
        for fault in [
            Fault::DifferentPlayer,
            Fault::BootDuringDescription,
            Fault::DuplicatePlayer,
            Fault::BootAfterSeek,
        ] {
            let (rig, pool, mut store, mut feed) = started(s2, 1);
            let heard = plays(&store);
            let queue = rig.queue();
            rig.sim.playback_error(ROOM).unwrap();
            let event = sample(&rig);
            let endpoint = Endpoint::new(&rig, fault);
            let result = deliver(
                &rig,
                &mut feed,
                &pool,
                &mut store,
                &endpoint,
                &event,
                MIDNIGHT + 1,
            );
            if fault == Fault::BootAfterSeek {
                assert!(matches!(result, Err(FeedError::RecoveryStopped(_))));
                assert_eq!(endpoint.observed.writes(), ["Seek"]);
                assert!(!feed.is_active());
            } else {
                assert!(endpoint.observed.writes().is_empty());
                assert_eq!(rig.position(), event.queue_position.unwrap());
                assert!(feed.is_active());
            }
            assert_eq!(sample(&rig).transport, Some(TransportState::Stopped));
            assert_eq!(rig.queue(), queue);
            assert_eq!(plays(&store), heard);
            assert!(feed.take_recovery_notice().is_none());
        }
    }
}
