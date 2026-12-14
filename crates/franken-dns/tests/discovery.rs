use franken_dns::{
    BrowserError, BrowserLimits, CLASS_IN, Discovery, DiscoveryUpdate, Event, MAX_MESSAGE_SIZE,
    MAX_QUESTIONS, Message, Name, Question, Record, RecordData, Service, TYPE_A, TYPE_AAAA,
    TYPE_PTR, TYPE_SRV, TYPE_TXT, decode, encode,
};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const SERVICE: &str = "_sample._tcp.local";
const INSTANCE: &str = "Desk\\.One._sample._tcp.local";
const HOST: &str = "desk.local";
const LINK: u64 = 7;

fn name(text: &str) -> Name {
    text.parse().unwrap()
}

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn record(owner: &str, data: RecordData, ttl: u32) -> Record {
    Record {
        name: name(owner),
        class: CLASS_IN,
        cache_flush: false,
        ttl,
        data,
    }
}

fn ptr(ttl: u32) -> Record {
    record(SERVICE, RecordData::Ptr(name(INSTANCE)), ttl)
}

fn srv(ttl: u32) -> Record {
    record(
        INSTANCE,
        RecordData::Srv {
            priority: 2,
            weight: 5,
            port: 7000,
            target: name(HOST),
        },
        ttl,
    )
}

fn txt(ttl: u32) -> Record {
    record(INSTANCE, RecordData::Txt(vec![b"key=value".to_vec()]), ttl)
}

fn address(ttl: u32) -> Record {
    record(HOST, RecordData::A(Ipv4Addr::new(192, 0, 2, 10)), ttl)
}

fn address_v6(ttl: u32) -> Record {
    record(HOST, RecordData::Aaaa("2001:db8::10".parse().unwrap()), ttl)
}

fn complete(ttl: u32) -> Vec<Record> {
    vec![ptr(ttl), srv(ttl), txt(ttl), address(ttl), address_v6(ttl)]
}

fn packet(records: Vec<Record>) -> Vec<u8> {
    encode(&Message {
        flags: 0x8400,
        answers: records,
        ..Message::default()
    })
    .unwrap()
}

fn discovery() -> Discovery {
    let mut discovery = Discovery::new(name(SERVICE));
    discovery.add_scope(LINK, Duration::ZERO).unwrap();
    discovery
}

fn ingest(discovery: &mut Discovery, milliseconds: u64, records: Vec<Record>) -> DiscoveryUpdate {
    discovery
        .ingest(LINK, &packet(records), at(milliseconds))
        .unwrap()
}

fn questions(update: &DiscoveryUpdate) -> Vec<(u64, Question)> {
    update
        .queries
        .iter()
        .flat_map(|query| {
            let message = decode(&query.bytes).expect("outbound DNS packet");
            assert_eq!((message.id, message.flags), (0, 0));
            assert_eq!(message.records().count(), 0);
            message
                .questions
                .into_iter()
                .map(move |question| (query.scope, question))
        })
        .collect()
}

fn question_keys(update: &DiscoveryUpdate) -> BTreeSet<(u64, Name, u16)> {
    questions(update)
        .into_iter()
        .map(|(scope, question)| (scope, question.name, question.qtype))
        .collect()
}

fn services(discovery: &Discovery) -> Vec<Service> {
    discovery.services().cloned().collect()
}

#[test]
fn initial_queries_and_retries_keep_each_scope_and_response_mode_explicit() {
    let mut discovery = Discovery::new(name(SERVICE));
    assert_eq!(discovery.next_deadline(), None);
    for scope in [LINK, 99] {
        let update = discovery.add_scope(scope, Duration::ZERO).unwrap();
        assert!(update.events.is_empty());
        assert_eq!(update.queries.len(), 1);
        let decoded = questions(&update);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].0, scope);
        assert_eq!(decoded[0].1.name, name(SERVICE));
        assert_eq!(decoded[0].1.qtype, TYPE_PTR);
        assert_eq!(decoded[0].1.qclass, CLASS_IN);
        assert!(decoded[0].1.unicast_response);
    }
    assert_eq!(discovery.next_deadline(), Some(at(1000)));
    assert!(discovery.add_scope(LINK, at(0)).unwrap().queries.is_empty());
    assert!(discovery.poll(at(999)).unwrap().queries.is_empty());
    for (now, next) in [(1000, 3000), (3000, 7000)] {
        let update = discovery.poll(at(now)).unwrap();
        assert_eq!(
            question_keys(&update),
            BTreeSet::from([
                (LINK, name(SERVICE), TYPE_PTR),
                (99, name(SERVICE), TYPE_PTR)
            ])
        );
        assert!(
            questions(&update)
                .iter()
                .all(|(_, question)| !question.unicast_response)
        );
        assert_eq!(discovery.next_deadline(), Some(at(next)));
    }
}

#[test]
fn ptr_only_discovery_requests_details_until_a_complete_service_exists() {
    let mut discovery = discovery();
    let partial = ingest(&mut discovery, 0, vec![ptr(120)]);
    assert!(partial.events.is_empty());
    assert_eq!(discovery.services().len(), 0);
    assert_eq!(discovery.records(LINK).count(), 1);
    assert_eq!(
        question_keys(&partial),
        BTreeSet::from([
            (LINK, name(INSTANCE), TYPE_SRV),
            (LINK, name(INSTANCE), TYPE_TXT)
        ])
    );
    assert!(
        questions(&partial)
            .iter()
            .all(|(_, question)| question.unicast_response)
    );

    let endpoint = ingest(&mut discovery, 0, vec![srv(120)]);
    assert!(endpoint.events.is_empty());
    assert_eq!(
        question_keys(&endpoint),
        BTreeSet::from([(LINK, name(HOST), TYPE_A), (LINK, name(HOST), TYPE_AAAA)])
    );
    let binary_txt = vec![Vec::new(), vec![b'k', b'=', 0, 255]];
    let resolved = ingest(
        &mut discovery,
        0,
        vec![
            record(INSTANCE, RecordData::Txt(binary_txt.clone()), 120),
            address(120),
        ],
    );
    assert!(
        matches!(&resolved.events[..], [Event::Added { at, service }]
        if *at == Duration::ZERO && service.scope == LINK)
    );
    assert!(resolved.queries.is_empty());
    let service = discovery.services().next().unwrap();
    assert_eq!(service.instance.labels()[0], b"Desk.One");
    assert_eq!(service.txt_records, vec![binary_txt]);
    assert_eq!(service.endpoints[0].port, 7000);
    assert_eq!(service.endpoints[0].priority, 2);
    assert_eq!(service.endpoints[0].weight, 5);

    let ipv6 = ingest(&mut discovery, 10, vec![address_v6(120)]);
    assert!(matches!(&ipv6.events[..], [Event::Changed { service, .. }]
        if service.endpoints[0].addresses.len() == 2));
    assert_eq!(
        discovery.services().next().unwrap().endpoints[0].addresses,
        vec![
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            IpAddr::V6("2001:db8::10".parse::<Ipv6Addr>().unwrap()),
        ]
    );
}

#[test]
fn detail_queries_and_equal_names_remain_on_their_original_link() {
    let mut discovery = discovery();
    discovery.add_scope(99, at(0)).unwrap();
    let first = ingest(&mut discovery, 0, vec![ptr(120), srv(120)]);
    assert!(questions(&first).iter().all(|(scope, _)| *scope == LINK));
    let unrelated = discovery
        .ingest(99, &packet(vec![address(120)]), at(0))
        .unwrap();
    assert!(unrelated.events.is_empty());
    assert!(unrelated.queries.is_empty());
    assert_eq!(discovery.services().len(), 0);
    assert_eq!(discovery.records(99).count(), 1);

    let resolved = ingest(&mut discovery, 0, vec![address(120)]);
    assert!(
        matches!(&resolved.events[..], [Event::Added { service, .. }]
        if service.scope == LINK)
    );
    assert_eq!(discovery.services().len(), 1);
    let retry = discovery.poll(at(1000)).unwrap();
    assert!(questions(&retry).iter().all(|(scope, question)|
        *scope == LINK || (*scope == 99 && question.qtype == TYPE_PTR)));
}

#[test]
fn expiry_restarts_missing_questions_and_goodbye_prunes_dependent_questions() {
    let mut discovery = discovery();
    let mut records = complete(120);
    records
        .iter_mut()
        .find(|record| record.rr_type() == TYPE_SRV)
        .unwrap()
        .ttl = 2;
    ingest(&mut discovery, 0, records);
    discovery.poll(at(1000)).unwrap();

    let expired = discovery.poll(at(2000)).unwrap();
    assert!(matches!(&expired.events[..], [Event::Removed { .. }]));
    assert_eq!(
        question_keys(&expired),
        BTreeSet::from([(LINK, name(INSTANCE), TYPE_SRV)])
    );
    assert!(questions(&expired)[0].1.unicast_response);
    let restored = ingest(&mut discovery, 2100, vec![srv(120)]);
    assert!(matches!(&restored.events[..], [Event::Added { .. }]));

    let goodbye = ingest(&mut discovery, 2200, vec![ptr(0)]);
    assert!(goodbye.events.is_empty());
    let withdrawn = discovery.poll(at(3200)).unwrap();
    assert!(matches!(&withdrawn.events[..], [Event::Removed { .. }]));
    assert_eq!(
        question_keys(&withdrawn),
        BTreeSet::from([(LINK, name(SERVICE), TYPE_PTR)])
    );
    assert!(questions(&withdrawn)[0].1.unicast_response);
    assert_eq!(discovery.services().len(), 0);
}

#[test]
fn early_browse_retries_do_not_delay_eighty_percent_refresh_or_five_percent_retries() {
    let mut discovery = discovery();
    let complete = ingest(&mut discovery, 0, complete(100));
    assert!(complete.queries.is_empty());
    discovery.poll(at(1000)).unwrap();
    discovery.poll(at(3000)).unwrap();
    let early = discovery.poll(at(79_999)).unwrap();
    assert_eq!(
        question_keys(&early),
        BTreeSet::from([(LINK, name(SERVICE), TYPE_PTR)])
    );
    assert_eq!(discovery.next_deadline(), Some(at(80_000)));

    let all = BTreeSet::from([
        (LINK, name(SERVICE), TYPE_PTR),
        (LINK, name(INSTANCE), TYPE_SRV),
        (LINK, name(INSTANCE), TYPE_TXT),
        (LINK, name(HOST), TYPE_A),
        (LINK, name(HOST), TYPE_AAAA),
    ]);
    let refresh = discovery.poll(at(80_000)).unwrap();
    assert!(refresh.events.is_empty());
    assert_eq!(question_keys(&refresh), all);
    assert_eq!(discovery.next_deadline(), Some(at(85_000)));
    assert!(discovery.poll(at(84_999)).unwrap().queries.is_empty());
    let again = discovery.poll(at(85_000)).unwrap();
    assert!(again.events.is_empty());
    assert_eq!(question_keys(&again), all);
}

#[test]
fn positive_refresh_resets_record_deadlines_without_reannouncing_the_service() {
    let mut discovery = discovery();
    let bytes = packet(complete(100));
    discovery.ingest(LINK, &bytes, at(0)).unwrap();
    let duplicate = discovery.ingest(LINK, &bytes, at(50_000)).unwrap();
    assert!(duplicate.events.is_empty());
    discovery.poll(at(79_999)).unwrap();
    assert!(discovery.poll(at(80_000)).unwrap().queries.is_empty());
    let refresh = discovery.poll(at(130_000)).unwrap();
    assert!(refresh.events.is_empty());
    assert_eq!(question_keys(&refresh).len(), 5);
    assert_eq!(discovery.services().len(), 1);
}

#[test]
fn retiring_an_empty_scope_reclaims_its_limit_and_cancels_its_timers() {
    let mut discovery = Discovery::with_limits(
        name(SERVICE),
        BrowserLimits {
            max_scopes: 1,
            ..BrowserLimits::default()
        },
    )
    .unwrap();
    discovery.add_scope(LINK, at(0)).unwrap();
    assert!(matches!(
        discovery.add_scope(99, at(1000)),
        Err(BrowserError::Limit(_))
    ));
    assert_eq!(discovery.next_deadline(), Some(at(1000)));
    let removed = discovery.remove_scope(LINK);
    assert!(removed.events.is_empty());
    assert!(removed.queries.is_empty());
    assert_eq!(discovery.next_deadline(), None);
    let replacement = discovery.add_scope(99, at(0)).unwrap();
    assert_eq!(
        question_keys(&replacement),
        BTreeSet::from([(99, name(SERVICE), TYPE_PTR)])
    );
    assert!(questions(&replacement)[0].1.unicast_response);
    discovery.remove_scope(99);
    assert!(discovery.remove_scope(99).events.is_empty());
    assert!(discovery.poll(at(10_000)).unwrap().queries.is_empty());
    assert_eq!(discovery.next_deadline(), None);
    assert!(matches!(
        discovery.ingest(99, &packet(complete(120)), at(10_000)),
        Err(BrowserError::UnknownScope(99))
    ));
}

#[test]
fn malformed_unknown_scope_and_backwards_calls_do_not_change_cache_or_query_timing() {
    let mut discovery = discovery();
    ingest(&mut discovery, 1000, complete(100));
    let before = services(&discovery);
    let before_records: Vec<_> = discovery.records(LINK).collect();
    let deadline = discovery.next_deadline();

    assert!(matches!(
        discovery.ingest(LINK, &[0], at(200_000)),
        Err(BrowserError::Wire(_))
    ));
    assert!(matches!(
        discovery.ingest(99, &packet(complete(100)), at(200_000)),
        Err(BrowserError::UnknownScope(99))
    ));
    assert!(matches!(
        discovery.poll(at(0)),
        Err(BrowserError::TimeWentBackwards)
    ));
    assert_eq!(services(&discovery), before);
    assert_eq!(discovery.records(LINK).collect::<Vec<_>>(), before_records);
    assert_eq!(discovery.next_deadline(), deadline);
    assert!(discovery.poll(at(1001)).unwrap().queries.is_empty());
}

#[test]
fn over_limit_packets_do_not_advance_the_active_scheduler() {
    let mut discovery = Discovery::with_limits(
        name(SERVICE),
        BrowserLimits {
            max_records: 5,
            ..BrowserLimits::default()
        },
    )
    .unwrap();
    discovery.add_scope(LINK, at(0)).unwrap();
    ingest(&mut discovery, 1000, complete(100));
    let deadline = discovery.next_deadline();
    let before = services(&discovery);
    let excess = record(
        "other.local",
        RecordData::A(Ipv4Addr::new(192, 0, 2, 99)),
        120,
    );
    assert!(matches!(
        discovery.ingest(LINK, &packet(vec![excess]), at(2000)),
        Err(BrowserError::Limit(_))
    ));
    assert_eq!(services(&discovery), before);
    assert_eq!(discovery.next_deadline(), deadline);
    assert!(discovery.poll(at(1001)).unwrap().queries.is_empty());
}

#[test]
fn many_partial_instances_emit_bounded_deterministic_question_batches() {
    let records: Vec<_> = (0..300)
        .map(|index| {
            let label = format!("Device-{index:03}-{}", "a".repeat(48));
            record(
                SERVICE,
                RecordData::Ptr(name(&format!("{label}.{SERVICE}"))),
                120,
            )
        })
        .collect();
    let bytes = packet(records);
    let mut first = discovery();
    let mut second = discovery();
    let update = first.ingest(LINK, &bytes, at(0)).unwrap();
    let repeated = second.ingest(LINK, &bytes, at(0)).unwrap();
    assert!(update.events.is_empty());
    assert_eq!(questions(&update).len(), 600);
    assert_eq!(question_keys(&update).len(), 600);
    assert!(update.queries.len() >= 3);
    for query in &update.queries {
        assert_eq!(query.scope, LINK);
        assert!(query.bytes.len() <= MAX_MESSAGE_SIZE);
        let message = decode(&query.bytes).unwrap();
        assert!(message.questions.len() <= MAX_QUESTIONS);
        assert!(
            message
                .questions
                .iter()
                .all(|question| matches!(question.qtype, TYPE_SRV | TYPE_TXT)
                    && question.unicast_response)
        );
    }
    let packets = |update: DiscoveryUpdate| {
        update
            .queries
            .into_iter()
            .map(|query| (query.scope, query.bytes))
            .collect::<Vec<_>>()
    };
    assert_eq!(packets(update), packets(repeated));
}

#[test]
fn browse_ptr_flush_does_not_withdraw_other_instances() {
    let mut discovery = discovery();
    ingest(&mut discovery, 0, complete(120));
    let second_instance = "Lamp._sample._tcp.local";
    let second_host = "lamp.local";
    let mut second_ptr = record(SERVICE, RecordData::Ptr(name(second_instance)), 120);
    second_ptr.cache_flush = true;
    let second = vec![
        second_ptr,
        record(
            second_instance,
            RecordData::Srv {
                priority: 0,
                weight: 0,
                port: 7001,
                target: name(second_host),
            },
            120,
        ),
        record(
            second_host,
            RecordData::A(Ipv4Addr::new(192, 0, 2, 11)),
            120,
        ),
    ];
    let added = ingest(&mut discovery, 3000, second);
    assert!(matches!(&added.events[..], [Event::Added { service, .. }]
        if service.instance == name(second_instance)));
    let later = discovery.poll(at(5000)).unwrap();
    assert!(later.events.is_empty());
    assert_eq!(discovery.services().len(), 2);
    assert_eq!(
        discovery
            .records(LINK)
            .filter(|record| record.rr_type() == TYPE_PTR)
            .count(),
        2
    );
}

#[test]
fn orphan_record_refreshes_do_not_leave_a_past_due_deadline() {
    let mut discovery = discovery();
    ingest(&mut discovery, 0, vec![address(10)]);
    let before_expiry = discovery.poll(at(9000)).unwrap();
    assert_eq!(
        question_keys(&before_expiry),
        BTreeSet::from([(LINK, name(SERVICE), TYPE_PTR)])
    );
    assert!(discovery.next_deadline().unwrap() > at(9000));
    discovery.poll(at(10_000)).unwrap();
    assert_eq!(discovery.records(LINK).count(), 0);
    assert!(discovery.next_deadline().unwrap() > at(10_000));
}
