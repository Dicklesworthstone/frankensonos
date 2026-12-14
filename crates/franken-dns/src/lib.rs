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

pub mod dns;

pub use dns::{
    CLASS_IN, Error, MAX_MESSAGE_SIZE, MAX_NAME_WIRE, MAX_POINTER_HOPS, MAX_QUESTIONS, MAX_RECORDS,
    Message, Name, Question, Record, RecordData, TYPE_A, TYPE_AAAA, TYPE_CNAME, TYPE_DNAME,
    TYPE_MX, TYPE_NS, TYPE_PTR, TYPE_SOA, TYPE_SRV, TYPE_TXT, decode, encode,
};
