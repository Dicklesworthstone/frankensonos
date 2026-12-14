//! Bounded DNS wire encoding and decoding (RFC 1035, RFC 3596 and RFC 6762).
//!
//! Packets contain at most [`MAX_MESSAGE_SIZE`] octets, [`MAX_QUESTIONS`]
//! questions and [`MAX_RECORDS`] resource records across all sections. Expanded
//! names include their terminating root in the 255-octet bound; each compressed
//! name may traverse at most [`MAX_POINTER_HOPS`] pointers. Cycles, out-of-packet
//! pointers, truncated fields, invalid typed RDATA lengths and trailing bytes
//! are rejected. Pointer targets remain packet-relative inside PTR/SRV RDATA,
//! while the RDATA's own encoded bytes must fit its declared length exactly.
//!
//! The codec preserves all header flags, section boundaries, classes, mDNS QU
//! and cache-flush bits, SRV priorities/weights, name labels and TXT bytes.
//! [`RecordData::Other`] retains unsupported RDATA *verbatim*. Unknown types
//! must not contain DNS compression pointers (RFC 3597). Encoding rejects
//! opaque legacy types that can contain compressed names; those bytes need
//! interpretation against the original packet. A, AAAA, NS, CNAME, SOA, PTR,
//! MX, TXT, SRV and DNAME are decoded into relocatable typed records.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::net::{Ipv4Addr, Ipv6Addr};

pub const TYPE_A: u16 = 1;
pub const TYPE_NS: u16 = 2;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_SOA: u16 = 6;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_MX: u16 = 15;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_SIG: u16 = 24;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
pub const TYPE_DNAME: u16 = 39;
pub const TYPE_OPT: u16 = 41;
pub const TYPE_TKEY: u16 = 249;
pub const TYPE_TSIG: u16 = 250;
pub const CLASS_IN: u16 = 1;

/// Maximum length of a DNS message, excluding any transport length prefix.
pub const MAX_MESSAGE_SIZE: usize = 65_535;
pub const MAX_QUESTIONS: usize = 256;
/// Combined answer, authority and additional record count.
pub const MAX_RECORDS: usize = 4_096;
pub const MAX_POINTER_HOPS: usize = 32;
/// Expanded wire length, including label-length octets and the final root.
pub const MAX_NAME_WIRE: usize = 255;

/// A malformed packet or an object outside the codec's declared bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    MessageTooLarge,
    TooManyQuestions,
    TooManyRecords,
    Truncated(&'static str),
    InvalidName(&'static str),
    CompressionLoop,
    TooManyPointers,
    PointerOutOfBounds,
    InvalidRecord { rr_type: u16, detail: &'static str },
    InvalidClass(u16),
    TrailingData,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MessageTooLarge => write!(f, "DNS message exceeds {MAX_MESSAGE_SIZE} octets"),
            Self::TooManyQuestions => write!(f, "DNS message exceeds {MAX_QUESTIONS} questions"),
            Self::TooManyRecords => write!(f, "DNS message exceeds {MAX_RECORDS} records"),
            Self::Truncated(field) => write!(f, "truncated DNS {field}"),
            Self::InvalidName(detail) => write!(f, "invalid DNS name: {detail}"),
            Self::CompressionLoop => f.write_str("cyclic DNS name compression"),
            Self::TooManyPointers => {
                write!(
                    f,
                    "DNS name exceeds {MAX_POINTER_HOPS} compression pointers"
                )
            }
            Self::PointerOutOfBounds => {
                f.write_str("DNS compression pointer is outside the packet")
            }
            Self::InvalidRecord { rr_type, detail } => {
                write!(f, "invalid DNS record type {rr_type}: {detail}")
            }
            Self::InvalidClass(class) => {
                write!(f, "DNS class {class} includes a separate mDNS flag")
            }
            Self::TrailingData => f.write_str("bytes remain after the declared DNS sections"),
        }
    }
}

impl std::error::Error for Error {}

/// A DNS name as original, uninterpreted labels. The root has no labels.
///
/// Comparison, ordering and hashing fold ASCII letter case inside each label.
/// Original case and every other octet remain available through [`Self::labels`].
/// This avoids confusing a literal dot inside one label with a label separator.
#[derive(Debug, Clone, Default)]
pub struct Name {
    labels: Vec<Vec<u8>>,
}

impl Name {
    #[must_use]
    pub fn root() -> Self {
        Self::default()
    }

    /// Construct a UTF-8 dotted name. A single final dot is optional; `""`
    /// and `"."` name the root. This convenience function does not interpret
    /// backslash escapes. Use [`Self::from_labels`] for arbitrary label bytes.
    pub fn from_dotted(name: &str) -> Result<Self, Error> {
        if name.is_empty() || name == "." {
            return Ok(Self::root());
        }
        Self::from_labels(name.strip_suffix('.').unwrap_or(name).split('.'))
    }

    pub fn from_labels<I, B>(labels: I) -> Result<Self, Error>
    where
        I: IntoIterator<Item = B>,
        B: AsRef<[u8]>,
    {
        let mut owned = Vec::new();
        let mut wire_len = 1;
        for label in labels {
            let label = label.as_ref();
            if label.is_empty() || label.len() > 63 {
                return Err(Error::InvalidName("a label must contain 1 to 63 octets"));
            }
            wire_len += 1 + label.len();
            if wire_len > MAX_NAME_WIRE {
                return Err(Error::InvalidName("expanded name exceeds 255 octets"));
            }
            owned.push(label.to_vec());
        }
        Ok(Self { labels: owned })
    }

    #[must_use]
    pub fn labels(&self) -> &[Vec<u8>] {
        &self.labels
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.labels.is_empty()
    }

    /// A plain dotted UTF-8 name, without a final root dot. Returns `None`
    /// if a label contains a dot, backslash, control character or invalid UTF-8.
    /// [`fmt::Display`] remains safe to use for every possible DNS name.
    #[must_use]
    pub fn to_dotted(&self) -> Option<String> {
        let labels: Option<Vec<&str>> = self
            .labels
            .iter()
            .map(|label| {
                let text = std::str::from_utf8(label).ok()?;
                (!text
                    .chars()
                    .any(|c| c == '.' || c == '\\' || c.is_control()))
                .then_some(text)
            })
            .collect();
        labels.map(|labels| labels.join("."))
    }

    /// Compare a suffix on whole labels, using DNS's ASCII case folding.
    #[must_use]
    pub fn ends_with(&self, suffix: &Self) -> bool {
        self.labels.len() >= suffix.labels.len()
            && self.labels[self.labels.len() - suffix.labels.len()..]
                .iter()
                .zip(&suffix.labels)
                .all(|(left, right)| left.eq_ignore_ascii_case(right))
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.labels.len() == other.labels.len()
            && self
                .labels
                .iter()
                .zip(&other.labels)
                .all(|(left, right)| left.eq_ignore_ascii_case(right))
    }
}

/// Parse the reversible escaped representation produced by [`fmt::Display`].
/// Decimal escapes encode exactly one octet; an escaped dot remains inside
/// its label. [`Name::from_dotted`] keeps its existing unescaped semantics.
impl std::str::FromStr for Name {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() || text == "." {
            return Ok(Self::root());
        }
        let bytes = text.as_bytes();
        let mut labels = Vec::new();
        let mut label = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            match bytes[pos] {
                b'.' => {
                    if label.is_empty() {
                        return Err(Error::InvalidName("empty label"));
                    }
                    labels.push(std::mem::take(&mut label));
                    pos += 1;
                }
                b'\\' => {
                    pos += 1;
                    let Some(&escaped) = bytes.get(pos) else {
                        return Err(Error::InvalidName("unfinished name escape"));
                    };
                    if escaped.is_ascii_digit() {
                        let digits = bytes
                            .get(pos..pos + 3)
                            .ok_or(Error::InvalidName("short decimal escape"))?;
                        if !digits.iter().all(u8::is_ascii_digit) {
                            return Err(Error::InvalidName("bad decimal escape"));
                        }
                        let value = u16::from(digits[0] - b'0') * 100
                            + u16::from(digits[1] - b'0') * 10
                            + u16::from(digits[2] - b'0');
                        label.push(
                            u8::try_from(value)
                                .map_err(|_| Error::InvalidName("decimal escape exceeds 255"))?,
                        );
                        pos += 3;
                    } else {
                        label.push(escaped);
                        pos += 1;
                    }
                }
                byte => {
                    label.push(byte);
                    pos += 1;
                }
            }
            if label.len() > 63 || labels.len() > MAX_NAME_WIRE / 2 {
                return Err(Error::InvalidName("name too long"));
            }
        }
        if !label.is_empty() {
            labels.push(label);
        }
        Self::from_labels(labels)
    }
}

impl Eq for Name {}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Self) -> Ordering {
        for (left, right) in self.labels.iter().zip(&other.labels) {
            let order = left
                .iter()
                .map(u8::to_ascii_lowercase)
                .cmp(right.iter().map(u8::to_ascii_lowercase));
            if order != Ordering::Equal {
                return order;
            }
        }
        self.labels.len().cmp(&other.labels.len())
    }
}

impl Hash for Name {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.labels.len().hash(state);
        for label in &self.labels {
            label.len().hash(state);
            for byte in label {
                byte.to_ascii_lowercase().hash(state);
            }
        }
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_root() {
            return f.write_str(".");
        }
        for (index, label) in self.labels.iter().enumerate() {
            if index != 0 {
                f.write_str(".")?;
            }
            for &byte in label {
                match byte {
                    b'.' | b'\\' => write!(f, "\\{}", char::from(byte))?,
                    b'!'..=b'~' => write!(f, "{}", char::from(byte))?,
                    _ => write!(f, "\\{byte:03}")?,
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub name: Name,
    pub qtype: u16,
    /// The lower 15 bits of QCLASS; the mDNS QU bit is separate.
    pub qclass: u16,
    pub unicast_response: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ns(Name),
    Cname(Name),
    Dname(Name),
    Ptr(Name),
    Mx {
        preference: u16,
        exchange: Name,
    },
    Soa {
        mname: Name,
        rname: Name,
        serial: u32,
        refresh: u32,
        retry: u32,
        expire: u32,
        minimum: u32,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: Name,
    },
    Txt(Vec<Vec<u8>>),
    /// Uninterpreted RDATA. Encoding rejects legacy compressed name-bearing
    /// types and known typed codes; use their typed variants where supported.
    Other {
        rr_type: u16,
        data: Vec<u8>,
    },
}

impl RecordData {
    #[must_use]
    pub fn rr_type(&self) -> u16 {
        match self {
            Self::A(_) => TYPE_A,
            Self::Aaaa(_) => TYPE_AAAA,
            Self::Ns(_) => TYPE_NS,
            Self::Cname(_) => TYPE_CNAME,
            Self::Dname(_) => TYPE_DNAME,
            Self::Ptr(_) => TYPE_PTR,
            Self::Mx { .. } => TYPE_MX,
            Self::Soa { .. } => TYPE_SOA,
            Self::Srv { .. } => TYPE_SRV,
            Self::Txt(_) => TYPE_TXT,
            Self::Other { rr_type, .. } => *rr_type,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    /// The lower 15 bits of CLASS; the mDNS cache-flush bit is separate.
    /// OPT, TKEY, TSIG and SIG retain all 16 bits and have no cache-flush bit.
    pub class: u16,
    pub cache_flush: bool,
    pub ttl: u32,
    pub data: RecordData,
}

impl Record {
    #[must_use]
    pub fn rr_type(&self) -> u16 {
        self.data.rr_type()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authorities: Vec<Record>,
    pub additionals: Vec<Record>,
}

impl Message {
    #[must_use]
    pub fn is_response(&self) -> bool {
        self.flags & 0x8000 != 0
    }

    /// Resource records in wire-section order, without losing their sections.
    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.answers
            .iter()
            .chain(&self.authorities)
            .chain(&self.additionals)
    }
}

fn take<'a>(
    bytes: &'a [u8],
    position: &mut usize,
    length: usize,
    end: usize,
    field: &'static str,
) -> Result<&'a [u8], Error> {
    let next = position
        .checked_add(length)
        .filter(|next| *next <= end)
        .ok_or(Error::Truncated(field))?;
    let data = bytes.get(*position..next).ok_or(Error::Truncated(field))?;
    *position = next;
    Ok(data)
}

fn read_u16(bytes: &[u8], position: &mut usize, end: usize) -> Result<u16, Error> {
    let data = take(bytes, position, 2, end, "u16")?;
    Ok(u16::from_be_bytes([data[0], data[1]]))
}

fn read_u32(bytes: &[u8], position: &mut usize, end: usize) -> Result<u32, Error> {
    let data = take(bytes, position, 4, end, "u32")?;
    Ok(u32::from_be_bytes([data[0], data[1], data[2], data[3]]))
}

fn read_name(bytes: &[u8], position: &mut usize, end: usize) -> Result<Name, Error> {
    let mut cursor = *position;
    let mut continuation = None;
    let mut targets = [0; MAX_POINTER_HOPS];
    let mut hops = 0;
    let mut labels = Vec::new();
    let mut expanded = 1;
    loop {
        // Only bytes reached through a pointer may leave the name's original
        // field. An uncompressed RDATA name cannot consume the next record.
        let limit = if continuation.is_some() {
            bytes.len()
        } else {
            end
        };
        let byte = take(bytes, &mut cursor, 1, limit, "name")?[0];
        if byte == 0 {
            *position = continuation.unwrap_or(cursor);
            return Ok(Name { labels });
        }
        if byte & 0xc0 == 0xc0 {
            let low = take(bytes, &mut cursor, 1, limit, "compression pointer")?[0];
            let target = (usize::from(byte & 0x3f) << 8) | usize::from(low);
            if target >= bytes.len() {
                return Err(Error::PointerOutOfBounds);
            }
            if targets[..hops].contains(&target) {
                return Err(Error::CompressionLoop);
            }
            if hops == MAX_POINTER_HOPS {
                return Err(Error::TooManyPointers);
            }
            targets[hops] = target;
            hops += 1;
            continuation.get_or_insert(cursor);
            cursor = target;
            continue;
        }
        if byte & 0xc0 != 0 {
            return Err(Error::InvalidName("reserved label-length bits"));
        }
        let length = usize::from(byte);
        expanded += 1 + length;
        if expanded > MAX_NAME_WIRE {
            return Err(Error::InvalidName("expanded name exceeds 255 octets"));
        }
        labels.push(take(bytes, &mut cursor, length, limit, "label")?.to_vec());
    }
}

fn invalid_record(rr_type: u16, detail: &'static str) -> Error {
    Error::InvalidRecord { rr_type, detail }
}

fn uses_cache_flush(rr_type: u16) -> bool {
    !matches!(rr_type, TYPE_OPT | TYPE_TKEY | TYPE_TSIG | TYPE_SIG)
}

fn read_record(bytes: &[u8], position: &mut usize) -> Result<Record, Error> {
    let end = bytes.len();
    let name = read_name(bytes, position, end)?;
    let rr_type = read_u16(bytes, position, end)?;
    let class = read_u16(bytes, position, end)?;
    let ttl = read_u32(bytes, position, end)?;
    let length = usize::from(read_u16(bytes, position, end)?);
    let rdata_end = position
        .checked_add(length)
        .filter(|next| *next <= end)
        .ok_or(Error::Truncated("RDATA"))?;
    let data = match rr_type {
        TYPE_A => {
            if length != 4 {
                return Err(invalid_record(rr_type, "A requires four octets"));
            }
            let data = take(bytes, position, 4, rdata_end, "A address")?;
            RecordData::A(Ipv4Addr::new(data[0], data[1], data[2], data[3]))
        }
        TYPE_AAAA => {
            if length != 16 {
                return Err(invalid_record(rr_type, "AAAA requires sixteen octets"));
            }
            let mut address = [0; 16];
            address.copy_from_slice(take(bytes, position, 16, rdata_end, "AAAA address")?);
            RecordData::Aaaa(Ipv6Addr::from(address))
        }
        TYPE_NS => RecordData::Ns(read_name(bytes, position, rdata_end)?),
        TYPE_CNAME => RecordData::Cname(read_name(bytes, position, rdata_end)?),
        TYPE_DNAME => RecordData::Dname(read_name(bytes, position, rdata_end)?),
        TYPE_PTR => RecordData::Ptr(read_name(bytes, position, rdata_end)?),
        TYPE_MX => RecordData::Mx {
            preference: read_u16(bytes, position, rdata_end)?,
            exchange: read_name(bytes, position, rdata_end)?,
        },
        TYPE_SOA => RecordData::Soa {
            mname: read_name(bytes, position, rdata_end)?,
            rname: read_name(bytes, position, rdata_end)?,
            serial: read_u32(bytes, position, rdata_end)?,
            refresh: read_u32(bytes, position, rdata_end)?,
            retry: read_u32(bytes, position, rdata_end)?,
            expire: read_u32(bytes, position, rdata_end)?,
            minimum: read_u32(bytes, position, rdata_end)?,
        },
        TYPE_SRV => RecordData::Srv {
            priority: read_u16(bytes, position, rdata_end)?,
            weight: read_u16(bytes, position, rdata_end)?,
            port: read_u16(bytes, position, rdata_end)?,
            target: read_name(bytes, position, rdata_end)?,
        },
        TYPE_TXT => {
            let mut values = Vec::new();
            while *position < rdata_end {
                let length = usize::from(take(bytes, position, 1, rdata_end, "TXT length")?[0]);
                values.push(take(bytes, position, length, rdata_end, "TXT value")?.to_vec());
            }
            RecordData::Txt(values)
        }
        _ => RecordData::Other {
            rr_type,
            data: take(bytes, position, length, rdata_end, "opaque RDATA")?.to_vec(),
        },
    };
    if *position != rdata_end {
        return Err(invalid_record(rr_type, "RDATA length mismatch"));
    }
    Ok(Record {
        name,
        class: if uses_cache_flush(rr_type) {
            class & 0x7fff
        } else {
            class
        },
        cache_flush: uses_cache_flush(rr_type) && class & 0x8000 != 0,
        ttl,
        data,
    })
}

/// Decode one complete DNS message. No network or system state is consulted.
pub fn decode(bytes: &[u8]) -> Result<Message, Error> {
    if bytes.len() > MAX_MESSAGE_SIZE {
        return Err(Error::MessageTooLarge);
    }
    if bytes.len() < 12 {
        return Err(Error::Truncated("header"));
    }
    let mut position = 0;
    let end = bytes.len();
    let id = read_u16(bytes, &mut position, end)?;
    let flags = read_u16(bytes, &mut position, end)?;
    let question_count = usize::from(read_u16(bytes, &mut position, end)?);
    let answer_count = usize::from(read_u16(bytes, &mut position, end)?);
    let authority_count = usize::from(read_u16(bytes, &mut position, end)?);
    let additional_count = usize::from(read_u16(bytes, &mut position, end)?);
    if question_count > MAX_QUESTIONS {
        return Err(Error::TooManyQuestions);
    }
    if answer_count + authority_count + additional_count > MAX_RECORDS {
        return Err(Error::TooManyRecords);
    }
    let mut message = Message {
        id,
        flags,
        questions: Vec::with_capacity(question_count.min((end - position) / 5)),
        ..Message::default()
    };
    for _ in 0..question_count {
        let name = read_name(bytes, &mut position, end)?;
        let qtype = read_u16(bytes, &mut position, end)?;
        let class = read_u16(bytes, &mut position, end)?;
        message.questions.push(Question {
            name,
            qtype,
            qclass: class & 0x7fff,
            unicast_response: class & 0x8000 != 0,
        });
    }
    for (count, section) in [
        (answer_count, &mut message.answers),
        (authority_count, &mut message.authorities),
        (additional_count, &mut message.additionals),
    ] {
        section.reserve(count.min((end - position) / 11));
        for _ in 0..count {
            section.push(read_record(bytes, &mut position)?);
        }
    }
    if position != end {
        return Err(Error::TrailingData);
    }
    Ok(message)
}

fn append(output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() > MAX_MESSAGE_SIZE.saturating_sub(output.len()) {
        return Err(Error::MessageTooLarge);
    }
    output.extend_from_slice(bytes);
    Ok(())
}

fn write_name(output: &mut Vec<u8>, name: &Name) -> Result<(), Error> {
    for label in &name.labels {
        // Name construction and decoding enforce the 63-octet label bound.
        append(output, &[u8::try_from(label.len()).expect("bounded label")])?;
        append(output, label)?;
    }
    append(output, &[0])
}

fn wire_class(class: u16, flag: bool) -> Result<[u8; 2], Error> {
    if class & 0x8000 != 0 {
        return Err(Error::InvalidClass(class));
    }
    Ok((class | if flag { 0x8000 } else { 0 }).to_be_bytes())
}

fn wire_record_class(record: &Record) -> Result<[u8; 2], Error> {
    let rr_type = record.rr_type();
    if uses_cache_flush(rr_type) {
        return wire_class(record.class, record.cache_flush);
    }
    if record.cache_flush {
        return Err(invalid_record(
            rr_type,
            "pseudo-records do not carry a cache-flush bit",
        ));
    }
    Ok(record.class.to_be_bytes())
}

fn write_record(output: &mut Vec<u8>, record: &Record) -> Result<(), Error> {
    let class = wire_record_class(record)?;
    write_name(output, &record.name)?;
    append(output, &record.rr_type().to_be_bytes())?;
    append(output, &class)?;
    append(output, &record.ttl.to_be_bytes())?;
    let length_at = output.len();
    append(output, &[0, 0])?;
    let start = output.len();
    match &record.data {
        RecordData::A(address) => append(output, &address.octets())?,
        RecordData::Aaaa(address) => append(output, &address.octets())?,
        RecordData::Ns(name)
        | RecordData::Cname(name)
        | RecordData::Dname(name)
        | RecordData::Ptr(name) => write_name(output, name)?,
        RecordData::Mx {
            preference,
            exchange,
        } => {
            append(output, &preference.to_be_bytes())?;
            write_name(output, exchange)?;
        }
        RecordData::Soa {
            mname,
            rname,
            serial,
            refresh,
            retry,
            expire,
            minimum,
        } => {
            write_name(output, mname)?;
            write_name(output, rname)?;
            for value in [serial, refresh, retry, expire, minimum] {
                append(output, &value.to_be_bytes())?;
            }
        }
        RecordData::Srv {
            priority,
            weight,
            port,
            target,
        } => {
            append(output, &priority.to_be_bytes())?;
            append(output, &weight.to_be_bytes())?;
            append(output, &port.to_be_bytes())?;
            write_name(output, target)?;
        }
        RecordData::Txt(values) => {
            // RFC 6763 section 6.1: tolerate zero-length TXT on input, but
            // emit at least one character-string (which may itself be empty).
            if values.is_empty() {
                return Err(invalid_record(TYPE_TXT, "TXT requires at least one string"));
            }
            for value in values {
                let length = u8::try_from(value.len())
                    .map_err(|_| invalid_record(TYPE_TXT, "TXT value exceeds 255 octets"))?;
                append(output, &[length])?;
                append(output, value)?;
            }
        }
        RecordData::Other { rr_type, data } => {
            if matches!(
                *rr_type,
                TYPE_A
                    | TYPE_AAAA
                    | TYPE_NS
                    | TYPE_CNAME
                    | TYPE_DNAME
                    | TYPE_PTR
                    | TYPE_MX
                    | TYPE_SOA
                    | TYPE_SRV
                    | TYPE_TXT
            ) {
                return Err(invalid_record(*rr_type, "use the typed RDATA variant"));
            }
            // Legacy records and mDNS's additional compressed-name types
            // (RFC 6762 section 18.14) may refer to offsets in the input.
            if matches!(
                *rr_type,
                3 | 4 | 7 | 8 | 9 | 14 | 17 | 18 | 21 | TYPE_SIG | 26 | 30 | 35 | 36 | 47
            ) {
                return Err(invalid_record(
                    *rr_type,
                    "opaque legacy names cannot be relocated",
                ));
            }
            append(output, data)?;
        }
    }
    let length = u16::try_from(output.len() - start).map_err(|_| Error::MessageTooLarge)?;
    output[length_at..length_at + 2].copy_from_slice(&length.to_be_bytes());
    Ok(())
}

/// Encode a DNS message without compression or a transport length prefix.
///
/// This preserves wire semantics for every typed RDATA variant. Opaque RDATA
/// must already be independent of packet offsets; see [`RecordData::Other`].
pub fn encode(message: &Message) -> Result<Vec<u8>, Error> {
    if message.questions.len() > MAX_QUESTIONS {
        return Err(Error::TooManyQuestions);
    }
    if message
        .answers
        .len()
        .saturating_add(message.authorities.len())
        .saturating_add(message.additionals.len())
        > MAX_RECORDS
    {
        return Err(Error::TooManyRecords);
    }
    let mut output = Vec::with_capacity(512);
    append(&mut output, &message.id.to_be_bytes())?;
    append(&mut output, &message.flags.to_be_bytes())?;
    for count in [
        message.questions.len(),
        message.answers.len(),
        message.authorities.len(),
        message.additionals.len(),
    ] {
        append(
            &mut output,
            &u16::try_from(count)
                .expect("bounded section count")
                .to_be_bytes(),
        )?;
    }
    for question in &message.questions {
        write_name(&mut output, &question.name)?;
        append(&mut output, &question.qtype.to_be_bytes())?;
        append(
            &mut output,
            &wire_class(question.qclass, question.unicast_response)?,
        )?;
    }
    for record in message.records() {
        write_record(&mut output, record)?;
    }
    Ok(output)
}
