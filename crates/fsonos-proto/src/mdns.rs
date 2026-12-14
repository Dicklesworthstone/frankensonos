//! mDNS / DNS-SD discovery (UDP multicast `224.0.0.251:5353`).
//!
//! A second, independent discovery channel next to SSDP — the players' own
//! daemon reconciles SSDP and mDNS sightings, and so do we. Verified live on
//! the owner's LAN (2026-10-07): S2 players advertise
//! `RINCON_<UUID>01400@<Room>` with TXT `uuid=`, `hhid=`, `mhhid=`,
//! `bootseq=`, `location=`, `sslport=1443`, `wss=/websocket/api`; S1 players
//! advertise `Sonos-<MAC>` with a minimal TXT (`info=`, `vers=1`,
//! `protovers=`). Bridges do not advertise. Parsing is pure here; the socket
//! lives in [`crate::net`].

use crate::ProtoError;
use std::net::Ipv4Addr;
use std::time::Duration;

/// The mDNS multicast group and port.
pub const MDNS_ADDR: &str = "224.0.0.251:5353";

/// The DNS-SD service type Sonos players advertise.
pub const SONOS_SERVICE: &str = "_sonos._tcp.local";

/// A multicast-QU PTR question for [`SONOS_SERVICE`]: `id` 0, recursion
/// off, one question, the unicast-response (QU) class bit set. Both
/// generations answer this pattern (S1 players ignore raw ephemeral-port
/// probes; the capture notes in `docs/PROTOCOL.md` §1 record the
/// difference), so [`crate::net::Lan::mdns_search`] uses this for its initial
/// browse and retains QU on detail lookups and retries.
#[must_use]
pub fn query() -> Vec<u8> {
    let message = franken_dns::Message {
        questions: vec![franken_dns::Question {
            name: franken_dns::Name::from_dotted(SONOS_SERVICE).expect("static service name"),
            qtype: TYPE_PTR,
            qclass: franken_dns::CLASS_IN,
            unicast_response: true,
        }],
        ..franken_dns::Message::default()
    };
    franken_dns::encode(&message).expect("static service question fits DNS bounds")
}

/// A resource record's payload, decoded for the types Sonos uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordData {
    /// PTR: the instance name (e.g. `RINCON_…01400@Kitchen Counter`).
    Ptr(String),
    /// SRV: port and target host.
    Srv { port: u16, target: String },
    /// TXT: the raw `key=value` (or bare `key`) strings, in order.
    Txt(Vec<String>),
    /// A: the host's IPv4 address.
    A(Ipv4Addr),
    /// Any other record type: ignored on purpose.
    Other,
}

/// One resource record from the answer/authority/additional sections.
/// Names use reversible DNS escapes so literal dots and binary labels retain
/// their identity. [`SonosAdvert::instance`] is the readable UTF-8 projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub rr_type: u16,
    pub ttl: u32,
    pub data: RecordData,
}

/// A parsed DNS message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsMessage {
    pub id: u16,
    pub is_response: bool,
    /// Questions as (name, qtype).
    pub questions: Vec<(String, u16)>,
    pub records: Vec<Record>,
}

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;

/// A reversible DNS identity for matching records. Displayed room names are
/// decoded separately; literal dots, backslashes and binary bytes must never
/// collapse distinct DNS labels into the same lookup key.
fn text_name(name: &franken_dns::Name) -> String {
    if name.is_root() {
        String::new()
    } else {
        name.to_string()
    }
}

fn readable_instance(identity: &str) -> String {
    identity
        .parse::<franken_dns::Name>()
        .ok()
        .and_then(|name| {
            name.labels()
                .iter()
                .map(|label| std::str::from_utf8(label).ok())
                .collect::<Option<Vec<_>>>()
                .map(|labels| labels.join("."))
        })
        .unwrap_or_else(|| identity.to_owned())
}

/// Preserve the existing Sonos text model at the shared codec/cache boundary.
pub(crate) fn project_record(record: franken_dns::Record) -> Record {
    use franken_dns::RecordData as Data;

    Record {
        name: text_name(&record.name),
        rr_type: record.rr_type(),
        ttl: record.ttl,
        data: match record.data {
            Data::Ptr(name) => RecordData::Ptr(text_name(&name)),
            Data::Srv { port, target, .. } => RecordData::Srv {
                port,
                target: text_name(&target),
            },
            Data::Txt(values) => RecordData::Txt(
                values
                    .into_iter()
                    .map(|value| String::from_utf8_lossy(&value).into_owned())
                    .collect(),
            ),
            Data::A(address) => RecordData::A(address),
            _ => RecordData::Other,
        },
    }
}

/// Parse a DNS message into the existing Sonos-facing text model. Wire parsing
/// and bounds are shared with the standalone `franken-dns` crate. Call its
/// `decode` directly when section boundaries, classes or binary labels matter.
pub fn parse_message(bytes: &[u8]) -> Result<DnsMessage, ProtoError> {
    let message = franken_dns::decode(bytes)
        .map_err(|error| ProtoError::Malformed(format!("mdns: {error}")))?;
    let records = message
        .records()
        .filter(|record| record.class == franken_dns::CLASS_IN)
        .cloned()
        .map(project_record)
        .collect();
    Ok(DnsMessage {
        id: message.id,
        is_response: message.is_response(),
        questions: message
            .questions
            .iter()
            .map(|question| (text_name(&question.name), question.qtype))
            .collect(),
        records,
    })
}

/// One Sonos player advertisement, assembled from a message's records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SonosAdvert {
    /// The PTR instance name, e.g. `RINCON_…01400@Kitchen Counter` (S2 style)
    /// or `Sonos-<MAC>` (S1 style).
    pub instance: String,
    /// Player UUID: TXT `uuid=`, else parsed from the instance name.
    pub uuid: Option<String>,
    /// Household ID from TXT `hhid=` (S2 only; S1 omits it).
    pub household: Option<String>,
    /// TXT `bootseq=` — increments when the player reboots.
    pub boot_seq: Option<u32>,
    /// TXT `location=` — the device-description URL.
    pub location: Option<String>,
    /// SRV port (1443 on both generations observed).
    pub port: Option<u16>,
    /// The host's IPv4 address from the A record, if present.
    pub addr: Option<Ipv4Addr>,
}

/// One link's finite discovery window. The transport supplies packet arrival
/// times and the window's final elapsed time; the browser owns no sockets.
pub(crate) struct Discovery {
    browser: franken_dns::Discovery,
}

impl Default for Discovery {
    fn default() -> Self {
        let service = franken_dns::Name::from_dotted(SONOS_SERVICE).expect("static service name");
        let mut browser = franken_dns::Discovery::new(service);
        browser
            .add_scope(0, Duration::ZERO)
            .expect("the initial discovery scope fits the browser limits");
        Self { browser }
    }
}

impl Discovery {
    pub(crate) fn receive(&mut self, datagram: &[u8], elapsed: Duration) -> Vec<Vec<u8>> {
        // Malformed datagrams do not discard the valid records already seen.
        self.browser
            .ingest(0, datagram, elapsed)
            .map(unicast_queries)
            .unwrap_or_default()
    }

    pub(crate) fn poll(&mut self, elapsed: Duration) -> Vec<Vec<u8>> {
        self.browser
            .poll(elapsed)
            .map(unicast_queries)
            .unwrap_or_default()
    }

    pub(crate) fn next_deadline(&self) -> Option<Duration> {
        self.browser.next_deadline()
    }

    pub(crate) fn finish(mut self, elapsed: Duration) -> Vec<SonosAdvert> {
        // Expire records even if no packet arrived after their TTL or goodbye.
        let _ = self.poll(elapsed);
        sonos_adverts_from_records(
            &self
                .browser
                .records(0)
                .map(project_record)
                .collect::<Vec<_>>(),
        )
    }
}

/// The Sonos transport listens on an ephemeral socket, and S1 needs QU even
/// on retries. Keep that compatibility policy out of the general DNS browser.
fn unicast_queries(update: franken_dns::DiscoveryUpdate) -> Vec<Vec<u8>> {
    update
        .queries
        .into_iter()
        .map(|query| {
            let mut message =
                franken_dns::decode(&query.bytes).expect("the browser encodes valid DNS questions");
            for question in &mut message.questions {
                question.unicast_response = true;
            }
            franken_dns::encode(&message)
                .expect("changing only QU preserves the browser's DNS bounds")
        })
        .collect()
}

/// Extract Sonos player advertisements from one response. For a discovery
/// window whose replies span multiple datagrams, use
/// [`sonos_adverts_from_records`] after collecting their resource records.
#[must_use]
pub fn sonos_adverts(msg: &DnsMessage) -> Vec<SonosAdvert> {
    if !msg.is_response {
        return Vec::new();
    }
    sonos_adverts_from_records(&msg.records)
}

fn same_record_data(left: &RecordData, right: &RecordData) -> bool {
    match (left, right) {
        (RecordData::Ptr(left), RecordData::Ptr(right)) => left.eq_ignore_ascii_case(right),
        (
            RecordData::Srv {
                port: left_port,
                target: left_target,
            },
            RecordData::Srv {
                port: right_port,
                target: right_target,
            },
        ) => left_port == right_port && left_target.eq_ignore_ascii_case(right_target),
        _ => left == right,
    }
}

// A goodbye for an old address must not erase a newer address on the
// same hostname. Record identity includes the RDATA, not just name/type.
fn latest_live_record<'a>(records: &'a [Record], name: &str, rr_type: u16) -> Option<&'a Record> {
    records
        .iter()
        .enumerate()
        .rev()
        .find(|(index, record)| {
            record.ttl > 0
                && record.rr_type == rr_type
                && record.name.eq_ignore_ascii_case(name)
                && !records[index + 1..].iter().any(|later| {
                    later.rr_type == rr_type
                        && later.name.eq_ignore_ascii_case(name)
                        && same_record_data(&record.data, &later.data)
                })
        })
        .map(|(_, record)| record)
}

/// Resolve the PTR, SRV, TXT and A records collected during a discovery
/// window. DNS-SD is not obliged to send those records in one datagram, or
/// in any particular order. A PTR-only response can therefore be completed
/// by SRV/TXT/A records from subsequent responses.
///
/// This text-model compatibility helper has no arrival clock or cache-flush
/// metadata. It selects the latest surviving record and applies goodbyes only
/// to matching data. Live discovery uses the scoped `franken-dns` browser for
/// elapsed TTLs, cache-flush replacement and the one-second goodbye grace.
#[must_use]
pub fn sonos_adverts_from_records(records: &[Record]) -> Vec<SonosAdvert> {
    let mut out: Vec<(String, SonosAdvert)> = Vec::new();
    for rec in records {
        let RecordData::Ptr(instance) = &rec.data else {
            continue;
        };
        if !rec.name.eq_ignore_ascii_case(SONOS_SERVICE) {
            continue;
        }
        let bare = strip_service_domain(instance);
        if rec.ttl == 0 {
            out.retain(|(key, _)| !key.eq_ignore_ascii_case(bare));
            continue;
        }
        if out.iter().any(|(key, _)| key.eq_ignore_ascii_case(bare)) {
            continue;
        }
        let mut advert = SonosAdvert {
            instance: readable_instance(bare),
            uuid: None,
            household: None,
            boot_seq: None,
            location: None,
            port: None,
            addr: None,
        };

        // mDNS additional records can precede the PTR, or arrive in another
        // packet. Locate the SRV target first, then its A record, without
        // relying on the order in which either appeared on the wire. A
        // goodbye as the latest record of either kind leaves the value empty.
        if let Some(srv) = latest_live_record(records, instance, TYPE_SRV)
            && srv.ttl > 0
            && let RecordData::Srv { port, target } = &srv.data
        {
            advert.port = Some(*port);
            if let Some(a) = latest_live_record(records, target, TYPE_A)
                && a.ttl > 0
                && let RecordData::A(addr) = &a.data
            {
                advert.addr = Some(*addr);
            }
        }
        if let Some(txt) = latest_live_record(records, instance, TYPE_TXT)
            && txt.ttl > 0
            && let RecordData::Txt(txts) = &txt.data
        {
            for t in txts {
                if let Some((key, value)) = t.split_once('=') {
                    match key.to_ascii_lowercase().as_str() {
                        "uuid" => advert.uuid = Some(value.to_string()),
                        "hhid" => advert.household = Some(value.to_string()),
                        "bootseq" => advert.boot_seq = value.parse().ok(),
                        "location" => advert.location = Some(value.to_string()),
                        _ => {}
                    }
                }
            }
        }
        if advert.uuid.is_none() {
            advert.uuid = uuid_from_instance(&advert.instance);
        }
        out.push((bare.to_owned(), advert));
    }
    out.into_iter().map(|(_, advert)| advert).collect()
}

/// Strip the `._sonos._tcp.local` service suffix from an instance FQDN
/// (case-insensitive), leaving the bare instance name dns-sd displays.
/// Compares on bytes: slicing the `&str` at a computed offset could land
/// inside a multi-byte UTF-8 character of a non-ASCII room name and panic.
/// The suffix starts with ASCII `.`, so whenever it matches, the cut is a
/// char boundary.
fn strip_service_domain(name: &str) -> &str {
    const SUFFIX: &str = "._sonos._tcp.local";
    let bytes = name.as_bytes();
    let cut = bytes.len().saturating_sub(SUFFIX.len());
    let separator_is_unescaped = bytes[..cut]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count()
        .is_multiple_of(2);
    if bytes.len() > SUFFIX.len()
        && separator_is_unescaped
        && bytes[bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX.as_bytes())
    {
        &name[..name.len() - SUFFIX.len()]
    } else {
        name
    }
}

/// The `RINCON_<12-hex>01400` UUID embedded in either bare instance style:
/// `RINCON_<UUID>01400@<room>` (S2) or `Sonos-<MAC>` (S1).
#[must_use]
pub fn uuid_from_instance(instance: &str) -> Option<String> {
    if let Some(rest) = instance.strip_prefix("RINCON_") {
        return rest.split('@').next().map(|u| format!("RINCON_{u}"));
    }
    if let Some(rest) = instance.strip_prefix("Sonos-") {
        let mac: String = rest.chars().take(12).collect();
        if mac.len() == 12 && mac.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("RINCON_{}01400", mac.to_uppercase()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal response with one Sonos PTR + SRV/TXT/A additional
    /// records, exercising compression (the service name repeats).
    #[allow(clippy::cast_possible_truncation)] // test packets: every length fits
    fn build_response(instance: &str, txts: &[&str], port: u16, ip: [u8; 4]) -> Vec<u8> {
        let mut b = Vec::new();
        // header: id 0, response, 0 questions, 1 answer, 0 authority, 3 additional
        b.extend_from_slice(&[0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3]);
        let svc = b"_sonos._tcp.local";
        let put_name = |b: &mut Vec<u8>, name: &str| {
            for label in name.split('.') {
                b.push(label.len() as u8);
                b.extend_from_slice(label.as_bytes());
            }
            b.push(0);
        };
        // answer: PTR _sonos._tcp.local -> instance
        put_name(&mut b, std::str::from_utf8(svc).unwrap());
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes()); // cache-flush class IN
        b.extend_from_slice(&4500u32.to_be_bytes());
        let rlen_pos = b.len();
        b.extend_from_slice(&[0, 0]);
        let rstart = b.len();
        put_name(&mut b, instance);
        let rdlen = (b.len() - rstart) as u16;
        b[rlen_pos] = (rdlen >> 8) as u8;
        b[rlen_pos + 1] = rdlen as u8;
        // additional: SRV on instance (name via pointer to its first occurrence)
        // find instance offset in packet
        let first_label = instance.split('.').next().unwrap();
        let inst_off = b
            .windows(first_label.len())
            .position(|w| w == first_label.as_bytes())
            .unwrap()
            - 1;
        let put_ptr = |b: &mut Vec<u8>| {
            let ptr = 0xC000u16 | (inst_off as u16);
            b.extend_from_slice(&ptr.to_be_bytes());
        };
        // SRV
        put_ptr(&mut b);
        b.extend_from_slice(&TYPE_SRV.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        let target = "sonos000E58A00001.local";
        let mut rdata = Vec::new();
        rdata.extend_from_slice(&[0, 0, 0, 0]);
        rdata.extend_from_slice(&port.to_be_bytes());
        for label in target.split('.') {
            rdata.push(label.len() as u8);
            rdata.extend_from_slice(label.as_bytes());
        }
        rdata.push(0);
        b.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        b.extend_from_slice(&rdata);
        // TXT
        put_ptr(&mut b);
        b.extend_from_slice(&TYPE_TXT.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        let mut rdata = Vec::new();
        for t in txts {
            rdata.push(t.len() as u8);
            rdata.extend_from_slice(t.as_bytes());
        }
        b.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        b.extend_from_slice(&rdata);
        // A on target host: point at the SRV target's first label (unique —
        // searching bare "sonos" would hit _sonos._tcp.local instead).
        let host_label = target.split('.').next().unwrap();
        let host_off = b
            .windows(host_label.len())
            .rposition(|w| w == host_label.as_bytes())
            .unwrap()
            - 1;
        b.extend_from_slice(&(0xC000u16 | (host_off as u16)).to_be_bytes());
        b.extend_from_slice(&TYPE_A.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes());
        b.extend_from_slice(&120u32.to_be_bytes());
        b.extend_from_slice(&4u16.to_be_bytes());
        b.extend_from_slice(&ip);
        b
    }

    #[test]
    fn query_is_the_standard_multicast_qu_ptr_question() {
        let bytes = query();
        // Header (id 0, query, one question), `_sonos._tcp.local`,
        // QTYPE PTR, QCLASS QU+IN — byte for byte.
        let expected: Vec<u8> = [
            &b"\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00"[..],
            b"\x06_sonos\x04_tcp\x05local\x00",
            &b"\x00\x0c\x80\x01"[..],
        ]
        .concat();
        assert_eq!(bytes, expected);
    }

    fn cached_adverts(browser: &franken_dns::Browser) -> Vec<SonosAdvert> {
        sonos_adverts_from_records(&browser.records(0).map(project_record).collect::<Vec<_>>())
    }

    #[test]
    fn recent_lower_sorting_replacements_remain_latest_in_the_sonos_adapter() {
        use std::time::Duration;
        let instance = "Sonos-000E58A00001";
        let old = build_response(instance, &["bootseq=9"], 1443, [192, 0, 2, 200]);
        let new = build_response(instance, &["bootseq=10"], 1400, [192, 0, 2, 10]);
        let mut browser =
            franken_dns::Browser::new(franken_dns::Name::from_dotted(SONOS_SERVICE).unwrap());
        browser.ingest(0, &old, Duration::ZERO).unwrap();
        browser.ingest(0, &new, Duration::from_millis(500)).unwrap();
        // Both versions survive the RFC protection for recent announcements.
        // A value-ordered cache would place the old .200/1443/bootseq=9 last,
        // confusing the compatibility adapter's latest-record-wins contract.
        assert_eq!(browser.records(0).count(), 7);
        let adverts = cached_adverts(&browser);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 10)));
        assert_eq!(adverts[0].port, Some(1400));
        assert_eq!(adverts[0].boot_seq, Some(10));
    }

    #[test]
    fn repeated_answers_cannot_hide_a_later_withdrawal_from_sonos_discovery() {
        use std::time::Duration;
        let packet = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        let mut browser =
            franken_dns::Browser::new(franken_dns::Name::from_dotted(SONOS_SERVICE).unwrap());
        // The old append-only limit was exhausted after 512 four-record replies.
        for _ in 0..600 {
            browser.ingest(0, &packet, Duration::ZERO).unwrap();
        }
        assert_eq!(browser.records(0).count(), 4);
        assert_eq!(cached_adverts(&browser).len(), 1);
        let mut withdrawal = franken_dns::decode(&packet).unwrap();
        withdrawal.additionals.clear();
        withdrawal.answers[0].ttl = 0;
        browser
            .ingest(
                0,
                &franken_dns::encode(&withdrawal).unwrap(),
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(cached_adverts(&browser).len(), 1, "RFC goodbye grace");
        browser.advance(Duration::from_secs(3)).unwrap();
        assert!(cached_adverts(&browser).is_empty());
    }

    #[test]
    fn a_quiet_discovery_window_expires_addresses_without_losing_ptr_identity() {
        use std::time::Duration;
        let packet = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        let mut message = franken_dns::decode(&packet).unwrap();
        message
            .additionals
            .iter_mut()
            .find(|record| matches!(record.data, franken_dns::RecordData::A(_)))
            .unwrap()
            .ttl = 1;
        let mut browser =
            franken_dns::Browser::new(franken_dns::Name::from_dotted(SONOS_SERVICE).unwrap());
        browser
            .ingest(0, &franken_dns::encode(&message).unwrap(), Duration::ZERO)
            .unwrap();
        assert!(cached_adverts(&browser)[0].addr.is_some());
        browser.advance(Duration::from_secs(1)).unwrap();
        let adverts = cached_adverts(&browser);
        assert_eq!(adverts.len(), 1);
        assert!(adverts[0].addr.is_none());
        assert!(adverts[0].uuid.is_some());
        assert_eq!(adverts[0].port, Some(1443));
    }

    #[test]
    fn parses_response_with_compression() {
        let bytes = build_response(
            "RINCON_000E58A0000101400@Kitchen",
            &[
                "uuid=RINCON_000E58A0000101400",
                "hhid=Sonos_EXAMPLEHH",
                "bootseq=39",
            ],
            1443,
            [192, 0, 2, 22],
        );
        let msg = parse_message(&bytes).unwrap();
        assert!(msg.is_response);
        assert_eq!(msg.records.len(), 4);
        let ads = sonos_adverts(&msg);
        assert_eq!(ads.len(), 1);
        let ad = &ads[0];
        assert_eq!(ad.instance, "RINCON_000E58A0000101400@Kitchen");
        assert_eq!(ad.uuid.as_deref(), Some("RINCON_000E58A0000101400"));
        assert_eq!(ad.household.as_deref(), Some("Sonos_EXAMPLEHH"));
        assert_eq!(ad.boot_seq, Some(39));
        assert_eq!(ad.port, Some(1443));
        assert_eq!(ad.addr, Some(Ipv4Addr::new(192, 0, 2, 22)));
    }

    #[test]
    fn derives_uuid_from_either_instance_style() {
        assert_eq!(
            uuid_from_instance("RINCON_000E58A0000101400@Kitchen"),
            Some("RINCON_000E58A0000101400".into())
        );
        assert_eq!(
            uuid_from_instance("Sonos-000E58A00001"),
            Some("RINCON_000E58A0000101400".into())
        );
        assert_eq!(uuid_from_instance("something-else"), None);
    }

    #[test]
    fn records_in_separate_packets_and_in_any_order_complete_the_player() {
        let wire = build_response(
            "RINCON_000E58A0000101400@Kitchen",
            &["uuid=RINCON_000E58A0000101400", "hhid=TEST_HOUSE"],
            1443,
            [192, 0, 2, 22],
        );
        let response = parse_message(&wire).unwrap();
        // The A and TXT replies arrive first; a PTR without SRV/TXT/A
        // cannot yet supply an address for inventory's description fetch.
        let first = DnsMessage {
            records: vec![response.records[3].clone(), response.records[2].clone()],
            ..response.clone()
        };
        let second = DnsMessage {
            records: vec![response.records[0].clone(), response.records[1].clone()],
            ..response.clone()
        };
        assert!(sonos_adverts(&first).is_empty());
        assert_eq!(sonos_adverts(&second)[0].addr, None);
        let records: Vec<Record> = first
            .records
            .iter()
            .chain(&second.records)
            .cloned()
            .collect();
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 22)));
        assert_eq!(adverts[0].household.as_deref(), Some("TEST_HOUSE"));
        assert_eq!(adverts[0].port, Some(1443));
    }

    #[test]
    fn dns_names_are_case_insensitive_and_goodbyes_are_ignored() {
        let wire = build_response(
            "Sonos-000E58A00001._sonos._tcp.local",
            &["vers=1"],
            1443,
            [192, 0, 2, 11],
        );
        let mut response = parse_message(&wire).unwrap();
        response.records[0].name.make_ascii_uppercase();
        response.records[1].name.make_ascii_uppercase();
        response.records[3].name.make_ascii_uppercase();
        let adverts = sonos_adverts(&response);
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 11)));
        response.records[0].ttl = 0;
        assert!(sonos_adverts(&response).is_empty());
        response.records[0].ttl = 4500;
        response.is_response = false;
        assert!(sonos_adverts(&response).is_empty());
    }

    #[test]
    fn goodbye_removes_an_earlier_alive_and_a_new_alive_rediscovers() {
        let wire = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        let response = parse_message(&wire).unwrap();
        let mut records = response.records.clone();
        assert_eq!(sonos_adverts_from_records(&records).len(), 1);

        let mut goodbye = response.records[0].clone();
        goodbye.ttl = 0;
        records.push(goodbye);
        assert!(sonos_adverts_from_records(&records).is_empty());

        records.push(response.records[0].clone());
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 11)));
    }

    #[test]
    fn rejects_truncated_messages() {
        assert!(parse_message(&[0u8; 5]).is_err());
        let mut good = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        assert!(parse_message(&good).is_ok());
        good.truncate(good.len() - 3);
        assert!(parse_message(&good).is_err());
    }

    #[test]
    fn non_ascii_instance_names_never_panic_in_suffix_strip() {
        // Here the would-be suffix cut point lands inside the two-byte 'é'
        // (byte 16 of 33): comparing on bytes instead of slicing the str at
        // a computed offset keeps this from panicking, and the non-matching
        // suffix leaves the instance untouched.
        let inside = format!("{}é{}", "a".repeat(15), "b".repeat(16));
        let records = vec![Record {
            name: SONOS_SERVICE.to_string(),
            rr_type: TYPE_PTR,
            ttl: 4500,
            data: RecordData::Ptr(inside.clone()),
        }];
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].instance, inside);

        // A non-ASCII room name that genuinely carries the suffix strips.
        let records = vec![Record {
            name: SONOS_SERVICE.to_string(),
            rr_type: TYPE_PTR,
            ttl: 4500,
            data: RecordData::Ptr("Küche._sonos._tcp.local".to_string()),
        }];
        assert_eq!(sonos_adverts_from_records(&records)[0].instance, "Küche");
    }

    /// A response header announcing `an` answers.
    fn response_header(an: u16) -> Vec<u8> {
        let mut b = vec![0, 0, 0x84, 0, 0, 0];
        b.extend_from_slice(&an.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 0]);
        b
    }

    #[test]
    fn zero_rdlength_ptr_cannot_consume_the_next_record() {
        let mut b = response_header(2);
        // Answer 1: PTR with RDLENGTH 0 — a name is at least the root octet,
        // so this is malformed. A decoder that ignores RDLENGTH would read
        // the next record's bytes as the PTR target.
        b.push(0); // root name
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        // Answer 2: a valid A record the greedy read would swallow.
        b.push(0);
        b.extend_from_slice(&TYPE_A.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&120u32.to_be_bytes());
        b.extend_from_slice(&4u16.to_be_bytes());
        b.extend_from_slice(&[192, 0, 2, 1]);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn ptr_and_srv_names_must_end_exactly_at_rdlength() {
        // PTR rdata: the root name (1 octet) plus 2 octets of padding that
        // RDLENGTH wrongly claims.
        let mut b = response_header(1);
        b.push(0);
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&3u16.to_be_bytes());
        b.extend_from_slice(&[0, 0xAA, 0xBB]);
        assert!(parse_message(&b).is_err());

        // SRV rdata: 6 fixed octets plus a root-name target (1 octet), but
        // RDLENGTH claims one more.
        let mut b = response_header(1);
        b.push(0);
        b.extend_from_slice(&TYPE_SRV.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&8u16.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 0, 0x05, 0x67, 0, 0xAA]);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn ptr_rdata_may_compress_into_the_datagram() {
        // The question holds the service name at offset 12; the PTR's target
        // is one label plus a compression pointer back to it, exactly filling
        // its RDLENGTH.
        let mut b = vec![0, 0, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 0];
        let qname_off = u16::try_from(b.len()).unwrap();
        for label in ["_sonos", "_tcp", "local"] {
            b.push(u8::try_from(label.len()).unwrap());
            b.extend_from_slice(label.as_bytes());
        }
        b.push(0);
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes());
        let ptr = 0xC000u16 | qname_off;
        b.extend_from_slice(&ptr.to_be_bytes()); // answer name
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&0x8001u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&7u16.to_be_bytes()); // 1+4 label + 2 pointer
        b.push(4);
        b.extend_from_slice(b"Inst");
        b.extend_from_slice(&ptr.to_be_bytes());
        let msg = parse_message(&b).unwrap();
        assert_eq!(
            msg.records[0].data,
            RecordData::Ptr("Inst._sonos._tcp.local".to_string())
        );
    }

    #[test]
    fn txt_strings_must_not_cross_the_rdata_end() {
        // The string claims 5 octets; RDLENGTH leaves room for 1, and the
        // bytes a greedy read would swallow belong to the following A record.
        let mut b = response_header(2);
        b.push(0);
        b.extend_from_slice(&TYPE_TXT.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&2u16.to_be_bytes());
        b.extend_from_slice(&[5, b'a']);
        b.push(0);
        b.extend_from_slice(&TYPE_A.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&120u32.to_be_bytes());
        b.extend_from_slice(&4u16.to_be_bytes());
        b.extend_from_slice(&[192, 0, 2, 1]);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn absurd_counts_in_a_tiny_packet_error_without_huge_allocation() {
        // A bare 12-byte header claiming ~196K records: preallocation is
        // clamped by what the remaining bytes could plausibly hold (zero
        // records here), and the parse errors on the missing record bytes.
        let mut b = vec![
            0, 0, 0x84, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        assert!(parse_message(&b).is_err());
        b.extend_from_slice(&[0u8; 64]);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn names_may_have_more_labels_than_the_pointer_hop_limit() {
        // 33 one-character labels: 67 wire octets, well within the 255-octet
        // name bound, but more label reads than the old 32-hop loop limit
        // (which counted labels as hops) allowed.
        let mut b = response_header(1);
        b.push(0);
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&67u16.to_be_bytes());
        for _ in 0..33 {
            b.push(1);
            b.push(b'a');
        }
        b.push(0);
        let msg = parse_message(&b).unwrap();
        let expected: String = (0..33).map(|_| "a").collect::<Vec<_>>().join(".");
        assert_eq!(msg.records[0].data, RecordData::Ptr(expected));
    }

    #[test]
    fn names_beyond_255_wire_octets_are_rejected() {
        // Four 63-octet labels: 4*64 + 1 = 257 wire octets.
        let mut b = response_header(1);
        b.push(0);
        b.extend_from_slice(&TYPE_PTR.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&4500u32.to_be_bytes());
        b.extend_from_slice(&257u16.to_be_bytes());
        for _ in 0..4 {
            b.push(63);
            b.extend_from_slice(&[b'a'; 63]);
        }
        b.push(0);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn a_compression_pointer_loop_is_rejected() {
        // The record name is a pointer to its own offset.
        let mut b = response_header(1);
        let self_off = u16::try_from(b.len()).unwrap();
        b.extend_from_slice(&(0xC000u16 | self_off).to_be_bytes());
        b.extend_from_slice(&TYPE_A.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&120u32.to_be_bytes());
        b.extend_from_slice(&4u16.to_be_bytes());
        b.extend_from_slice(&[192, 0, 2, 1]);
        assert!(parse_message(&b).is_err());
    }

    #[test]
    fn an_old_address_goodbye_preserves_the_newer_address() {
        let wire = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        let response = parse_message(&wire).unwrap();
        let mut records = response.records.clone();
        // A newer address remains alive when the old address says goodbye.
        let mut newer_a = response.records[3].clone();
        newer_a.data = RecordData::A(Ipv4Addr::new(192, 0, 2, 12));
        records.push(newer_a);
        let mut goodbye_a = response.records[3].clone();
        goodbye_a.ttl = 0;
        records.push(goodbye_a);
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].port, Some(1443));
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 12)));
        // A fresh A after the goodbye repopulates the address.
        let mut alive_a = response.records[3].clone();
        alive_a.data = RecordData::A(Ipv4Addr::new(192, 0, 2, 13));
        records.push(alive_a);
        assert_eq!(
            sonos_adverts_from_records(&records)[0].addr,
            Some(Ipv4Addr::new(192, 0, 2, 13))
        );
    }

    #[test]
    fn an_srv_goodbye_invalidates_port_and_address_until_a_fresh_srv() {
        let wire = build_response("Sonos-000E58A00001", &["vers=1"], 1443, [192, 0, 2, 11]);
        let response = parse_message(&wire).unwrap();
        let mut records = response.records.clone();
        let mut goodbye_srv = response.records[1].clone();
        goodbye_srv.ttl = 0;
        records.push(goodbye_srv);
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].port, None);
        assert_eq!(adverts[0].addr, None);
        // A fresh SRV rediscovers both; the still-alive A resolves again.
        records.push(response.records[1].clone());
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts[0].port, Some(1443));
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 11)));
    }

    #[test]
    fn a_txt_goodbye_invalidates_txt_values_without_falling_back() {
        // The TXT uuid deliberately differs from the instance-derived one, so
        // a fallback to the dead TXT would be visible.
        let wire = build_response(
            "Sonos-000E58A00001",
            &[
                "uuid=RINCON_FFFFFFFFFFFF01400",
                "hhid=Sonos_TEST",
                "bootseq=9",
            ],
            1443,
            [192, 0, 2, 11],
        );
        let response = parse_message(&wire).unwrap();
        let mut records = response.records.clone();
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts[0].uuid.as_deref(), Some("RINCON_FFFFFFFFFFFF01400"));
        assert_eq!(adverts[0].household.as_deref(), Some("Sonos_TEST"));

        let mut goodbye_txt = response.records[2].clone();
        goodbye_txt.ttl = 0;
        records.push(goodbye_txt);
        let mut adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        let ad = adverts.remove(0);
        assert_eq!(ad.household, None);
        assert_eq!(ad.boot_seq, None);
        assert_eq!(ad.location, None);
        // Only the instance-derived uuid remains; the dead TXT value is gone.
        assert_eq!(ad.uuid.as_deref(), Some("RINCON_000E58A0000101400"));
        // SRV and A are untouched.
        assert_eq!(ad.port, Some(1443));
        assert_eq!(ad.addr, Some(Ipv4Addr::new(192, 0, 2, 11)));

        // A fresh TXT repopulates the values.
        records.push(response.records[2].clone());
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts[0].household.as_deref(), Some("Sonos_TEST"));
        assert_eq!(adverts[0].uuid.as_deref(), Some("RINCON_FFFFFFFFFFFF01400"));
    }

    fn packet_with_records(records: Vec<franken_dns::Record>) -> Vec<u8> {
        franken_dns::encode(&franken_dns::Message {
            flags: 0x8400,
            answers: records,
            ..franken_dns::Message::default()
        })
        .unwrap()
    }

    #[test]
    fn live_browser_duplicate_bursts_do_not_hide_s1_or_s2_goodbyes() {
        for fixture in [
            &include_bytes!("../tests/fixtures/mdns_response_s1.bin")[..],
            &include_bytes!("../tests/fixtures/mdns_response_s2.bin")[..],
        ] {
            let message = franken_dns::decode(fixture).unwrap();
            let mut discovery = Discovery::default();
            // More wire records than the former append-only collection limit.
            for _ in 0..600 {
                discovery.receive(fixture, Duration::ZERO);
            }
            let observed = sonos_adverts_from_records(
                &discovery
                    .browser
                    .records(0)
                    .map(project_record)
                    .collect::<Vec<_>>(),
            );
            assert_eq!(observed, sonos_adverts(&parse_message(fixture).unwrap()));
            assert!(discovery.browser.records(0).count() <= message.records().count());
            let mut goodbye: Vec<_> = message
                .records()
                .filter(|record| matches!(record.data, franken_dns::RecordData::Ptr(_)))
                .cloned()
                .collect();
            for record in &mut goodbye {
                record.ttl = 0;
            }
            discovery.receive(&packet_with_records(goodbye), Duration::from_secs(1));
            assert!(discovery.finish(Duration::from_secs(3)).is_empty());
        }
    }

    #[test]
    fn live_browser_expires_records_at_the_end_of_a_quiet_window() {
        let message =
            franken_dns::decode(include_bytes!("../tests/fixtures/mdns_response_s2.bin")).unwrap();
        let records: Vec<_> = message
            .records()
            .cloned()
            .map(|mut record| {
                record.ttl = 1;
                record
            })
            .collect();
        let packet = packet_with_records(records);
        let mut discovery = Discovery::default();
        discovery.receive(&packet, Duration::ZERO);
        assert_eq!(discovery.browser.services().len(), 1);
        assert!(discovery.finish(Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn live_browser_keeps_a_new_address_after_the_old_address_goodbye() {
        let fixture = include_bytes!("../tests/fixtures/mdns_response_s2.bin");
        let message = franken_dns::decode(fixture).unwrap();
        let old = message
            .records()
            .find(|record| record.rr_type() == TYPE_A)
            .unwrap();
        let mut replacement = old.clone();
        replacement.data = franken_dns::RecordData::A(Ipv4Addr::new(198, 51, 100, 77));
        let mut goodbye = old.clone();
        goodbye.ttl = 0;
        let mut discovery = Discovery::default();
        discovery.receive(fixture, Duration::ZERO);
        discovery.receive(
            &packet_with_records(vec![replacement]),
            Duration::from_millis(500),
        );
        discovery.receive(
            &packet_with_records(vec![goodbye]),
            Duration::from_millis(600),
        );
        let adverts = discovery.finish(Duration::from_secs(2));
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(198, 51, 100, 77)));
    }

    #[test]
    fn live_browser_keeps_record_classes_and_query_links_separate() {
        let message =
            franken_dns::decode(include_bytes!("../tests/fixtures/mdns_response_s2.bin")).unwrap();
        let mut first_link = Discovery::default();
        let mut second_link = Discovery::default();
        let mut foreign_class = Discovery::default();
        let (names, addresses): (Vec<_>, Vec<_>) = message
            .records()
            .cloned()
            .partition(|record| record.rr_type() != TYPE_A);
        first_link.receive(&packet_with_records(names), Duration::ZERO);
        second_link.receive(&packet_with_records(addresses), Duration::ZERO);
        let foreign = message
            .records()
            .cloned()
            .map(|mut record| {
                record.class = 3;
                record
            })
            .collect();
        foreign_class.receive(&packet_with_records(foreign), Duration::ZERO);
        let first = first_link.finish(Duration::from_secs(2));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].addr, None);
        assert!(second_link.finish(Duration::from_secs(2)).is_empty());
        assert!(foreign_class.finish(Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn live_browser_retries_request_unicast_for_s1_followups() {
        let response =
            franken_dns::decode(include_bytes!("../tests/fixtures/mdns_response_s1.bin")).unwrap();
        let pointer = franken_dns::Message {
            flags: 0x8400,
            answers: response
                .records()
                .filter(|record| record.rr_type() == TYPE_PTR)
                .cloned()
                .collect(),
            ..franken_dns::Message::default()
        };
        let mut discovery = Discovery::default();
        let initial = discovery.receive(&franken_dns::encode(&pointer).unwrap(), Duration::ZERO);
        let retry = discovery.poll(Duration::from_secs(1));
        for queries in [initial, retry] {
            let questions: Vec<_> = queries
                .iter()
                .flat_map(|packet| franken_dns::decode(packet).unwrap().questions)
                .collect();
            assert!(questions.iter().any(|question| question.qtype == TYPE_SRV));
            assert!(questions.iter().any(|question| question.qtype == TYPE_TXT));
            assert!(questions.iter().all(|question| question.unicast_response));
        }
    }

    #[test]
    fn active_discovery_uses_latest_receipts_during_replacement_grace() {
        let mut discovery = Discovery::default();
        discovery.receive(
            &build_response("Sonos-000E58A00001", &["bootseq=9"], 1400, [192, 0, 2, 10]),
            Duration::ZERO,
        );
        discovery.receive(
            &build_response(
                "Sonos-000E58A00001",
                &["bootseq=10"],
                1443,
                [192, 0, 2, 200],
            ),
            Duration::from_millis(500),
        );
        // Both versions are still live. Sorted complete snapshots would favor
        // the old address/port; the Sonos projection needs positive receipt order.
        let found = discovery.finish(Duration::from_millis(500));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].addr, Some(Ipv4Addr::new(192, 0, 2, 200)));
        assert_eq!(found[0].port, Some(1443));
        assert_eq!(found[0].boot_seq, Some(10));
    }
    #[test]
    fn dotted_instance_labels_keep_identity_and_readable_room_names() {
        let wire = build_response(
            "Desk.Office._sonos._tcp.local",
            &["vers=1"],
            1443,
            [192, 0, 2, 22],
        );
        let mut message = franken_dns::decode(&wire).unwrap();
        let literal_dot = franken_dns::Name::from_labels([
            b"Desk.Office".as_slice(),
            b"_sonos",
            b"_tcp",
            b"local",
        ])
        .unwrap();
        message.answers[0].data = franken_dns::RecordData::Ptr(literal_dot.clone());
        // The PTR has one dotted instance label; the SRV/TXT have two labels.
        // These distinct DNS identities must not resolve each other.
        let records = parse_message(&franken_dns::encode(&message).unwrap())
            .unwrap()
            .records;
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].instance, "Desk.Office");
        assert_eq!(adverts[0].port, None);
        assert_eq!(adverts[0].addr, None);

        message.additionals[0].name = literal_dot.clone();
        message.additionals[1].name = literal_dot;
        let response = parse_message(&franken_dns::encode(&message).unwrap()).unwrap();
        let mut records = response.records.clone();
        records.extend(response.records.clone());
        let adverts = sonos_adverts_from_records(&records);
        assert_eq!(adverts.len(), 1, "duplicates retain DNS identity");
        assert_eq!(adverts[0].instance, "Desk.Office");
        assert_eq!(adverts[0].port, Some(1443));
        assert_eq!(adverts[0].addr, Some(Ipv4Addr::new(192, 0, 2, 22)));
        let mut goodbye = response.records[0].clone();
        goodbye.ttl = 0;
        records.push(goodbye);
        assert!(sonos_adverts_from_records(&records).is_empty());
    }

    #[test]
    fn binary_labels_do_not_merge_through_replacement_characters() {
        let names = [
            vec![0x80],
            vec![0x81],
            "Küche.Wohn\\Raum".as_bytes().to_vec(),
        ];
        let message = franken_dns::Message {
            flags: 0x8400,
            answers: names
                .into_iter()
                .map(|label| franken_dns::Record {
                    name: franken_dns::Name::from_dotted(SONOS_SERVICE).unwrap(),
                    class: franken_dns::CLASS_IN,
                    cache_flush: false,
                    ttl: 120,
                    data: franken_dns::RecordData::Ptr(
                        franken_dns::Name::from_labels([
                            label,
                            b"_sonos".to_vec(),
                            b"_tcp".to_vec(),
                            b"local".to_vec(),
                        ])
                        .unwrap(),
                    ),
                })
                .collect(),
            ..franken_dns::Message::default()
        };
        let response = parse_message(&franken_dns::encode(&message).unwrap()).unwrap();
        let adverts = sonos_adverts(&response);
        assert_eq!(adverts.len(), 3);
        assert_eq!(adverts[0].instance, r"\128");
        assert_eq!(adverts[1].instance, r"\129");
        assert_eq!(adverts[2].instance, "Küche.Wohn\\Raum");
        let mut records = response.records;
        let mut goodbye = records[0].clone();
        goodbye.ttl = 0;
        records.push(goodbye);
        assert_eq!(sonos_adverts_from_records(&records), adverts[1..]);
    }

    #[test]
    fn a_service_suffix_starts_at_an_unescaped_label_separator() {
        assert_eq!(
            strip_service_domain(r"Room\._sonos._tcp.local"),
            r"Room\._sonos._tcp.local"
        );
        assert_eq!(strip_service_domain(r"Room\\._sonos._tcp.local"), r"Room\\");
    }
}
