//! Regressions for pseudo-record class fields and ordinary mDNS flags.

use franken_dns::dns::{TYPE_OPT, TYPE_SIG, TYPE_TKEY, TYPE_TSIG};
use franken_dns::{
    CLASS_IN, Error, Message, Name, Question, Record, RecordData, TYPE_A, decode, encode,
};
use std::net::Ipv4Addr;

fn pseudo_packet(rr_type: u16, class: u16) -> Vec<u8> {
    // Independently specified response with one root-owner additional record.
    let mut packet = vec![0x12, 0x34, 0x84, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    packet.extend_from_slice(&rr_type.to_be_bytes());
    packet.extend_from_slice(&class.to_be_bytes());
    packet.extend_from_slice(&[0x80, 0xff, 0, 0xee, 0, 0]);
    packet
}

#[test]
fn pseudo_record_decode_keeps_all_class_bits_without_cache_flush() {
    for rr_type in [TYPE_OPT, TYPE_TKEY, TYPE_TSIG, TYPE_SIG] {
        for class in [0, 1, 0x8000, 0x8001, u16::MAX] {
            let message = decode(&pseudo_packet(rr_type, class)).unwrap();
            let record = &message.additionals[0];
            assert_eq!(record.rr_type(), rr_type);
            assert_eq!(record.class, class);
            assert!(!record.cache_flush);
            assert_eq!(record.ttl, 0x80ff_00ee);
        }
    }
}

#[test]
fn relocatable_pseudo_records_round_trip_full_width_classes() {
    for rr_type in [TYPE_OPT, TYPE_TKEY, TYPE_TSIG] {
        for class in [0, 1, 0x8000, 0x8001, u16::MAX] {
            let packet = pseudo_packet(rr_type, class);
            let message = decode(&packet).unwrap();
            assert_eq!(encode(&message).unwrap(), packet);
        }
    }
    // SIG's opaque signer name may contain packet-relative compression.
    // Retaining its full class must not weaken the existing relocation refusal.
    let sig = decode(&pseudo_packet(TYPE_SIG, 0x8001)).unwrap();
    assert!(matches!(
        encode(&sig),
        Err(Error::InvalidRecord {
            rr_type: TYPE_SIG,
            detail: "opaque legacy names cannot be relocated",
        })
    ));
}

#[test]
fn pseudo_records_reject_an_explicit_cache_flush_flag() {
    for rr_type in [TYPE_OPT, TYPE_TKEY, TYPE_TSIG, TYPE_SIG] {
        let mut message = decode(&pseudo_packet(rr_type, 1)).unwrap();
        message.additionals[0].cache_flush = true;
        assert!(matches!(
            encode(&message),
            Err(Error::InvalidRecord {
                detail: "pseudo-records do not carry a cache-flush bit",
                ..
            })
        ));
    }
}

#[test]
fn ordinary_record_and_question_flags_remain_separate_from_class() {
    let mut message = Message {
        questions: vec![Question {
            name: Name::root(),
            qtype: TYPE_OPT,
            qclass: CLASS_IN,
            unicast_response: true,
        }],
        answers: vec![Record {
            name: Name::root(),
            class: CLASS_IN,
            cache_flush: true,
            ttl: 120,
            data: RecordData::A(Ipv4Addr::new(192, 0, 2, 7)),
        }],
        ..Message::default()
    };
    let packet = encode(&message).unwrap();
    assert_eq!(decode(&packet).unwrap(), message);
    assert_eq!(message.answers[0].rr_type(), TYPE_A);
    message.answers[0].class = 0x8001;
    assert_eq!(encode(&message), Err(Error::InvalidClass(0x8001)));
}
