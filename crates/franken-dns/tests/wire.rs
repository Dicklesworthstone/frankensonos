use franken_dns::{
    Error, MAX_MESSAGE_SIZE, MAX_QUESTIONS, MAX_RECORDS, Message, Name, Question, Record,
    RecordData, decode, encode, query,
};
use std::collections::{BTreeSet, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};

fn name(text: &str) -> Name {
    text.parse().unwrap()
}

fn record(data: RecordData) -> Record {
    Record {
        name: name("Room._sonos._tcp.local"),
        class: 1,
        cache_flush: true,
        ttl: 120,
        data,
    }
}

fn header(questions: u16, answers: u16, authorities: u16, additionals: u16) -> Vec<u8> {
    [
        0x1234_u16,
        0x8400,
        questions,
        answers,
        authorities,
        additionals,
    ]
    .into_iter()
    .flat_map(u16::to_be_bytes)
    .collect()
}

fn pointer(offset: usize) -> [u8; 2] {
    assert!(offset < 0x4000);
    (0xc000 | u16::try_from(offset).unwrap()).to_be_bytes()
}

fn raw_record(bytes: &mut Vec<u8>, owner: &[u8], rr_type: u16, data: &[u8]) {
    bytes.extend_from_slice(owner);
    bytes.extend_from_slice(&rr_type.to_be_bytes());
    bytes.extend_from_slice(&0x8001_u16.to_be_bytes());
    bytes.extend_from_slice(&120_u32.to_be_bytes());
    bytes.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(data);
}

fn one_raw_record(rr_type: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = header(0, 1, 0, 0);
    raw_record(&mut bytes, &[0], rr_type, data);
    bytes
}

fn question(bytes: &mut Vec<u8>, wire_name: &[u8]) {
    bytes.extend_from_slice(wire_name);
    bytes.extend_from_slice(&[0, 12, 0, 1]);
}

#[test]
fn binary_labels_and_txt_strings_survive_roundtrip_without_utf8_conversion() {
    let labels = vec![vec![0, 0xff, b'.', b'\\', b'A'], b"LOCAL".to_vec()];
    let binary = Name::from_labels(&labels).unwrap();
    let values = vec![
        vec![],
        vec![0, 0xff, b'=', b'.'],
        (0..=255).take(255).collect(),
    ];
    let message = Message {
        answers: vec![Record {
            name: binary.clone(),
            data: RecordData::Txt(values.clone()),
            ..record(RecordData::Txt(vec![vec![]]))
        }],
        ..Message::default()
    };
    let encoded = encode(&message).unwrap();
    let decoded = decode(&encoded).unwrap();
    assert_eq!(decoded, message);
    assert_eq!(decoded.answers[0].name.labels(), labels.as_slice());
    assert_eq!(decoded.answers[0].data, RecordData::Txt(values));
    let display = binary.to_string();
    assert_eq!(display, r"\000\255\.\\A.LOCAL");
    assert_eq!(name(&display), binary);
    assert_eq!(encode(&decoded).unwrap(), encoded);
}

#[test]
fn name_identity_folds_only_ascii_and_preserves_label_boundaries() {
    let a = name("Mixed.CASE.local.");
    let b = name("mixed.case.LOCAL");
    assert_eq!(a, b);
    assert_eq!(HashSet::from([a.clone(), b.clone()]).len(), 1);
    assert_eq!(BTreeSet::from([a, b]).len(), 1);
    assert_ne!(name(r"one\.two.local"), name("one.two.local"));
    assert_eq!(
        Name::from_dotted(r"one\.two.local").unwrap().labels(),
        &[b"one\\".to_vec(), b"two".to_vec(), b"local".to_vec()]
    );
    assert_eq!(
        Name::from_dotted(r"\255.local").unwrap().labels()[0],
        b"\\255"
    );
    assert_ne!(name("Ä.local"), name("ä.local"));
    assert_eq!(name(""), name("."));
    for text in [
        "a..local", ".local", "local..", "a\\", r"a\1", r"a\12x", r"a\256",
    ] {
        assert!(text.parse::<Name>().is_err(), "{text:?}");
    }
}

#[test]
fn maximum_length_names_and_many_short_labels_are_valid() {
    for labels in [
        vec![
            vec![b'a'; 63],
            vec![b'b'; 63],
            vec![b'c'; 63],
            vec![b'd'; 61],
        ],
        vec![vec![b'x']; 127],
    ] {
        let long = Name::from_labels(&labels).unwrap();
        let bytes = query(&long, false).unwrap();
        assert_eq!(bytes.len(), 12 + 255 + 4);
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.questions[0].name, long);
        assert_eq!(name(&long.to_string()), long);
    }
    assert!(Name::from_labels([vec![b'x'; 64]]).is_err());
    assert!(Name::from_labels([Vec::<u8>::new()]).is_err());
    assert!(Name::from_labels(vec![vec![b'x']; 128]).is_err());
    assert!(Name::from_labels(vec![vec![b'x'; 63]; 4]).is_err());

    let mut overlong = header(1, 0, 0, 0);
    for _ in 0..128 {
        overlong.extend_from_slice(&[1, b'x']);
    }
    overlong.extend_from_slice(&[0, 0, 12, 0, 1]);
    assert!(matches!(decode(&overlong), Err(Error::InvalidName(_))));
}

#[test]
fn all_sections_flags_classes_and_typed_records_roundtrip() {
    let answers = vec![
        record(RecordData::A(Ipv4Addr::new(192, 0, 2, 17))),
        record(RecordData::Aaaa(
            "2001:db8::17".parse::<Ipv6Addr>().unwrap(),
        )),
        record(RecordData::Ptr(name("Guest Room._sonos._tcp.local"))),
        record(RecordData::Cname(name("canonical.local"))),
        record(RecordData::Srv {
            priority: 3,
            weight: 7,
            port: 65_535,
            target: name("renderer.local"),
        }),
    ];
    let mut mx = record(RecordData::Mx {
        preference: 65_535,
        exchange: name("mail.example"),
    });
    mx.class = 3;
    mx.cache_flush = false;
    mx.ttl = u32::MAX;
    let message = Message {
        id: 0xcafe,
        flags: 0xfff3,
        questions: vec![Question {
            name: name("service.local"),
            qtype: 255,
            qclass: 1,
            unicast_response: true,
        }],
        answers,
        authorities: vec![
            record(RecordData::Soa {
                mname: name("ns.example"),
                rname: name(r"host\.master.example"),
                serial: u32::MAX,
                refresh: 3_600,
                retry: 600,
                expire: 86_400,
                minimum: 0,
            }),
            record(RecordData::Ns(name("ns.example"))),
        ],
        additionals: vec![
            mx,
            record(RecordData::Other {
                rr_type: 65_000,
                data: vec![0xc0, 0xff, 0, 0xff],
            }),
        ],
    };
    let bytes = encode(&message).unwrap();
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded, message);
    assert!(decoded.is_response());
    assert!(decoded.answers[0].cache_flush);
    assert_eq!(decoded.answers[0].class, 1);
    assert!(!decoded.additionals[0].cache_flush);
    assert_eq!(decoded.additionals[0].class, 3);
    assert_eq!(decoded.records().count(), 9);
    assert_eq!(
        &bytes[..12],
        &[0xca, 0xfe, 0xff, 0xf3, 0, 1, 0, 5, 0, 2, 0, 2]
    );
    assert_eq!(encode(&decoded).unwrap(), bytes);
    for end in 0..bytes.len() {
        assert!(decode(&bytes[..end]).is_err(), "truncated at {end}");
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(decode(&trailing).is_err());
}

#[test]
fn queries_are_deterministic_and_keep_the_requested_unicast_bit() {
    let service = name("_sonos._tcp.local");
    let mut expected = vec![0; 12];
    expected[5] = 1;
    expected.extend_from_slice(b"\x06_sonos\x04_tcp\x05local\0\0\x0c\0\x01");
    assert_eq!(query(&service, false).unwrap(), expected);
    assert_eq!(
        query(&service, false).unwrap(),
        query(&service, false).unwrap()
    );
    let mut unicast = expected;
    let class = unicast.len() - 2;
    unicast[class] = 0x80;
    assert_eq!(query(&service, true).unwrap(), unicast);
    let parsed = decode(&unicast).unwrap();
    assert!(!parsed.is_response());
    assert_eq!(parsed.questions[0].qclass, 1);
    assert!(parsed.questions[0].unicast_response);
    assert_eq!(parsed.questions[0].qtype, 12);
}

#[test]
fn compressed_suffixes_and_pointer_chains_keep_inline_positions() {
    let mut bytes = header(1, 2, 0, 0);
    question(&mut bytes, b"\x03foo\x05local\0");
    let rdata_start = bytes.len() + 12;
    let mut first = b"\x03bar".to_vec();
    first.extend_from_slice(&pointer(16));
    raw_record(&mut bytes, &pointer(12), 12, &first);
    raw_record(&mut bytes, &pointer(12), 5, &pointer(rdata_start));
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded.questions[0].name, name("foo.local"));
    assert_eq!(decoded.answers[0].name, name("foo.local"));
    assert_eq!(decoded.answers[0].data, RecordData::Ptr(name("bar.local")));
    assert_eq!(
        decoded.answers[1].data,
        RecordData::Cname(name("bar.local"))
    );
    assert_eq!(decode(&encode(&decoded).unwrap()).unwrap(), decoded);
}

#[test]
fn compressed_names_in_each_supported_rdata_can_point_outside_the_field() {
    let mut bytes = header(1, 6, 0, 0);
    question(&mut bytes, b"\x04host\x05local\0");
    for rr_type in [2, 5, 12] {
        raw_record(&mut bytes, &pointer(12), rr_type, &pointer(12));
    }
    let mut mx = 10_u16.to_be_bytes().to_vec();
    mx.extend_from_slice(&pointer(12));
    raw_record(&mut bytes, &pointer(12), 15, &mx);
    let mut srv = vec![0, 1, 0, 2, 0x1f, 0x90];
    srv.extend_from_slice(&pointer(12));
    raw_record(&mut bytes, &pointer(12), 33, &srv);
    let mut soa = [pointer(12), pointer(12)].concat();
    for number in [1_u32, 2, 3, 4, 5] {
        soa.extend_from_slice(&number.to_be_bytes());
    }
    raw_record(&mut bytes, &pointer(12), 6, &soa);
    let parsed = decode(&bytes).unwrap();
    assert_eq!(parsed.answers[0].data, RecordData::Ns(name("host.local")));
    assert_eq!(
        parsed.answers[3].data,
        RecordData::Mx {
            preference: 10,
            exchange: name("host.local")
        }
    );
    assert_eq!(
        parsed.answers[4].data,
        RecordData::Srv {
            priority: 1,
            weight: 2,
            port: 8080,
            target: name("host.local")
        }
    );
    assert_eq!(
        parsed.answers[5].data,
        RecordData::Soa {
            mname: name("host.local"),
            rname: name("host.local"),
            serial: 1,
            refresh: 2,
            retry: 3,
            expire: 4,
            minimum: 5,
        }
    );
    assert_eq!(decode(&encode(&parsed).unwrap()).unwrap(), parsed);
}

#[test]
fn malformed_compression_and_label_encodings_are_rejected() {
    for data in [
        vec![0xc0],
        vec![0xc0, 0xff],
        vec![0xc0, 12],
        vec![0xc0, 14, 0xc0, 12],
        vec![0x40, 0],
        vec![0x80, 0],
        vec![63, b'x'],
    ] {
        let mut bytes = header(1, 0, 0, 0);
        bytes.extend_from_slice(&data);
        assert!(decode(&bytes).is_err(), "{data:?}");
    }
}

#[test]
fn compression_work_is_bounded_even_for_acyclic_pointer_chains() {
    for questions in [33_u16, 34] {
        let mut bytes = header(questions, 0, 0, 0);
        let mut previous = bytes.len();
        question(&mut bytes, &[0]);
        for _ in 1..questions {
            let current = bytes.len();
            question(&mut bytes, &pointer(previous));
            previous = current;
        }
        let result = decode(&bytes);
        if questions == 33 {
            assert_eq!(result.unwrap().questions.len(), 33);
        } else {
            assert_eq!(result, Err(Error::TooManyPointers));
        }
    }
}

#[test]
fn rdata_lengths_are_exact_and_inline_names_cannot_spill_into_the_next_record() {
    for (rr_type, data) in [
        (1, vec![192, 0, 2]),
        (1, vec![192, 0, 2, 1, 2]),
        (28, vec![0; 15]),
        (28, vec![0; 17]),
        (2, vec![]),
        (5, vec![0, 0]),
        (12, vec![3]),
        (12, vec![0xc0]),
        (15, vec![0, 1]),
        (15, vec![0, 1, 0, 0]),
        (33, vec![0; 6]),
        (33, vec![0; 8]),
        (6, vec![0; 21]),
        (6, vec![0; 23]),
        (16, vec![3, b'a', b'b']),
    ] {
        let mut bytes = header(0, 2, 0, 0);
        raw_record(&mut bytes, &[0], rr_type, &data);
        raw_record(&mut bytes, &[0], 65_000, &[0; 32]);
        assert!(decode(&bytes).is_err(), "type {rr_type}, data {data:?}");
    }
    let mut bad_length = one_raw_record(1, &[192, 0, 2, 1]);
    bad_length[21..23].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(decode(&bad_length).is_err());
    let mut padded_pointer = header(1, 1, 0, 0);
    question(&mut padded_pointer, &[0]);
    raw_record(&mut padded_pointer, &[0], 12, &[0xc0, 12, 0]);
    assert!(decode(&padded_pointer).is_err());
}

#[test]
fn empty_txt_is_tolerated_on_input_but_encoder_requires_one_string() {
    // RFC 6763 section 6.1 requires tolerant input and forbids empty output.
    let received = decode(&one_raw_record(16, &[])).unwrap();
    assert_eq!(received.answers[0].data, RecordData::Txt(vec![]));
    assert!(matches!(
        encode(&received),
        Err(Error::InvalidRecord { rr_type: 16, .. })
    ));
    let legal = Message {
        answers: vec![record(RecordData::Txt(vec![vec![]]))],
        ..Message::default()
    };
    assert_eq!(decode(&encode(&legal).unwrap()).unwrap(), legal);
    let oversized = Message {
        answers: vec![record(RecordData::Txt(vec![vec![0; 256]]))],
        ..Message::default()
    };
    assert!(matches!(
        encode(&oversized),
        Err(Error::InvalidRecord { rr_type: 16, .. })
    ));
}

#[test]
fn count_limits_apply_across_sections_before_decoding_or_encoding() {
    let too_many_questions = u16::try_from(MAX_QUESTIONS + 1).unwrap();
    assert!(matches!(
        decode(&header(too_many_questions, 0, 0, 0)),
        Err(Error::TooManyQuestions)
    ));
    let max_records = u16::try_from(MAX_RECORDS).unwrap();
    for counts in [
        (max_records, 1, 0),
        (0, max_records, 1),
        (1, 0, max_records),
    ] {
        assert!(matches!(
            decode(&header(0, counts.0, counts.1, counts.2)),
            Err(Error::TooManyRecords)
        ));
    }
    let mut questions = Message {
        questions: vec![
            Question {
                name: name("."),
                qtype: 255,
                qclass: 1,
                unicast_response: false,
            };
            MAX_QUESTIONS
        ],
        ..Message::default()
    };
    assert_eq!(decode(&encode(&questions).unwrap()).unwrap(), questions);
    questions.questions.push(questions.questions[0].clone());
    assert!(matches!(encode(&questions), Err(Error::TooManyQuestions)));

    let small = Record {
        name: name("."),
        data: RecordData::Other {
            rr_type: 65_000,
            data: vec![],
        },
        ..record(RecordData::A(Ipv4Addr::UNSPECIFIED))
    };
    let mut records = Message {
        authorities: vec![small.clone(); MAX_RECORDS],
        ..Message::default()
    };
    assert_eq!(decode(&encode(&records).unwrap()).unwrap(), records);
    records.additionals.push(small);
    assert!(matches!(encode(&records), Err(Error::TooManyRecords)));
}

#[test]
fn full_size_messages_roundtrip_and_larger_messages_are_rejected() {
    let mut message = Message {
        answers: vec![Record {
            name: name("."),
            data: RecordData::Other {
                rr_type: 65_000,
                data: vec![0x80; MAX_MESSAGE_SIZE - 23],
            },
            ..record(RecordData::A(Ipv4Addr::UNSPECIFIED))
        }],
        ..Message::default()
    };
    let encoded = encode(&message).unwrap();
    assert_eq!(encoded.len(), MAX_MESSAGE_SIZE);
    assert_eq!(decode(&encoded).unwrap(), message);
    let mut larger = encoded;
    larger.push(0);
    assert!(matches!(decode(&larger), Err(Error::MessageTooLarge)));
    let RecordData::Other { data: bytes, .. } = &mut message.answers[0].data else {
        unreachable!()
    };
    bytes.push(0);
    assert!(matches!(encode(&message), Err(Error::MessageTooLarge)));
}

#[test]
fn known_record_types_cannot_bypass_typed_rdata_validation() {
    for rr_type in [1, 2, 5, 6, 12, 15, 16, 28, 33] {
        let message = Message {
            answers: vec![record(RecordData::Other {
                rr_type,
                data: vec![0],
            })],
            ..Message::default()
        };
        assert!(
            matches!(encode(&message), Err(Error::InvalidRecord { .. })),
            "type {rr_type}"
        );
    }
}
