#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    use franken_dns::{
        Browser, BrowserError, Discovery, Error, Event, Message, Name, Record, RecordData, decode,
        encode,
    };
    use std::net::Ipv4Addr;
    use std::time::Duration;

    #[test]
    fn a_non_sonos_consumer_controls_packets_scope_and_time() {
        let service = Name::from_dotted("_example._tcp.local").unwrap();
        let instance = Name::from_dotted("Printer._example._tcp.local").unwrap();
        let target = Name::from_dotted("printer.local").unwrap();
        let mut browser = Browser::new(service.clone());
        let outbound = browser.query(false).unwrap();
        let question = decode(&outbound).unwrap();
        assert_eq!(question.questions[0].name, service);
        assert_eq!(question.questions[0].qclass, 1);
        assert!(!question.questions[0].unicast_response);
        let response = encode(&Message {
            flags: 0x8400,
            answers: vec![Record {
                name: service,
                class: 1,
                cache_flush: false,
                ttl: 10,
                data: RecordData::Ptr(instance.clone()),
            }],
            additionals: vec![
                Record {
                    name: instance,
                    class: 1,
                    cache_flush: true,
                    ttl: 10,
                    data: RecordData::Srv {
                        priority: 0,
                        weight: 0,
                        port: 1234,
                        target: target.clone(),
                    },
                },
                Record {
                    name: target,
                    class: 1,
                    cache_flush: true,
                    ttl: 10,
                    data: RecordData::A(Ipv4Addr::new(192, 0, 2, 5)),
                },
            ],
            ..Message::default()
        })
        .unwrap();
        let events = browser
            .ingest(7, &response, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(events.as_slice(), [Event::Added { service, .. }] if service.scope == 7));
        assert_eq!(browser.next_expiry(), Some(Duration::from_secs(11)));
        assert!(matches!(
            browser.advance(Duration::from_secs(11)).unwrap().as_slice(),
            [Event::Removed { .. }]
        ));
        assert_eq!(browser.services().len(), 0);
    }

    #[test]
    fn standalone_consumer_verifies_cycle_rejection_and_deterministic_lifecycle() {
        let cyclic = [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1];
        assert_eq!(decode(&cyclic), Err(Error::CompressionLoop));

        let service = Name::from_dotted("_net10._tcp.local").unwrap();
        let instance = Name::from_dotted("Host._net10._tcp.local").unwrap();
        let target = Name::from_dotted("host.local").unwrap();
        let mut discovery = Discovery::new(service.clone());
        let initial = discovery.add_scope(3, Duration::ZERO).unwrap();
        assert_eq!(initial.queries.len(), 1);
        assert_eq!(
            decode(&initial.queries[0].bytes).unwrap().questions[0].name,
            service
        );

        let announce = encode(&Message {
            flags: 0x8400,
            answers: vec![Record {
                name: service.clone(),
                class: 1,
                cache_flush: false,
                ttl: 6,
                data: RecordData::Ptr(instance.clone()),
            }],
            additionals: vec![
                Record {
                    name: instance.clone(),
                    class: 1,
                    cache_flush: true,
                    ttl: 6,
                    data: RecordData::Srv {
                        priority: 0,
                        weight: 0,
                        port: 5353,
                        target: target.clone(),
                    },
                },
                Record {
                    name: target,
                    class: 1,
                    cache_flush: true,
                    ttl: 6,
                    data: RecordData::A(Ipv4Addr::new(192, 0, 2, 9)),
                },
            ],
            ..Message::default()
        })
        .unwrap();
        let added = discovery
            .ingest(3, &announce, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(added.events.as_slice(), [Event::Added { .. }]));
        // Duplicate refresh produces no spurious event.
        assert!(
            discovery
                .ingest(3, &announce, Duration::from_secs(2))
                .unwrap()
                .events
                .is_empty()
        );
        // Invalid RDATA length and truncated record fail atomically without mutating cache.
        let bad_len = [
            0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 3, 192, 0, 2,
        ];
        let truncated = [
            0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0,
        ];
        assert!(matches!(
            discovery.ingest(3, &bad_len, Duration::from_secs(3)),
            Err(BrowserError::Wire(Error::InvalidRecord { rr_type: 1, .. }))
        ));
        assert!(matches!(
            discovery.ingest(3, &truncated, Duration::from_secs(3)),
            Err(BrowserError::Wire(Error::Truncated(_)))
        ));
        // Goodbye withdraws after RFC 6762 1s grace.
        let goodbye = encode(&Message {
            flags: 0x8400,
            answers: vec![Record {
                name: service,
                class: 1,
                cache_flush: false,
                ttl: 0,
                data: RecordData::Ptr(instance),
            }],
            ..Message::default()
        })
        .unwrap();
        assert!(
            discovery
                .ingest(3, &goodbye, Duration::from_secs(4))
                .unwrap()
                .events
                .is_empty()
        );
        let removed = discovery.poll(Duration::from_secs(5)).unwrap();
        assert!(matches!(removed.events.as_slice(), [Event::Removed { .. }]));
        assert_eq!(discovery.services().count(), 0);
    }
}
