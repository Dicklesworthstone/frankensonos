//! Reproducible public-API consumer verifying FrankenOS UCR-24 (`franken-dns`).
//!
//! Uses only the public `franken_dns` interface with zero product schemas,
//! zero implicit sockets, and injected packets, scopes, and monotonic time.
//! Pass `--failing-control` to verify that a single mismatch fails non-zero
//! with an exact first-divergence diagnostic.

#![forbid(unsafe_code)]

use franken_dns::{
    BrowserError, CLASS_IN, Discovery, Endpoint, Error, Event, MAX_POINTER_HOPS, Message, Name,
    Question, Record, RecordData, Service, TYPE_A, TYPE_PTR, decode, encode,
};
use std::net::{IpAddr, Ipv4Addr};
use std::process::ExitCode;
use std::time::Duration;

const SCOPE: u64 = 42;
const SERVICE_NAME: &str = "_ucr24._tcp.local";
const ALPHA_INST: &str = "Alpha._ucr24._tcp.local";
const BETA_INST: &str = "Beta._ucr24._tcp.local";
const ALPHA_HOST: &str = "alpha.local";
const BETA_HOST: &str = "beta.local";
const ALPHA_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);
const BETA_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 20);

struct SequenceFixtures {
    dns_compressed: Vec<u8>,
    cyclic_pointer: Vec<u8>,
    announce_alpha_beta: Vec<u8>,
    duplicate_beta: Vec<u8>,
    invalid_rdata_len: Vec<u8>,
    truncated_record: Vec<u8>,
    goodbye_alpha: Vec<u8>,
    expected_alpha: Service,
    expected_beta: Service,
}

fn fnv1a_64(chunks: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in chunks {
        for &byte in *chunk {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn open_fd_count() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir("/proc/self/fd").ok().map(Iterator::count)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn name(dotted: &str) -> Name {
    Name::from_dotted(dotted).expect("static valid DNS name")
}

fn record(owner: &str, ttl: u32, flush: bool, data: RecordData) -> Record {
    Record {
        name: name(owner),
        class: CLASS_IN,
        cache_flush: flush,
        ttl,
        data,
    }
}

fn response_packet(answers: Vec<Record>, additionals: Vec<Record>) -> Vec<u8> {
    encode(&Message {
        flags: 0x8400,
        answers,
        additionals,
        ..Message::default()
    })
    .expect("valid test mDNS response")
}

fn beta_additionals(ttl: u32) -> Vec<Record> {
    vec![
        record(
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
        record(BETA_HOST, ttl, true, RecordData::A(BETA_IP)),
        record(
            BETA_INST,
            ttl,
            true,
            RecordData::Txt(vec![b"role=edge".to_vec()]),
        ),
    ]
}

fn expected_services() -> (Service, Service) {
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
    (alpha, beta)
}

fn build_fixtures() -> SequenceFixtures {
    let dns_compressed = vec![
        0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l',
        b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1, 0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192,
        0, 2, 7,
    ];
    let cyclic_pointer = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1];
    let mut additionals = vec![
        record(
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
        record(ALPHA_HOST, 10, true, RecordData::A(ALPHA_IP)),
    ];
    additionals.extend(beta_additionals(8));
    let announce_alpha_beta = response_packet(
        vec![
            record(SERVICE_NAME, 10, false, RecordData::Ptr(name(ALPHA_INST))),
            record(SERVICE_NAME, 8, false, RecordData::Ptr(name(BETA_INST))),
        ],
        additionals,
    );
    let duplicate_beta = response_packet(
        vec![record(
            SERVICE_NAME,
            8,
            false,
            RecordData::Ptr(name(BETA_INST)),
        )],
        beta_additionals(8),
    );
    let invalid_rdata_len = vec![
        0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 3, 192, 0, 2,
    ];
    let truncated_record = vec![
        0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0,
    ];
    let goodbye_alpha = response_packet(
        vec![record(
            SERVICE_NAME,
            0,
            false,
            RecordData::Ptr(name(ALPHA_INST)),
        )],
        Vec::new(),
    );
    let (expected_alpha, expected_beta) = expected_services();
    SequenceFixtures {
        dns_compressed,
        cyclic_pointer,
        announce_alpha_beta,
        duplicate_beta,
        invalid_rdata_len,
        truncated_record,
        goodbye_alpha,
        expected_alpha,
        expected_beta,
    }
}

fn check_round_trip_and_cycle(f: &SequenceFixtures) -> Result<(), String> {
    let decoded = decode(&f.dns_compressed).map_err(|e| format!("decode failed: {e}"))?;
    let reencoded = encode(&decoded).map_err(|e| format!("encode failed: {e}"))?;
    let reparsed = decode(&reencoded).map_err(|e| format!("re-decode failed: {e}"))?;
    if decoded != reparsed {
        return Err(format!(
            "DNS round-trip diverged: {decoded:?} != {reparsed:?}"
        ));
    }
    let expected_q = Question {
        name: name("example.com"),
        qtype: TYPE_A,
        qclass: CLASS_IN,
        unicast_response: false,
    };
    if decoded.questions != [expected_q] {
        return Err(format!(
            "unexpected decoded question: {:?}",
            decoded.questions
        ));
    }
    let cycle = decode(&f.cyclic_pointer);
    if cycle != Err(Error::CompressionLoop) {
        return Err(format!(
            "cyclic pointer expected Err(CompressionLoop) within {MAX_POINTER_HOPS} hops, got {cycle:?}"
        ));
    }
    Ok(())
}

fn feed_six_cases(discovery: &mut Discovery, f: &SequenceFixtures) -> Result<Vec<Event>, String> {
    let mut observed = Vec::new();
    observed.extend(
        discovery
            .ingest(SCOPE, &f.announce_alpha_beta, Duration::from_secs(1))
            .map_err(|e| format!("announce ingest failed: {e}"))?
            .events,
    );
    observed.extend(
        discovery
            .ingest(SCOPE, &f.duplicate_beta, Duration::from_secs(3))
            .map_err(|e| format!("duplicate ingest failed: {e}"))?
            .events,
    );
    let invalid = discovery.ingest(SCOPE, &f.invalid_rdata_len, Duration::from_secs(4));
    if !matches!(
        invalid,
        Err(BrowserError::Wire(Error::InvalidRecord {
            rr_type: TYPE_A,
            ..
        }))
    ) {
        return Err(format!(
            "invalid length expected Wire(InvalidRecord), got {invalid:?}"
        ));
    }
    let truncated = discovery.ingest(SCOPE, &f.truncated_record, Duration::from_secs(4));
    if !matches!(truncated, Err(BrowserError::Wire(Error::Truncated(_)))) {
        return Err(format!(
            "truncated record expected Wire(Truncated), got {truncated:?}"
        ));
    }
    observed.extend(
        discovery
            .ingest(SCOPE, &f.goodbye_alpha, Duration::from_secs(5))
            .map_err(|e| format!("goodbye ingest failed: {e}"))?
            .events,
    );
    observed.extend(
        discovery
            .poll(Duration::from_secs(6))
            .map_err(|e| format!("poll at 6s failed: {e}"))?
            .events,
    );
    let mid_services: Vec<Service> = discovery.services().cloned().collect();
    if mid_services != [f.expected_beta.clone()] {
        return Err(format!(
            "expected only Beta live at t=6s, got {mid_services:?}"
        ));
    }
    observed.extend(
        discovery
            .poll(Duration::from_secs(9))
            .map_err(|e| format!("poll at 9s failed: {e}"))?
            .events,
    );
    if discovery.services().count() != 1 {
        return Err("Beta expired prematurely before refreshed deadline t=11s".into());
    }
    observed.extend(
        discovery
            .poll(Duration::from_secs(11))
            .map_err(|e| format!("poll at 11s failed: {e}"))?
            .events,
    );
    if discovery.services().count() != 0 {
        return Err("expected zero live services after TTL expiry at t=11s".into());
    }
    Ok(observed)
}

fn verify_event_order(
    f: &SequenceFixtures,
    observed: &[Event],
    failing_control: bool,
) -> Result<(), String> {
    let mut expected = [
        Event::Added {
            at: Duration::from_secs(1),
            service: f.expected_alpha.clone(),
        },
        Event::Added {
            at: Duration::from_secs(1),
            service: f.expected_beta.clone(),
        },
        Event::Removed {
            at: Duration::from_secs(6),
            service: f.expected_alpha.clone(),
        },
        Event::Removed {
            at: Duration::from_secs(11),
            service: f.expected_beta.clone(),
        },
    ];
    if failing_control {
        expected[2] = Event::Removed {
            at: Duration::from_secs(5),
            service: f.expected_alpha.clone(),
        };
    }
    for (idx, (exp, obs)) in expected.iter().zip(observed).enumerate() {
        if exp != obs {
            return Err(format!(
                "FIRST_DIVERGENCE at event[{idx}]: expected={exp:?} observed={obs:?}"
            ));
        }
    }
    if expected.len() != observed.len() {
        return Err(format!(
            "FIRST_DIVERGENCE in event length: expected={} observed={}",
            expected.len(),
            observed.len()
        ));
    }
    Ok(())
}

fn run_deterministic_sequence(
    f: &SequenceFixtures,
    failing_control: bool,
) -> Result<(Vec<Event>, Option<usize>), String> {
    let fds_before = open_fd_count();
    let mut discovery = Discovery::new(name(SERVICE_NAME));
    let initial = discovery
        .add_scope(SCOPE, Duration::ZERO)
        .map_err(|e| format!("add_scope failed: {e}"))?;
    if initial.queries.len() != 1 || initial.queries[0].scope != SCOPE {
        return Err(format!("unexpected initial queries: {:?}", initial.queries));
    }
    let q_msg = decode(&initial.queries[0].bytes).map_err(|e| format!("query decode: {e}"))?;
    if q_msg.questions.len() != 1 || q_msg.questions[0].qtype != TYPE_PTR {
        return Err(format!(
            "unexpected initial PTR question: {:?}",
            q_msg.questions
        ));
    }

    let observed = feed_six_cases(&mut discovery, f)?;
    verify_event_order(f, &observed, failing_control)?;

    let fd_delta = match (fds_before, open_fd_count()) {
        (Some(before), Some(after)) => Some(after.saturating_sub(before)),
        _ => None,
    };
    if fd_delta.is_some_and(|delta| delta > 0) {
        return Err(format!("unexpected file descriptor growth: +{fd_delta:?}"));
    }
    Ok((observed, fd_delta))
}

fn main() -> ExitCode {
    let failing_control = std::env::args().any(|arg| arg == "--failing-control");
    let fixtures = build_fixtures();
    let digest = fnv1a_64(&[
        &fixtures.dns_compressed,
        &fixtures.cyclic_pointer,
        &fixtures.announce_alpha_beta,
        &fixtures.duplicate_beta,
        &fixtures.invalid_rdata_len,
        &fixtures.truncated_record,
        &fixtures.goodbye_alpha,
    ]);

    let mut passed = 0u32;
    let mut failed = 0u32;
    let unrun = 0u32;

    println!("crate=franken-dns version={}", env!("CARGO_PKG_VERSION"));
    println!("feature_set=default (no optional features)");
    println!("target={}-{}", std::env::consts::ARCH, std::env::consts::OS);
    println!(
        "command=cargo run --locked -p franken-dns --example ucr24_consumer{}",
        if failing_control {
            " -- --failing-control"
        } else {
            ""
        }
    );
    println!("fixture_digest=fnv1a64:{digest:016x}");

    match check_round_trip_and_cycle(&fixtures) {
        Ok(()) => {
            passed += 1;
            println!("check1_round_trip_and_cycle=PASS");
        }
        Err(err) => {
            failed += 1;
            eprintln!("check1_round_trip_and_cycle=FAIL ({err})");
        }
    }

    match run_deterministic_sequence(&fixtures, failing_control) {
        Ok((events, fd_delta)) => {
            passed += 1;
            println!(
                "check2_sequence_and_zero_sockets=PASS events={} fd_delta={}",
                events.len(),
                fd_delta.map_or_else(|| "unsupported_os".into(), |d| d.to_string())
            );
        }
        Err(err) => {
            failed += 1;
            eprintln!("check2_sequence_and_zero_sockets=FAIL ({err})");
        }
    }

    println!("summary: passed={passed} failed={failed} unrun={unrun}");
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
