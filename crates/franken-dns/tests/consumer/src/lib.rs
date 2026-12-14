#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    use franken_dns::{Browser, Event, Message, Name, Record, RecordData, decode, encode};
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
}
