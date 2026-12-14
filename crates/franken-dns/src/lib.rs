//! DNS messages without a network runtime or product-specific device model.
//!
//! Callers supply wire bytes to [`decode`] and choose how to transmit the
//! bytes returned by [`encode`]. This crate does not create sockets, read the
//! system clock, discover interfaces, or spawn workers. Names and TXT values
//! preserve their original bytes; decoding never substitutes Unicode replacement
//! characters. Encoding is deliberately uncompressed, making its output stable
//! and its bounds independent of a compression dictionary.
//!
//! See [`dns`] for packet limits and the treatment of unknown record types.

#![forbid(unsafe_code)]

mod browser;
pub mod dns;

pub use browser::{
    Browser, BrowserError, BrowserLimits, Discovery, DiscoveryUpdate, Endpoint, Event, Query,
    Service,
};

pub use dns::{
    CLASS_IN, Error, MAX_MESSAGE_SIZE, MAX_NAME_WIRE, MAX_POINTER_HOPS, MAX_QUESTIONS, MAX_RECORDS,
    Message, Name, Question, Record, RecordData, TYPE_A, TYPE_AAAA, TYPE_CNAME, TYPE_DNAME,
    TYPE_MX, TYPE_NS, TYPE_OPT, TYPE_PTR, TYPE_SIG, TYPE_SOA, TYPE_SRV, TYPE_TKEY, TYPE_TSIG,
    TYPE_TXT, decode, encode,
};

/// Build a PTR service question without choosing a socket, link, or runtime.
pub fn query(service: &Name, unicast_response: bool) -> Result<Vec<u8>, Error> {
    encode(&Message {
        questions: vec![Question {
            name: service.clone(),
            qtype: TYPE_PTR,
            qclass: CLASS_IN,
            unicast_response,
        }],
        ..Message::default()
    })
}
