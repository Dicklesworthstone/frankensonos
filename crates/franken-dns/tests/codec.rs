//! Independent wire fixtures exercising only the public, socket-free API.

use franken_dns::{
    CLASS_IN, Error, MAX_MESSAGE_SIZE, MAX_POINTER_HOPS, MAX_QUESTIONS, MAX_RECORDS, Message, Name,
    Question, Record, RecordData, TYPE_A, TYPE_AAAA, TYPE_CNAME, TYPE_MX, TYPE_PTR, TYPE_SRV,
    TYPE_TXT, decode, encode,
};
use std::collections::{BTreeSet, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};

// Independently specified response: example.com A 192.0.2.7, TTL 60.
// The answer name points to the question at offset 12.
const COMPRESSED_A: &[u8] = &[
    0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3,
    b'c', b'o', b'm', 0, 0, 1, 0, 1, 0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 7,
];

fn name(value: &str) -> Name {
    Name::from_dotted(value).unwrap()
}

fn record(data: RecordData) -> Record {
    Record {
        name: name("device.local"),
        class: CLASS_IN,
        cache_flush: true,
        ttl: 120,
        data,
    }
}

#[test]
fn a_public_consumer_decodes_independent_dns_bytes_and_round_trips_them() {
    let message = decode(COMPRESSED_A).unwrap();
    assert_eq!(message.id, 0x1234);
    assert_eq!(message.flags, 0x8180);
    assert!(message.is_response());
    assert_eq!(
        message.questions,
        [Question {
            name: name("example.com"),
            qtype: TYPE_A,
            qclass: CLASS_IN,
            unicast_response: false,
        }]
    );
    assert_eq!(
        message.answers,
        [Record {
            name: name("example.com"),
            class: CLASS_IN,
            cache_flush: false,
            ttl: 60,
            data: RecordData::A(Ipv4Addr::new(192, 0, 2, 7)),
        }]
    );
    assert!(message.authorities.is_empty());
    assert!(message.additionals.is_empty());

    // Exact uncompressed output, specified independently of the decoder.
    let expected = [
        0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l',
        b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1, 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3,
        b'c', b'o', b'm', 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 7,
    ];
    let encoded = encode(&message).unwrap();
    assert_eq!(encoded, expected);
    assert_eq!(decode(&encoded).unwrap(), message);
}

#[test]
fn every_section_and_mdns_flag_preserves_its_full_wire_meaning() {
    let binary = Name::from_labels([&[0xff, b'.', b'A', 0][..], &b"local"[..]]).unwrap();
    let message = Message {
        id: 17,
        flags: 0x85b3,
        questions: vec![Question {
            name: binary.clone(),
            qtype: TYPE_AAAA,
            qclass: 3,
            unicast_response: true,
        }],
        answers: vec![record(RecordData::Ptr(binary.clone()))],
        authorities: vec![Record {
            name: binary.clone(),
            class: 4,
            cache_flush: false,
            ttl: 0,
            data: RecordData::Srv {
                priority: 7,
                weight: 11,
                port: 8080,
                target: name("device.local"),
            },
        }],
        additionals: vec![
            record(RecordData::A(Ipv4Addr::new(192, 0, 2, 9))),
            record(RecordData::Aaaa(Ipv6Addr::LOCALHOST)),
            record(RecordData::Txt(vec![
                vec![0xff, 0, b'='],
                vec![],
                b"v=1".to_vec(),
            ])),
            record(RecordData::Other {
                rr_type: 65000,
                data: vec![0, 0xff, 42],
            }),
        ],
    };
    let decoded = decode(&encode(&message).unwrap()).unwrap();
    assert_eq!(decoded, message);
    // Name equality is case-insensitive; compare the retained labels too.
    assert_eq!(decoded.questions[0].name.labels(), binary.labels());
    assert_eq!(
        decoded.records().map(Record::rr_type).collect::<Vec<_>>(),
        [12, 33, 1, 28, 16, 65000]
    );
}

#[test]
fn names_are_binary_safe_and_case_comparison_respects_label_boundaries() {
    let mixed = name("Mixed.LOCAL.");
    let lower = name("mixed.local");
    assert_eq!(mixed, lower);
    assert_eq!(mixed.to_dotted().as_deref(), Some("Mixed.LOCAL"));
    assert_eq!(BTreeSet::from([mixed.clone(), lower.clone()]).len(), 1);
    assert_eq!(HashSet::from([mixed, lower]).len(), 1);
    assert!(name("unit._service._tcp.local").ends_with(&name("_service._TCP.local")));
    assert!(!name("notlocal").ends_with(&name("local")));
    let literal_dot = Name::from_labels([&b"a.b"[..], &b"local"[..]]).unwrap();
    assert_ne!(literal_dot, name("a.b.local"));
    assert_eq!(literal_dot.to_dotted(), None);
    assert_eq!(literal_dot.to_string(), "a\\.b.local");
    let binary = Name::from_labels([&[0, 255, b'\\'][..]]).unwrap();
    assert_eq!(binary.to_dotted(), None);
    assert_eq!(binary.to_string(), "\\000\\255\\\\");
    assert_eq!(name("."), Name::root());
    assert_eq!(Name::root().to_dotted().as_deref(), Some(""));
}

#[test]
fn label_and_expanded_name_bounds_are_independent_of_pointer_count() {
    let maximum = Name::from_labels(vec![vec![b'a']; 127]).unwrap();
    assert_eq!(maximum.labels().len(), 127);
    let message = Message {
        questions: vec![Question {
            name: maximum,
            qtype: TYPE_A,
            qclass: CLASS_IN,
            unicast_response: false,
        }],
        ..Message::default()
    };
    assert_eq!(decode(&encode(&message).unwrap()).unwrap(), message);
    assert!(Name::from_labels(vec![vec![b'a']; 128]).is_err());
    assert!(Name::from_labels([vec![b'a'; 63]]).is_ok());
    assert!(Name::from_labels([vec![b'a'; 64]]).is_err());
    assert!(Name::from_dotted("two..labels").is_err());
    assert!(Name::from_labels([b"".as_slice()]).is_err());
}

#[test]
fn cyclic_and_out_of_packet_compression_are_rejected() {
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1];
    assert_eq!(decode(&packet), Err(Error::CompressionLoop));
    packet[13] = 255;
    assert_eq!(decode(&packet), Err(Error::PointerOutOfBounds));
    packet[12] = 0x40;
    assert!(matches!(decode(&packet), Err(Error::InvalidName(_))));
}

fn pointer_chain(hops: usize) -> Vec<u8> {
    // One question points forward into opaque RDATA, whose bytes contain the
    // remainder of a noncyclic chain. There are no trailing packet bytes.
    let start = 29;
    let mut chain = Vec::new();
    for step in 0..hops - 1 {
        let target = u16::try_from(start + (step + 1) * 2).unwrap();
        chain.extend_from_slice(&(0xc000 | target).to_be_bytes());
    }
    chain.push(0);
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0xc0, 29, 0, 1, 0, 1];
    packet.extend_from_slice(&[0, 0xfd, 0xe8, 0, 1, 0, 0, 0, 0]);
    packet.extend_from_slice(&u16::try_from(chain.len()).unwrap().to_be_bytes());
    packet.extend_from_slice(&chain);
    packet
}

#[test]
fn noncyclic_compression_still_has_a_declared_hop_bound() {
    assert!(decode(&pointer_chain(MAX_POINTER_HOPS)).is_ok());
    assert_eq!(
        decode(&pointer_chain(MAX_POINTER_HOPS + 1)),
        Err(Error::TooManyPointers)
    );
}

fn raw_record(rr_type: u16, declared: u16, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0];
    packet.extend_from_slice(&rr_type.to_be_bytes());
    packet.extend_from_slice(&[0, 1, 0, 0, 0, 120]);
    packet.extend_from_slice(&declared.to_be_bytes());
    packet.extend_from_slice(data);
    packet
}

#[test]
fn typed_rdata_must_fit_its_own_declared_length_exactly() {
    for (rr_type, declared, data) in [
        (TYPE_A, 3, vec![192, 0, 2]),
        (TYPE_AAAA, 15, vec![0; 15]),
        (TYPE_PTR, 1, vec![0xc0]),
        (TYPE_PTR, 2, vec![0, 0]),
        (TYPE_PTR, 1, vec![1, b'a', 0]),
        (TYPE_SRV, 6, vec![0; 6]),
        (TYPE_TXT, 2, vec![2, b'a']),
        (65000, 4, vec![0; 3]),
    ] {
        assert!(
            decode(&raw_record(rr_type, declared, &data)).is_err(),
            "type {rr_type}, declared {declared}"
        );
    }
}

#[test]
fn compressed_typed_names_relocate_safely_without_original_packet_offsets() {
    // The owner root at offset 12 is a complete name outside each RDATA.
    for rr_type in [TYPE_PTR, TYPE_CNAME] {
        let message = decode(&raw_record(rr_type, 2, &[0xc0, 12])).unwrap();
        assert_eq!(decode(&encode(&message).unwrap()).unwrap(), message);
    }
    let mx = decode(&raw_record(TYPE_MX, 4, &[0, 10, 0xc0, 12])).unwrap();
    assert_eq!(
        mx.answers[0].data,
        RecordData::Mx {
            preference: 10,
            exchange: Name::root()
        }
    );
    assert_eq!(decode(&encode(&mx).unwrap()).unwrap(), mx);
    let message = Message {
        answers: vec![
            record(RecordData::Ns(name("ns.example"))),
            record(RecordData::Dname(name("other.example"))),
            record(RecordData::Soa {
                mname: name("ns.example"),
                rname: name("hostmaster.example"),
                serial: 9,
                refresh: 10,
                retry: 11,
                expire: 12,
                minimum: 13,
            }),
        ],
        ..Message::default()
    };
    assert_eq!(decode(&encode(&message).unwrap()).unwrap(), message);
    let opaque = decode(&raw_record(14, 4, &[0xc0, 12, 0xc0, 12])).unwrap();
    assert!(matches!(
        encode(&opaque),
        Err(Error::InvalidRecord { rr_type: 14, .. })
    ));
    // RFC 3597 includes historical NAPTR replacement-name compression too.
    let naptr = decode(&raw_record(35, 9, &[0, 1, 0, 1, 0, 0, 0, 0xc0, 12])).unwrap();
    assert!(matches!(
        encode(&naptr),
        Err(Error::InvalidRecord { rr_type: 35, .. })
    ));
    // mDNS also permits compressed KX exchanges and NSEC next-domain names.
    for (rr_type, data) in [(36, vec![0, 1, 0xc0, 12]), (47, vec![0xc0, 12, 0, 1, 0x40])] {
        let message = decode(&raw_record(
            rr_type,
            u16::try_from(data.len()).unwrap(),
            &data,
        ))
        .unwrap();
        assert!(matches!(encode(&message), Err(Error::InvalidRecord { .. })));
    }
}

#[test]
fn truncation_and_unannounced_trailing_data_never_publish_partial_messages() {
    for end in 0..COMPRESSED_A.len() {
        assert!(decode(&COMPRESSED_A[..end]).is_err(), "truncated at {end}");
    }
    let mut extra = COMPRESSED_A.to_vec();
    extra.push(0);
    assert_eq!(decode(&extra), Err(Error::TrailingData));
}

#[test]
fn declared_message_and_section_limits_apply_before_count_based_allocation() {
    let mut packet = [0; 12];
    packet[4..6].copy_from_slice(&u16::try_from(MAX_QUESTIONS + 1).unwrap().to_be_bytes());
    assert_eq!(decode(&packet), Err(Error::TooManyQuestions));
    packet[4..6].copy_from_slice(&0u16.to_be_bytes());
    packet[6..8].copy_from_slice(&u16::try_from(MAX_RECORDS).unwrap().to_be_bytes());
    packet[10..12].copy_from_slice(&1u16.to_be_bytes());
    assert_eq!(decode(&packet), Err(Error::TooManyRecords));
    assert_eq!(
        decode(&vec![0; MAX_MESSAGE_SIZE + 1]),
        Err(Error::MessageTooLarge)
    );
    let mut message = Message {
        answers: vec![Record {
            name: Name::root(),
            data: RecordData::Other {
                rr_type: 65000,
                data: vec![0; MAX_MESSAGE_SIZE - 23],
            },
            ..record(RecordData::A(Ipv4Addr::UNSPECIFIED))
        }],
        ..Message::default()
    };
    let maximum = encode(&message).unwrap();
    assert_eq!(maximum.len(), MAX_MESSAGE_SIZE);
    assert_eq!(decode(&maximum).unwrap(), message);
    if let RecordData::Other { data, .. } = &mut message.answers[0].data {
        data.push(0);
    }
    assert_eq!(encode(&message), Err(Error::MessageTooLarge));
}

#[test]
fn invalid_outgoing_objects_are_not_silently_truncated() {
    let mut message = Message {
        answers: vec![record(RecordData::Txt(vec![vec![0; 256]]))],
        ..Message::default()
    };
    assert!(matches!(
        encode(&message),
        Err(Error::InvalidRecord {
            rr_type: TYPE_TXT,
            ..
        })
    ));
    message.answers[0].data = RecordData::Other {
        rr_type: TYPE_A,
        data: vec![192, 0, 2, 1],
    };
    assert!(matches!(
        encode(&message),
        Err(Error::InvalidRecord {
            rr_type: TYPE_A,
            ..
        })
    ));
    message.answers[0] = record(RecordData::A(Ipv4Addr::UNSPECIFIED));
    message.answers[0].class = 0x8001;
    assert_eq!(encode(&message), Err(Error::InvalidClass(0x8001)));
    message.answers = vec![record(RecordData::A(Ipv4Addr::UNSPECIFIED)); MAX_RECORDS + 1];
    assert_eq!(encode(&message), Err(Error::TooManyRecords));
}
