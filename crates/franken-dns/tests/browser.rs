use franken_dns::{
    Browser, BrowserError as Error, BrowserLimits, Event, Message, Name, Record, RecordData,
    Service, decode, encode,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

fn name(text: &str) -> Name {
    text.parse().unwrap()
}
fn seconds(value: u64) -> Duration {
    Duration::from_secs(value)
}
#[track_caller]
fn no_events(events: &[Event]) {
    assert_eq!(events, &[] as &[Event]);
}

fn browser() -> Browser {
    Browser::new(name("_example._tcp.local"))
}
fn record(owner: &str, data: RecordData, ttl: u32, flush: bool) -> Record {
    Record {
        name: name(owner),
        class: 1,
        cache_flush: flush,
        ttl,
        data,
    }
}
fn ptr(instance: &str) -> Record {
    record(
        "_example._tcp.local",
        RecordData::Ptr(name(instance)),
        120,
        false,
    )
}
fn srv(instance: &str, host: &str, port: u16) -> Record {
    record(
        instance,
        RecordData::Srv {
            priority: 0,
            weight: 5,
            port,
            target: name(host),
        },
        120,
        true,
    )
}
fn a(host: &str, last: u8) -> Record {
    record(
        host,
        RecordData::A(Ipv4Addr::new(192, 0, 2, last)),
        120,
        true,
    )
}
fn complete(instance: &str, host: &str, last: u8) -> Vec<Record> {
    vec![ptr(instance), srv(instance, host, 1234), a(host, last)]
}
fn packet(records: Vec<Record>) -> Vec<u8> {
    encode(&Message {
        flags: 0x8400,
        answers: records,
        ..Message::default()
    })
    .unwrap()
}
fn snapshot(browser: &Browser) -> Vec<Service> {
    browser.services().cloned().collect()
}
fn ipv4(last: u8) -> IpAddr {
    Ipv4Addr::new(192, 0, 2, last).into()
}
fn ips(browser: &Browser) -> Vec<IpAddr> {
    browser.services().next().unwrap().endpoints[0]
        .addresses
        .clone()
}

#[test]
fn joins_out_of_order_packets_and_binary_txt_without_a_product_name() {
    let mut browser = browser();
    let instance = "Desk\\.One._example._tcp.local";
    let txt = vec![vec![], vec![b'k', b'=', 0, 255]];
    for record in [
        a("node.local", 1),
        srv(instance, "NODE.local", 1234),
        record(instance, RecordData::Txt(txt.clone()), 120, true),
    ] {
        no_events(
            &browser
                .ingest(9, &packet(vec![record]), seconds(0))
                .unwrap(),
        );
    }
    assert_eq!(browser.records(9).count(), 3);
    let events = browser
        .ingest(9, &packet(vec![ptr(instance)]), seconds(1))
        .unwrap();
    assert!(matches!(events.as_slice(), [Event::Added { at, service }]
        if *at == seconds(1) && service.scope == 9 && service.instance == name(instance)));
    assert_eq!(ips(&browser), vec![ipv4(1)]);
    assert_eq!(browser.services().next().unwrap().txt_records, vec![txt]);
    assert_eq!(browser.records(9).count(), 4);
    assert!(
        browser
            .records(9)
            .all(|record| record.class == 1 && !record.cache_flush)
    );
}

#[test]
fn complete_records_are_joined_from_every_response_section() {
    let mut browser = browser();
    let instance = "Lamp._example._tcp.local";
    let bytes = encode(&Message {
        flags: 0x8400,
        answers: vec![ptr(instance)],
        authorities: vec![srv(instance, "lamp.local", 42)],
        additionals: vec![a("lamp.local", 2)],
        ..Message::default()
    })
    .unwrap();
    assert!(matches!(
        browser.ingest(3, &bytes, seconds(0)).unwrap().as_slice(),
        [Event::Added { .. }]
    ));
    let service = browser.services().next().unwrap();
    assert_eq!(service.endpoints[0].port, 42);
    assert_eq!(service.txt_records, Vec::<Vec<Vec<u8>>>::new());
}

#[test]
fn equal_names_on_different_links_never_join_and_cancellation_forgets_one_link() {
    let mut browser = browser();
    let instance = "Shared._example._tcp.local";
    let v6a: Ipv6Addr = "fe80::1".parse().unwrap();
    let v6b: Ipv6Addr = "fe80::2".parse().unwrap();
    let aa = |ip| record("shared.local", RecordData::Aaaa(ip), 120, true);
    browser
        .ingest(
            1,
            &packet(vec![ptr(instance), srv(instance, "shared.local", 80)]),
            seconds(0),
        )
        .unwrap();
    browser
        .ingest(2, &packet(vec![aa(v6b)]), seconds(0))
        .unwrap();
    assert_eq!(browser.services().len(), 0);
    browser
        .ingest(1, &packet(vec![aa(v6a)]), seconds(1))
        .unwrap();
    browser
        .ingest(
            2,
            &packet(vec![ptr(instance), srv(instance, "shared.local", 81)]),
            seconds(1),
        )
        .unwrap();
    let services = snapshot(&browser);
    assert_eq!(services.len(), 2);
    assert_eq!(services[0].endpoints[0].addresses, vec![IpAddr::V6(v6a)]);
    assert_eq!(services[1].endpoints[0].addresses, vec![IpAddr::V6(v6b)]);
    assert!(
        matches!(browser.remove_scope(1).as_slice(), [Event::Removed { at, service }]
        if *at == seconds(1) && service.scope == 1)
    );
    assert_eq!(browser.records(1).count(), 0);
    assert_eq!(browser.services().next().unwrap().scope, 2);
    no_events(&browser.remove_scope(1));
    no_events(&browser.advance(seconds(2)).unwrap());
    no_events(
        &browser
            .ingest(1, &packet(vec![aa(v6a)]), seconds(2))
            .unwrap(),
    );
    assert_eq!(browser.services().len(), 1);
}

#[test]
fn duplicate_refresh_extends_ttl_without_repeating_added() {
    let mut browser = browser();
    let records = complete("Clock._example._tcp.local", "clock.local", 1)
        .into_iter()
        .map(|mut record| {
            record.ttl = 3;
            record
        })
        .collect();
    let bytes = packet(records);
    browser.ingest(0, &bytes, seconds(0)).unwrap();
    no_events(&browser.ingest(0, &bytes, seconds(2)).unwrap());
    assert_eq!(browser.next_expiry(), Some(seconds(5)));
    no_events(&browser.advance(seconds(3)).unwrap());
    assert!(browser.records(0).all(|record| record.ttl == 2));
    no_events(&browser.advance(Duration::from_millis(4500)).unwrap());
    assert!(browser.records(0).all(|record| record.ttl == 1));
    assert!(
        matches!(browser.advance(seconds(5)).unwrap().as_slice(), [Event::Removed { at, .. }] if *at == seconds(5))
    );
    assert_eq!(browser.next_expiry(), None);
    no_events(&browser.advance(seconds(6)).unwrap());
    assert!(
        matches!(browser.ingest(0, &bytes, seconds(6)).unwrap().as_slice(),
        [Event::Added { at, .. }] if *at == seconds(6))
    );
}

#[test]
fn optional_txt_addition_and_expiry_change_a_live_service() {
    let mut browser = browser();
    let instance = "Text._example._tcp.local";
    browser
        .ingest(0, &packet(complete(instance, "text.local", 1)), seconds(0))
        .unwrap();
    let txt = record(
        instance,
        RecordData::Txt(vec![b"key=value".to_vec()]),
        1,
        true,
    );
    assert!(matches!(
        browser
            .ingest(0, &packet(vec![txt]), seconds(1))
            .unwrap()
            .as_slice(),
        [Event::Changed { .. }]
    ));
    assert!(
        matches!(browser.advance(seconds(2)).unwrap().as_slice(), [Event::Changed { service, .. }] if service.txt_records.is_empty())
    );
    assert_eq!(browser.services().len(), 1);
}

#[test]
fn exact_goodbye_waits_one_second_and_can_be_rescued() {
    let mut browser = browser();
    let mut records = complete("Peer._example._tcp.local", "peer.local", 1);
    records.push(a("peer.local", 2));
    browser.ingest(0, &packet(records), seconds(0)).unwrap();
    let mut unknown = a("peer.local", 9);
    unknown.ttl = 0;
    no_events(
        &browser
            .ingest(0, &packet(vec![unknown]), seconds(2))
            .unwrap(),
    );
    assert_eq!(browser.next_expiry(), Some(seconds(120)));
    let mut goodbye = a("peer.local", 1);
    goodbye.ttl = 0;
    no_events(
        &browser
            .ingest(0, &packet(vec![goodbye.clone()]), seconds(3))
            .unwrap(),
    );
    assert_eq!(browser.next_expiry(), Some(seconds(4)));
    let mut rescue = a("peer.local", 1);
    rescue.cache_flush = false;
    no_events(
        &browser
            .ingest(0, &packet(vec![rescue]), Duration::from_millis(3500))
            .unwrap(),
    );
    no_events(&browser.advance(seconds(4)).unwrap());
    assert_eq!(ips(&browser), vec![ipv4(1), ipv4(2)]);
    browser
        .ingest(0, &packet(vec![goodbye]), seconds(5))
        .unwrap();
    assert!(matches!(
        browser.advance(seconds(6)).unwrap().as_slice(),
        [Event::Changed { .. }]
    ));
    assert_eq!(ips(&browser), vec![ipv4(2)]);
}

#[test]
fn ptr_goodbye_removes_only_the_named_instance_and_unknown_goodbyes_take_no_space() {
    let mut browser = browser();
    let (first, second) = ("A._example._tcp.local", "B._example._tcp.local");
    let mut goodbye = ptr(first);
    goodbye.ttl = 0;
    no_events(
        &browser
            .ingest(123, &packet(vec![goodbye.clone()]), seconds(0))
            .unwrap(),
    );
    assert_eq!(browser.records(123).count(), 0);
    let mut records = complete(first, "shared.local", 1);
    records.extend([ptr(second), srv(second, "shared.local", 80)]);
    browser.ingest(0, &packet(records), seconds(0)).unwrap();
    no_events(
        &browser
            .ingest(0, &packet(vec![goodbye]), seconds(1))
            .unwrap(),
    );
    assert!(
        matches!(browser.advance(seconds(2)).unwrap().as_slice(), [Event::Removed { service, .. }] if service.instance == name(first))
    );
    assert_eq!(browser.services().next().unwrap().instance, name(second));
    assert_eq!(browser.records(0).count(), 4);
}

#[test]
fn cache_flush_replaces_the_old_rrset_after_grace_and_preserves_every_packet_member() {
    let mut forward = browser();
    let mut reverse = browser();
    let first = packet(complete("Host._example._tcp.local", "host.local", 1));
    for browser in [&mut forward, &mut reverse] {
        browser.ingest(0, &first, seconds(0)).unwrap();
    }
    let records = vec![a("host.local", 2), a("host.local", 3)];
    let mut reversed = records.clone();
    reversed.reverse();
    let changes = forward
        .ingest(0, &packet(records.clone()), seconds(2))
        .unwrap();
    assert_eq!(
        changes,
        reverse.ingest(0, &packet(reversed), seconds(2)).unwrap()
    );
    assert!(matches!(changes.as_slice(), [Event::Changed { .. }]));
    assert_eq!(ips(&forward), vec![ipv4(1), ipv4(2), ipv4(3)]);
    assert_eq!(forward.next_expiry(), Some(seconds(3)));
    no_events(
        &forward
            .ingest(0, &packet(records), Duration::from_millis(2500))
            .unwrap(),
    );
    // The whole burst gets one second for a bridged peer to rescue an old
    // member, measured from the latest packet (RFC 6762 section 10.2).
    assert_eq!(forward.next_expiry(), Some(Duration::from_millis(3500)));
    no_events(&forward.advance(seconds(3)).unwrap());
    assert!(matches!(
        forward
            .advance(Duration::from_millis(3500))
            .unwrap()
            .as_slice(),
        [Event::Changed { .. }]
    ));
    reverse.advance(Duration::from_millis(3500)).unwrap();
    assert_eq!(snapshot(&forward), snapshot(&reverse));
    assert_eq!(ips(&forward), vec![ipv4(2), ipv4(3)]);
    no_events(&forward.advance(seconds(4)).unwrap());
}

#[test]
fn cache_flush_allows_rescue_for_one_second_after_the_last_burst_packet() {
    for old_ttl in [3, 120] {
        let mut browser = browser();
        let mut records = complete("Rescue._example._tcp.local", "rescue.local", 1);
        records[2].ttl = old_ttl;
        browser.ingest(0, &packet(records), seconds(0)).unwrap();
        browser
            .ingest(0, &packet(vec![a("rescue.local", 2)]), seconds(2))
            .unwrap();
        browser
            .ingest(
                0,
                &packet(vec![a("rescue.local", 3)]),
                Duration::from_millis(2500),
            )
            .unwrap();
        assert_eq!(browser.next_expiry(), Some(Duration::from_millis(3500)));
        no_events(&browser.advance(seconds(3)).unwrap());
        assert_eq!(ips(&browser), vec![ipv4(1), ipv4(2), ipv4(3)]);

        let mut rescue = a("rescue.local", 1);
        rescue.cache_flush = false;
        no_events(
            &browser
                .ingest(0, &packet(vec![rescue]), Duration::from_millis(3250))
                .unwrap(),
        );
        no_events(&browser.advance(Duration::from_millis(3500)).unwrap());
        assert_eq!(ips(&browser), vec![ipv4(1), ipv4(2), ipv4(3)]);
        assert_eq!(browser.records(0).count(), 5);
    }
}

#[test]
fn cache_flush_protects_recent_bursts_including_the_exact_one_second_boundary() {
    for delay in [Duration::from_millis(500), seconds(1)] {
        let mut browser = browser();
        browser
            .ingest(
                0,
                &packet(complete("Burst._example._tcp.local", "burst.local", 1)),
                seconds(0),
            )
            .unwrap();
        browser
            .ingest(0, &packet(vec![a("burst.local", 2)]), delay)
            .unwrap();
        assert_eq!(browser.next_expiry(), Some(seconds(120)));
        no_events(&browser.advance(seconds(2)).unwrap());
        assert_eq!(ips(&browser), vec![ipv4(1), ipv4(2)]);
        no_events(
            &browser
                .ingest(0, &packet(vec![a("burst.local", 2)]), seconds(2))
                .unwrap(),
        );
        assert_eq!(browser.next_expiry(), Some(seconds(3)));
        browser.advance(seconds(3)).unwrap();
        assert_eq!(ips(&browser), vec![ipv4(2)]);
    }
}

#[test]
fn srv_replacement_exposes_both_endpoints_only_during_grace() {
    let mut browser = browser();
    let instance = "Ports._example._tcp.local";
    browser
        .ingest(0, &packet(complete(instance, "ports.local", 1)), seconds(0))
        .unwrap();
    let event = browser
        .ingest(
            0,
            &packet(vec![srv(instance, "ports.local", 4321)]),
            seconds(2),
        )
        .unwrap();
    assert!(
        matches!(event.as_slice(), [Event::Changed { service, .. }] if service.endpoints.len() == 2)
    );
    let event = browser.advance(seconds(3)).unwrap();
    assert!(matches!(event.as_slice(), [Event::Changed { service, .. }]
        if service.endpoints.len() == 1 && service.endpoints[0].port == 4321));
}

#[test]
fn packet_order_and_conflicting_duplicate_ttls_have_deterministic_results() {
    let mut records = complete("B._example._tcp.local", "shared.local", 1);
    records.extend([
        ptr("A._example._tcp.local"),
        srv("A._example._tcp.local", "shared.local", 12),
    ]);
    let mut short = a("shared.local", 1);
    short.ttl = 3;
    let mut goodbye = short.clone();
    goodbye.ttl = 0;
    records.extend([short, goodbye]);
    let mut forward = browser();
    let events = forward
        .ingest(5, &packet(records.clone()), seconds(0))
        .unwrap();
    records.reverse();
    let mut reverse = browser();
    assert_eq!(
        events,
        reverse.ingest(5, &packet(records), seconds(0)).unwrap()
    );
    assert_eq!(snapshot(&forward), snapshot(&reverse));
    assert_eq!(forward.next_expiry(), Some(seconds(3)));
    assert!(
        matches!(events.as_slice(), [Event::Added { service: first, .. }, Event::Added { service: second, .. }]
        if first.instance == name("A._example._tcp.local") && second.instance == name("B._example._tcp.local"))
    );
}

#[test]
fn malformed_packets_and_backwards_time_leave_cache_and_clock_unchanged() {
    let mut browser = browser();
    let records = complete("Atomic._example._tcp.local", "atomic.local", 1)
        .into_iter()
        .map(|mut record| {
            record.ttl = 2;
            record
        })
        .collect();
    let bytes = packet(records);
    browser.ingest(0, &bytes, seconds(0)).unwrap();
    let before = snapshot(&browser);
    assert!(matches!(
        browser.ingest(0, &bytes[..bytes.len() - 1], seconds(10)),
        Err(Error::Wire(_))
    ));
    assert_eq!(snapshot(&browser), before);
    assert_eq!(browser.next_expiry(), Some(seconds(2)));
    no_events(&browser.advance(seconds(1)).unwrap());
    assert_eq!(
        browser.ingest(0, &bytes, seconds(0)),
        Err(Error::TimeWentBackwards)
    );
    assert_eq!(browser.advance(seconds(0)), Err(Error::TimeWentBackwards));
    assert_eq!(snapshot(&browser), before);
    assert!(matches!(
        browser.advance(seconds(2)).unwrap().as_slice(),
        [Event::Removed { .. }]
    ));
}

#[test]
fn record_and_scope_limits_reject_whole_packets_then_reclaim_expired_capacity() {
    let mut browser = Browser::with_limits(
        name("_example._tcp.local"),
        BrowserLimits {
            max_scopes: 1,
            max_records: 3,
            ..BrowserLimits::default()
        },
    )
    .unwrap();
    let bytes = packet(complete("Bound._example._tcp.local", "bound.local", 1));
    browser.ingest(1, &bytes, seconds(0)).unwrap();
    let before = snapshot(&browser);
    let extra = packet(vec![
        a("bound.local", 2),
        record(
            "Bound._example._tcp.local",
            RecordData::Txt(vec![b"x".to_vec()]),
            120,
            true,
        ),
    ]);
    assert_eq!(
        browser.ingest(1, &extra, seconds(2)),
        Err(Error::Limit("browser record limit"))
    );
    assert_eq!(
        browser.ingest(2, &bytes, seconds(2)),
        Err(Error::Limit("browser scope limit"))
    );
    assert_eq!(snapshot(&browser), before);
    assert_eq!(browser.records(1).count(), 3);
    assert_eq!(browser.records(2).count(), 0);
    assert_eq!(browser.next_expiry(), Some(seconds(120)));
    no_events(&browser.advance(seconds(1)).unwrap());
    let events = browser.ingest(2, &bytes, seconds(120)).unwrap();
    assert!(
        matches!(events.as_slice(), [Event::Removed { service: old, .. }, Event::Added { service: new, .. }]
        if old.scope == 1 && new.scope == 2)
    );
}

#[test]
fn retained_bytes_and_resolved_address_fanout_are_both_bounded() {
    let limits = BrowserLimits {
        max_bytes: 60,
        ..BrowserLimits::default()
    };
    let mut small = Browser::with_limits(name("_example._tcp.local"), limits).unwrap();
    small
        .ingest(0, &packet(vec![a("h.local", 1)]), seconds(0))
        .unwrap();
    let huge = record("h.local", RecordData::Txt(vec![vec![b'x'; 100]]), 120, true);
    assert_eq!(
        small.ingest(0, &packet(vec![huge]), seconds(5)),
        Err(Error::Limit("browser byte limit"))
    );
    assert_eq!(small.records(0).count(), 1);
    no_events(&small.advance(seconds(1)).unwrap());

    let mut records: Vec<_> = (1..=20).map(|last| a("h.local", last)).collect();
    for letter in ["A", "B", "C"] {
        let instance = format!("{letter}._example._tcp.local");
        records.extend([ptr(&instance), srv(&instance, "h.local", 80)]);
    }
    let limits = BrowserLimits {
        max_bytes: 950,
        ..BrowserLimits::default()
    };
    let mut fanout = Browser::with_limits(name("_example._tcp.local"), limits).unwrap();
    assert_eq!(
        fanout.ingest(0, &packet(records), seconds(5)),
        Err(Error::Limit("browser snapshot byte limit"))
    );
    assert_eq!(fanout.records(0).count(), 0);
    no_events(&fanout.advance(seconds(0)).unwrap());
}

#[test]
fn queries_errors_truncated_responses_and_non_in_records_cannot_announce_services() {
    let mut browser = browser();
    let records = complete("Ignore._example._tcp.local", "ignore.local", 1);
    for flags in [0, 0x8003, 0x8800, 0x8200] {
        let bytes = encode(&Message {
            flags,
            answers: records.clone(),
            ..Message::default()
        })
        .unwrap();
        no_events(&browser.ingest(0, &bytes, seconds(0)).unwrap());
    }
    let mut other_class = records.clone();
    for record in &mut other_class {
        record.class = 3;
    }
    other_class.push(record(
        "ignore.local",
        RecordData::Other {
            rr_type: 65000,
            data: vec![0, 255],
        },
        120,
        true,
    ));
    browser.ingest(0, &packet(other_class), seconds(0)).unwrap();
    assert_eq!(browser.records(0).count(), 0);
    assert_eq!(browser.services().len(), 0);
    assert!(matches!(
        browser
            .ingest(0, &packet(records), seconds(1))
            .unwrap()
            .as_slice(),
        [Event::Added { .. }]
    ));
}

#[test]
fn caller_generated_query_keeps_service_and_response_mode_explicit() {
    let browser = Browser::new(name("_arbitrary._udp.local"));
    for unicast in [false, true] {
        let message = decode(&browser.query(unicast).unwrap()).unwrap();
        assert!(!message.is_response());
        assert_eq!(message.questions.len(), 1);
        assert_eq!(message.questions[0].name, name("_arbitrary._udp.local"));
        assert_eq!(message.questions[0].qtype, 12);
        assert_eq!(message.questions[0].qclass, 1);
        assert_eq!(message.questions[0].unicast_response, unicast);
        assert_eq!(message.records().count(), 0);
    }
}

#[test]
fn overflowing_expiry_and_invalid_limits_are_rejected_without_advancing_time() {
    let mut browser = browser();
    let bytes = packet(complete("Time._example._tcp.local", "time.local", 1));
    assert_eq!(
        browser.ingest(0, &bytes, Duration::MAX),
        Err(Error::Limit("browser expiry overflow"))
    );
    assert_eq!(browser.records(0).count(), 0);
    no_events(&browser.advance(Duration::ZERO).unwrap());
    for limits in [
        BrowserLimits {
            max_scopes: 0,
            ..BrowserLimits::default()
        },
        BrowserLimits {
            max_records: usize::MAX,
            ..BrowserLimits::default()
        },
        BrowserLimits {
            max_bytes: usize::MAX,
            ..BrowserLimits::default()
        },
    ] {
        assert!(matches!(
            Browser::with_limits(name("_example._tcp.local"), limits),
            Err(Error::Limit(_))
        ));
    }
}

#[test]
fn srv_root_target_is_unavailable_even_if_an_address_for_root_is_supplied() {
    let mut browser = browser();
    let records = complete("Absent._example._tcp.local", ".", 1);
    no_events(&browser.ingest(0, &packet(records), seconds(0)).unwrap());
    assert_eq!(browser.records(0).count(), 3);
    assert_eq!(browser.services().len(), 0);
}

#[test]
fn record_receipts_follow_packets_at_equal_times_while_service_snapshots_stay_sorted() {
    let mut browser = browser();
    let instance = "Order._example._tcp.local";
    let old_txt = vec![b"bootseq=9".to_vec()];
    let new_txt = vec![b"bootseq=10".to_vec()];
    let mut initial = complete(instance, "order.local", 200);
    initial.push(record(
        instance,
        RecordData::Txt(old_txt.clone()),
        120,
        true,
    ));
    browser.ingest(0, &packet(initial), seconds(0)).unwrap();
    browser
        .ingest(
            0,
            &packet(vec![
                a("order.local", 10),
                record(instance, RecordData::Txt(new_txt.clone()), 120, true),
            ]),
            seconds(0),
        )
        .unwrap();
    let addresses = |browser: &Browser| {
        browser
            .records(0)
            .filter_map(|record| match record.data {
                RecordData::A(ip) => Some(IpAddr::from(ip)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let texts = |browser: &Browser| {
        browser
            .records(0)
            .filter_map(|record| match record.data {
                RecordData::Txt(fields) => Some(fields),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(addresses(&browser), vec![ipv4(200), ipv4(10)]);
    assert_eq!(texts(&browser), vec![old_txt.clone(), new_txt.clone()]);
    assert_eq!(ips(&browser), vec![ipv4(10), ipv4(200)]);
    let before = snapshot(&browser);
    assert_eq!(
        before[0].txt_records,
        vec![new_txt.clone(), old_txt.clone()]
    );
    no_events(
        &browser
            .ingest(
                0,
                &packet(vec![
                    a("order.local", 200),
                    record(instance, RecordData::Txt(old_txt.clone()), 120, true),
                ]),
                seconds(0),
            )
            .unwrap(),
    );
    assert_eq!(addresses(&browser), vec![ipv4(10), ipv4(200)]);
    assert_eq!(texts(&browser), vec![new_txt, old_txt]);
    assert_eq!(snapshot(&browser), before);
}

#[test]
fn receipt_order_within_a_packet_uses_the_last_positive_duplicate_not_goodbyes() {
    let mut browser = browser();
    let old = record(
        "order.local",
        RecordData::Txt(vec![b"bootseq=9".to_vec()]),
        120,
        true,
    );
    let new = record(
        "order.local",
        RecordData::Txt(vec![b"bootseq=10".to_vec()]),
        120,
        true,
    );
    let mut goodbye = old.clone();
    goodbye.ttl = 0;
    no_events(
        &browser
            .ingest(
                0,
                &packet(vec![
                    a("order.local", 200),
                    a("order.local", 10),
                    old.clone(),
                    new.clone(),
                    a("order.local", 200),
                    goodbye,
                ]),
                seconds(0),
            )
            .unwrap(),
    );
    let expected = vec![
        a("order.local", 10).data,
        old.data,
        new.data,
        a("order.local", 200).data,
    ];
    assert_eq!(
        browser
            .records(0)
            .map(|record| record.data)
            .collect::<Vec<_>>(),
        expected
    );
    let mut goodbye = a("order.local", 10);
    goodbye.ttl = 0;
    no_events(
        &browser
            .ingest(0, &packet(vec![goodbye]), seconds(0))
            .unwrap(),
    );
    assert_eq!(
        browser
            .records(0)
            .map(|record| record.data)
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn rejected_packet_does_not_refresh_the_receipt_order_or_accepted_time() {
    let mut browser = Browser::with_limits(
        name("_example._tcp.local"),
        BrowserLimits {
            max_records: 2,
            ..BrowserLimits::default()
        },
    )
    .unwrap();
    browser
        .ingest(
            0,
            &packet(vec![a("order.local", 200), a("order.local", 10)]),
            seconds(0),
        )
        .unwrap();
    let before = browser.records(0).collect::<Vec<_>>();
    assert_eq!(
        browser.ingest(
            0,
            &packet(vec![a("order.local", 200), a("order.local", 20)]),
            seconds(1)
        ),
        Err(Error::Limit("browser record limit"))
    );
    assert_eq!(browser.records(0).collect::<Vec<_>>(), before);
    no_events(
        &browser
            .ingest(
                0,
                &packet(vec![a("order.local", 200)]),
                Duration::from_millis(500),
            )
            .unwrap(),
    );
    assert_eq!(
        browser
            .records(0)
            .map(|record| record.data)
            .collect::<Vec<_>>(),
        vec![a("order.local", 10).data, a("order.local", 200).data]
    );
}
