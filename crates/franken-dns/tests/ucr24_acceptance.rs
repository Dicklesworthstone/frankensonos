//! Public-interface acceptance verification for FrankenOS UCR-24 (`franken-dns`).
//!
//! Exercises all three UCR-24 acceptance checks using only public symbols:
//! 1. DNS packet & mDNS discovery round-trip plus bounded cyclic-pointer rejection.
//! 2. Deterministic 6-case packet sequence (valid discovery, duplicate refresh,
//!    invalid RDATA length, truncated record, TTL-0 goodbye, TTL expiry) with
//!    independent expected event-order comparison and zero implicit sockets.
//! 3. Standalone public-API replay with zero Sonos/product types or runtime deps.

#![forbid(unsafe_code)]

use franken_dns::{
    BrowserError, CLASS_IN, Discovery, Endpoint, Error, Event, MAX_POINTER_HOPS, Message, Name,
    Question, Record, RecordData, Service, TYPE_A, TYPE_PTR, decode, encode,
};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

const SCOPE: u64 = 11;
const SERVICE_TYPE: &str = "_ucr24._tcp.local";
const ALPHA_INST: &str = "Alpha._ucr24._tcp.local";
const BETA_INST: &str = "Beta._ucr24._tcp.local";
const ALPHA_HOST: &str = "alpha.local";
const BETA_HOST: &str = "beta.local";
const ALPHA_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);
const BETA_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 20);

fn name(dotted: &str) -> Name {
    Name::from_dotted(dotted).unwrap()
}

fn rr(owner: &str, ttl: u32, flush: bool, data: RecordData) -> Record {
    Record {
        name: name(owner),
        class: CLASS_IN,
        cache_flush: flush,
        ttl,
        data,
    }
}

fn mdns_response(answers: Vec<Record>, additionals: Vec<Record>) -> Vec<u8> {
    encode(&Message {
        flags: 0x8400,
        answers,
        additionals,
        ..Message::default()
    })
    .unwrap()
}

fn beta_additionals(ttl: u32) -> Vec<Record> {
    vec![
        rr(
            BETA_INST,
            ttl,
            true,
            RecordData::Srv {
                priority: 1,
                weight: 5,
                port: 8002,
                target: name(BETA_HOST),
            },
        ),
        rr(BETA_HOST, ttl, true, RecordData::A(BETA_IP)),
        rr(
            BETA_INST,
            ttl,
            true,
            RecordData::Txt(vec![b"role=edge".to_vec()]),
        ),
    ]
}

fn six_case_packets() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut additionals = vec![
        rr(
            ALPHA_INST,
            10,
            true,
            RecordData::Srv {
                priority: 0,
                weight: 0,
                port: 8001,
                target: name(ALPHA_HOST),
            },
        ),
        rr(ALPHA_HOST, 10, true, RecordData::A(ALPHA_IP)),
    ];
    additionals.extend(beta_additionals(8));
    let announce = mdns_response(
        vec![
            rr(SERVICE_TYPE, 10, false, RecordData::Ptr(name(ALPHA_INST))),
            rr(SERVICE_TYPE, 8, false, RecordData::Ptr(name(BETA_INST))),
        ],
        additionals,
    );
    let duplicate_beta = mdns_response(
        vec![rr(SERVICE_TYPE, 8, false, RecordData::Ptr(name(BETA_INST)))],
        beta_additionals(8),
    );
    let goodbye_alpha = mdns_response(
        vec![rr(
            SERVICE_TYPE,
            0,
            false,
            RecordData::Ptr(name(ALPHA_INST)),
        )],
        Vec::new(),
    );
    (announce, duplicate_beta, goodbye_alpha)
}

fn expected_six_case_events() -> Vec<Event> {
    let alpha = Service {
        scope: SCOPE,
        instance: name(ALPHA_INST),
        endpoints: vec![Endpoint {
            priority: 0,
            weight: 0,
            port: 8001,
            target: name(ALPHA_HOST),
            addresses: vec![IpAddr::V4(ALPHA_IP)],
        }],
        txt_records: Vec::new(),
    };
    let beta = Service {
        scope: SCOPE,
        instance: name(BETA_INST),
        endpoints: vec![Endpoint {
            priority: 1,
            weight: 5,
            port: 8002,
            target: name(BETA_HOST),
            addresses: vec![IpAddr::V4(BETA_IP)],
        }],
        txt_records: vec![vec![b"role=edge".to_vec()]],
    };
    vec![
        Event::Added {
            at: Duration::from_secs(1),
            service: alpha.clone(),
        },
        Event::Added {
            at: Duration::from_secs(1),
            service: beta.clone(),
        },
        Event::Removed {
            at: Duration::from_secs(6),
            service: alpha,
        },
        Event::Removed {
            at: Duration::from_secs(11),
            service: beta,
        },
    ]
}

#[test]
fn ucr24_check1_round_trips_dns_and_mdns_and_rejects_cyclic_pointer_within_bound() {
    let wire = [
        0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l',
        b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1, 0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192,
        0, 2, 7,
    ];
    let decoded = decode(&wire).unwrap();
    let reencoded = encode(&decoded).unwrap();
    assert_eq!(decode(&reencoded).unwrap(), decoded);
    assert_eq!(
        decoded.questions,
        [Question {
            name: name("example.com"),
            qtype: TYPE_A,
            qclass: CLASS_IN,
            unicast_response: false,
        }]
    );
    assert_eq!(
        decoded.answers,
        [Record {
            name: name("example.com"),
            class: CLASS_IN,
            cache_flush: false,
            ttl: 60,
            data: RecordData::A(Ipv4Addr::new(192, 0, 2, 7)),
        }]
    );

    let mut discovery = Discovery::new(name(SERVICE_TYPE));
    let initial = discovery.add_scope(SCOPE, Duration::ZERO).unwrap();
    assert_eq!(initial.queries.len(), 1);
    let query_msg = decode(&initial.queries[0].bytes).unwrap();
    assert_eq!(query_msg.questions[0].qtype, TYPE_PTR);
    assert_eq!(query_msg.questions[0].name, name(SERVICE_TYPE));

    let inst = "Node._ucr24._tcp.local";
    let host = "node.local";
    let ip = Ipv4Addr::new(192, 0, 2, 55);
    let response = mdns_response(
        vec![rr(SERVICE_TYPE, 30, false, RecordData::Ptr(name(inst)))],
        vec![
            rr(
                inst,
                30,
                true,
                RecordData::Srv {
                    priority: 0,
                    weight: 0,
                    port: 9000,
                    target: name(host),
                },
            ),
            rr(host, 30, true, RecordData::A(ip)),
        ],
    );
    let update = discovery
        .ingest(SCOPE, &response, Duration::from_secs(1))
        .unwrap();
    let expected = Service {
        scope: SCOPE,
        instance: name(inst),
        endpoints: vec![Endpoint {
            priority: 0,
            weight: 0,
            port: 9000,
            target: name(host),
            addresses: vec![IpAddr::V4(ip)],
        }],
        txt_records: Vec::new(),
    };
    assert_eq!(
        update.events,
        [Event::Added {
            at: Duration::from_secs(1),
            service: expected.clone(),
        }]
    );
    assert_eq!(
        discovery.services().cloned().collect::<Vec<_>>(),
        [expected]
    );

    let self_cycle = [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1];
    assert_eq!(decode(&self_cycle), Err(Error::CompressionLoop));

    let mutual_cycle = [
        0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 14, 0xc0, 12, 0, 1, 0, 1,
    ];
    assert_eq!(decode(&mutual_cycle), Err(Error::CompressionLoop));
    const {
        assert!(MAX_POINTER_HOPS <= 32);
    }
}

#[cfg(target_os = "linux")]
fn open_socket_fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter(|target| target.to_string_lossy().starts_with("socket:["))
        .count()
}

#[test]
fn ucr24_check2_deterministic_six_case_sequence_matches_expected_order_without_sockets() {
    #[cfg(target_os = "linux")]
    let sockets_before = open_socket_fd_count();

    let (announce, duplicate_beta, goodbye_alpha) = six_case_packets();
    let invalid_length = [
        0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 3, 192, 0, 2,
    ];
    let truncated = [
        0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0,
    ];

    let mut discovery = Discovery::new(name(SERVICE_TYPE));
    discovery.add_scope(SCOPE, Duration::ZERO).unwrap();

    let mut observed = Vec::new();
    // 1. Valid service discovery.
    observed.extend(
        discovery
            .ingest(SCOPE, &announce, Duration::from_secs(1))
            .unwrap()
            .events,
    );
    // 2. Duplicate announcement refreshes Beta's TTL (8s -> expires at t = 11s) with no event.
    observed.extend(
        discovery
            .ingest(SCOPE, &duplicate_beta, Duration::from_secs(3))
            .unwrap()
            .events,
    );
    // 3. Invalid RDATA length is refused atomically.
    assert!(matches!(
        discovery.ingest(SCOPE, &invalid_length, Duration::from_secs(4)),
        Err(BrowserError::Wire(Error::InvalidRecord {
            rr_type: TYPE_A,
            ..
        }))
    ));
    // 4. Truncated record is refused atomically.
    assert!(matches!(
        discovery.ingest(SCOPE, &truncated, Duration::from_secs(4)),
        Err(BrowserError::Wire(Error::Truncated(_)))
    ));
    // 5. Goodbye (TTL = 0) retires Alpha after 1s RFC 6762 grace (at t = 6s).
    observed.extend(
        discovery
            .ingest(SCOPE, &goodbye_alpha, Duration::from_secs(5))
            .unwrap()
            .events,
    );
    observed.extend(discovery.poll(Duration::from_secs(6)).unwrap().events);
    // 6. Beta survives past original 9s expiry due to duplicate refresh, then expires at 11s.
    observed.extend(discovery.poll(Duration::from_secs(9)).unwrap().events);
    assert_eq!(discovery.services().count(), 1);
    observed.extend(discovery.poll(Duration::from_secs(11)).unwrap().events);
    assert_eq!(discovery.services().count(), 0);

    assert_eq!(observed, expected_six_case_events());

    #[cfg(target_os = "linux")]
    {
        let sockets_after = open_socket_fd_count();
        assert_eq!(
            sockets_after, sockets_before,
            "franken-dns must not open implicit sockets"
        );
    }
}

#[test]
fn ucr24_library_source_contains_no_socket_clock_or_product_coupling() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let forbidden = [
        "UdpSocket",
        "TcpStream",
        "TcpListener",
        "UnixStream",
        "UnixDatagram",
        "SystemTime",
        "Instant::now",
        "fsonos",
        "sonos",
        "Sonos",
    ];
    let mut stack = vec![src_dir];
    let mut checked = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                checked += 1;
                let source = std::fs::read_to_string(&path).unwrap();
                for token in forbidden {
                    assert!(
                        !source.contains(token),
                        "{} must remain socket-free, clock-free, and product-neutral (found {token:?})",
                        path.display()
                    );
                }
            }
        }
    }
    assert!(checked >= 4, "expected to audit all franken-dns src files");
}
