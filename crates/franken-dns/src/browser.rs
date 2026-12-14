use self::BrowserError as Error;
use crate::{MAX_RECORDS, Name, Record, RecordData, decode, query};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

mod discovery;
pub use discovery::{Discovery, DiscoveryUpdate, Query};

const MAX_SCOPES: usize = 256;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const GRACE: Duration = Duration::from_secs(1);

/// Wire failures retain the codec's original error. Browser limits and caller
/// time validation are separate from the upstream DNS packet contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserError {
    Wire(crate::Error),
    Limit(&'static str),
    TimeWentBackwards,
    UnknownScope(u64),
}

impl From<crate::Error> for BrowserError {
    fn from(error: crate::Error) -> Self {
        Self::Wire(error)
    }
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wire(error) => std::fmt::Display::fmt(error, formatter),
            Self::Limit(reason) => write!(formatter, "mDNS browser limit: {reason}"),
            Self::TimeWentBackwards => formatter.write_str("mDNS time went backwards"),
            Self::UnknownScope(scope) => {
                write!(formatter, "unregistered mDNS discovery scope {scope}")
            }
        }
    }
}

impl std::error::Error for BrowserError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Wire(error) => Some(error),
            _ => None,
        }
    }
}

/// Cache limits may be lowered to suit a caller, but never exceed the hard
/// bounds. Bytes count uncompressed retained DNS payload; resolved snapshots
/// have the same separate byte budget to bound address fan-out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserLimits {
    pub max_scopes: usize,
    pub max_records: usize,
    pub max_bytes: usize,
}

impl Default for BrowserLimits {
    fn default() -> Self {
        Self {
            max_scopes: 64,
            max_records: MAX_RECORDS,
            max_bytes: MAX_BYTES,
        }
    }
}

/// An SRV endpoint and its currently live addresses on the service's scope.
/// All endpoints are returned; priority/weight selection belongs to the caller.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Endpoint {
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    pub target: Name,
    pub addresses: Vec<IpAddr>,
}

/// A complete PTR + SRV + address observation. TXT is optional and binary.
/// Multiple TXT records remain separate during cache-flush grace periods;
/// character-string ordering within each TXT record is preserved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub scope: u64,
    pub instance: Name,
    pub endpoints: Vec<Endpoint>,
    pub txt_records: Vec<Vec<Vec<u8>>>,
}

/// `at` is the caller's accepted observation time, including when an `advance`
/// discovers an expiry after its deadline. Changed carries the new snapshot;
/// Removed carries the last complete snapshot. Identity is (scope, instance).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Added { at: Duration, service: Service },
    Changed { at: Duration, service: Service },
    Removed { at: Duration, service: Service },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rrset {
    name: Name,
    class: u16,
    rr_type: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    set: Rrset,
    data: RecordData,
}

#[derive(Clone, Debug)]
struct Cached {
    received_at: Duration,
    received_order: u64,
    expires_at: Duration,
    refresh_due: Duration,
    refresh_interval: Duration,
    bytes: usize,
}

struct Incoming {
    ttl: u32,
    flush: bool,
    bytes: usize,
    order: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Identity {
    scope: u64,
    instance: Name,
}

type Cache = BTreeMap<u64, BTreeMap<CacheKey, Cached>>;
type Services = BTreeMap<Identity, Service>;

/// A caller-driven DNS-SD browser with no clocks, tasks, sockets, or runtime.
///
/// The caller assigns a different scope to each link and supplies monotonically
/// increasing elapsed time. Only IN PTR/SRV/TXT/A/AAAA records in successful,
/// untruncated standard responses enter the cache. Query known answers and
/// unsupported record types never become discovery observations.
///
/// Every packet is completely parsed and staged before acceptance. Parse,
/// resource-limit, time, or overflow failures leave records, services, receipt
/// ordering, and the last accepted time unchanged. Limits reject whole packets rather
/// than silently evicting an unrelated live service.
#[derive(Clone, Debug)]
pub struct Browser {
    service_type: Name,
    limits: BrowserLimits,
    now: Option<Duration>,
    next_order: u64,
    cache: Cache,
    published: Services,
}

impl Browser {
    #[must_use]
    pub fn new(service_type: Name) -> Self {
        Self {
            service_type,
            limits: BrowserLimits::default(),
            now: None,
            next_order: 0,
            cache: BTreeMap::new(),
            published: BTreeMap::new(),
        }
    }

    pub fn with_limits(service_type: Name, limits: BrowserLimits) -> Result<Self, Error> {
        if !(1..=MAX_SCOPES).contains(&limits.max_scopes)
            || !(1..=MAX_RECORDS).contains(&limits.max_records)
            || !(1..=MAX_BYTES).contains(&limits.max_bytes)
        {
            return Err(Error::Limit("invalid browser limits"));
        }
        Ok(Self {
            limits,
            ..Self::new(service_type)
        })
    }

    /// Serialize a PTR question for the configured service. The caller chooses
    /// whether to request a unicast reply and owns sending/repeating the query.
    pub fn query(&self, unicast_response: bool) -> Result<Vec<u8>, Error> {
        query(&self.service_type, unicast_response).map_err(Into::into)
    }

    /// Accept one datagram from a caller-validated link. Events are ordered by
    /// scope then instance, with at most one final-state event per identity.
    pub fn ingest(
        &mut self,
        scope: u64,
        packet: &[u8],
        now: Duration,
    ) -> Result<Vec<Event>, Error> {
        self.check_time(now)?;
        let message = decode(packet)?;
        let mut staged = self.cache.clone();
        let mut next_order = self.next_order;
        expire(&mut staged, now);
        if message.is_response() && message.flags & 0x7a0f == 0 {
            cache_records(
                &mut staged,
                scope,
                message.records(),
                now,
                &mut next_order,
                &self.service_type,
            )?;
        }
        self.accept(staged, now, next_order)
    }

    /// Expire records using caller time. Call even when no network packets
    /// arrive; `next_expiry` provides the earliest useful wake-up deadline.
    pub fn advance(&mut self, now: Duration) -> Result<Vec<Event>, Error> {
        self.check_time(now)?;
        let mut staged = self.cache.clone();
        expire(&mut staged, now);
        self.accept(staged, now, self.next_order)
    }

    /// Forget a disconnected/cancelled link immediately, without a goodbye
    /// grace period. Events use the latest accepted caller time (zero initially).
    pub fn remove_scope(&mut self, scope: u64) -> Vec<Event> {
        self.cache.remove(&scope);
        let at = self.now.unwrap_or_default();
        let mut events = Vec::new();
        self.published.retain(|identity, service| {
            if identity.scope == scope {
                events.push(Event::Removed {
                    at,
                    service: service.clone(),
                });
                false
            } else {
                true
            }
        });
        events
    }

    /// Complete services in deterministic (scope, instance) order.
    pub fn services(&self) -> impl ExactSizeIterator<Item = &Service> {
        self.published.values()
    }

    /// Retained supported records, including incomplete discoveries, in positive
    /// receipt order (oldest first, latest last). Equal caller times preserve
    /// packet/wire order. A positive duplicate refreshes its position; goodbyes
    /// keep the previous receipt position during their grace period. Class
    /// excludes the cache-flush flag; TTL is the remaining lifetime rounded up
    /// to whole seconds at the latest accepted caller time.
    pub fn records(&self, scope: u64) -> impl Iterator<Item = Record> + '_ {
        let now = self.now.unwrap_or_default();
        let mut records: Vec<_> = self
            .cache
            .get(&scope)
            .into_iter()
            .flat_map(BTreeMap::iter)
            .collect();
        records.sort_by_key(|(_, entry)| entry.received_order);
        records.into_iter().map(move |(key, entry)| {
            let left = entry.expires_at.saturating_sub(now);
            let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
            Record {
                name: key.set.name.clone(),
                class: key.set.class,
                cache_flush: false,
                ttl: u32::try_from(seconds).unwrap_or(u32::MAX),
                data: key.data.clone(),
            }
        })
    }

    #[must_use]
    pub fn next_expiry(&self) -> Option<Duration> {
        self.cache
            .values()
            .flat_map(BTreeMap::values)
            .map(|entry| entry.expires_at)
            .min()
    }

    fn check_time(&self, now: Duration) -> Result<(), Error> {
        if self.now.is_some_and(|last| now < last) {
            Err(Error::TimeWentBackwards)
        } else {
            Ok(())
        }
    }

    fn accept(
        &mut self,
        staged: Cache,
        now: Duration,
        next_order: u64,
    ) -> Result<Vec<Event>, Error> {
        self.check_limits(&staged)?;
        let next = self.resolve(&staged)?;
        let events = changes(&self.published, &next, now);
        self.cache = staged;
        self.published = next;
        self.now = Some(now);
        self.next_order = next_order;
        Ok(events)
    }

    fn check_limits(&self, cache: &Cache) -> Result<(), Error> {
        if cache.len() > self.limits.max_scopes {
            return Err(Error::Limit("browser scope limit"));
        }
        if cache.values().map(BTreeMap::len).sum::<usize>() > self.limits.max_records {
            return Err(Error::Limit("browser record limit"));
        }
        if cache
            .values()
            .flat_map(BTreeMap::values)
            .map(|entry| entry.bytes)
            .sum::<usize>()
            > self.limits.max_bytes
        {
            return Err(Error::Limit("browser byte limit"));
        }
        Ok(())
    }
}

fn expire(cache: &mut Cache, now: Duration) {
    cache.retain(|_, records| {
        records.retain(|_, entry| entry.expires_at > now);
        !records.is_empty()
    });
}

fn deadline(now: Duration, ttl: u32) -> Result<Duration, Error> {
    now.checked_add(Duration::from_secs(u64::from(ttl)))
        .ok_or(Error::Limit("browser expiry overflow"))
}

fn name_bytes(name: &Name) -> usize {
    1 + name
        .labels()
        .iter()
        .map(|label| label.len() + 1)
        .sum::<usize>()
}

fn retained_bytes(record: &Record) -> Option<usize> {
    let data = match &record.data {
        RecordData::A(_) => 4,
        RecordData::Aaaa(_) => 16,
        RecordData::Ptr(name) => name_bytes(name),
        RecordData::Srv { target, .. } => 6 + name_bytes(target),
        RecordData::Txt(fields) => fields.iter().map(|field| field.len() + 1).sum(),
        _ => return None,
    };
    Some(name_bytes(&record.name) + 10 + data)
}

fn cache_records<'a>(
    cache: &mut Cache,
    scope: u64,
    records: impl Iterator<Item = &'a Record>,
    now: Duration,
    next_order: &mut u64,
    service_type: &Name,
) -> Result<(), Error> {
    let mut incoming: BTreeMap<CacheKey, Incoming> = BTreeMap::new();
    for record in records {
        if record.class != 1 {
            continue;
        }
        let Some(bytes) = retained_bytes(record) else {
            continue;
        };
        let order = if record.ttl > 0 {
            let order = *next_order;
            *next_order = next_order
                .checked_add(1)
                .ok_or(Error::Limit("browser receipt order overflow"))?;
            order
        } else {
            0
        };
        let key = CacheKey {
            set: Rrset {
                name: record.name.clone(),
                class: 1,
                rr_type: record.data.rr_type(),
            },
            data: record.data.clone(),
        };
        // Browse PTR records are shared. A nonconforming flush flag from one
        // instance must not withdraw the other instances of this service type.
        let shared_ptr = record.name == *service_type && matches!(&record.data, RecordData::Ptr(_));
        let flush = record.ttl > 0 && record.cache_flush && !shared_ptr;
        incoming
            .entry(key)
            .and_modify(|entry| {
                // A positive assertion rescues an equal goodbye even in a single
                // packet. Conflicting positive TTLs use the shorter lifetime.
                if record.ttl > 0 {
                    if entry.ttl == 0 || record.ttl < entry.ttl {
                        entry.ttl = record.ttl;
                    }
                    entry.order = order;
                }
                entry.flush |= flush;
            })
            .or_insert(Incoming {
                ttl: record.ttl,
                flush,
                bytes,
                order,
            });
    }
    if incoming.is_empty() {
        return Ok(());
    }
    let flush_sets: BTreeSet<_> = incoming
        .iter()
        .filter(|(_, entry)| entry.flush)
        .map(|(key, _)| key.set.clone())
        .collect();
    let stored = cache.entry(scope).or_default();
    for (key, entry) in &mut *stored {
        // RFC 6762 §10.2: old, absent members expire after one second.
        // Members in this packet and records received within the last second
        // survive, including an RRset split across a quick packet burst.
        if flush_sets.contains(&key.set)
            && incoming.get(key).is_none_or(|record| record.ttl == 0)
            && now.saturating_sub(entry.received_at) > GRACE
        {
            entry.expires_at = entry.expires_at.min(deadline(now, 1)?);
        }
    }
    for (key, entry) in incoming {
        if entry.ttl == 0 {
            // A goodbye removes only this exact record, after the RFC 6762
            // §10.1 rescue interval. An unknown goodbye creates no record.
            if let Some(previous) = stored.get_mut(&key) {
                previous.expires_at = deadline(now, 1)?;
            }
        } else {
            stored.insert(
                key,
                Cached {
                    received_at: now,
                    received_order: entry.order,
                    expires_at: deadline(now, entry.ttl)?,
                    refresh_due: now
                        .saturating_add(Duration::from_secs(u64::from(entry.ttl)) / 5 * 4),
                    refresh_interval: Duration::from_secs(u64::from(entry.ttl)) / 20,
                    bytes: entry.bytes,
                },
            );
        }
    }
    if stored.is_empty() {
        cache.remove(&scope);
    }
    Ok(())
}

fn add_snapshot_bytes(total: &mut usize, amount: usize, limit: usize) -> Result<(), Error> {
    *total = total
        .checked_add(amount)
        .ok_or(Error::Limit("browser snapshot byte limit"))?;
    if *total > limit {
        Err(Error::Limit("browser snapshot byte limit"))
    } else {
        Ok(())
    }
}

impl Browser {
    fn resolve(&self, cache: &Cache) -> Result<Services, Error> {
        let mut result = BTreeMap::new();
        let mut bytes = 0;
        for (&scope, records) in cache {
            let mut addresses: BTreeMap<&Name, BTreeSet<IpAddr>> = BTreeMap::new();
            let mut servers: BTreeMap<&Name, Vec<&CacheKey>> = BTreeMap::new();
            let mut texts: BTreeMap<&Name, Vec<&Vec<Vec<u8>>>> = BTreeMap::new();
            let mut instances = BTreeSet::new();
            for key in records.keys() {
                match &key.data {
                    RecordData::A(ip) => {
                        addresses
                            .entry(&key.set.name)
                            .or_default()
                            .insert((*ip).into());
                    }
                    RecordData::Aaaa(ip) => {
                        addresses
                            .entry(&key.set.name)
                            .or_default()
                            .insert((*ip).into());
                    }
                    RecordData::Srv { .. } => {
                        servers.entry(&key.set.name).or_default().push(key);
                    }
                    RecordData::Txt(fields) => {
                        texts.entry(&key.set.name).or_default().push(fields);
                    }
                    RecordData::Ptr(instance) if key.set.name == self.service_type => {
                        instances.insert(instance);
                    }
                    _ => {}
                }
            }
            for instance in instances {
                let mut endpoints = Vec::new();
                for key in servers.get(instance).into_iter().flatten() {
                    let RecordData::Srv {
                        priority,
                        weight,
                        port,
                        target,
                    } = &key.data
                    else {
                        continue;
                    };
                    if target.is_root() {
                        continue;
                    }
                    let Some(ips) = addresses.get(target) else {
                        continue;
                    };
                    add_snapshot_bytes(
                        &mut bytes,
                        name_bytes(target) + 6 + ips.len() * 17,
                        self.limits.max_bytes,
                    )?;
                    endpoints.push(Endpoint {
                        priority: *priority,
                        weight: *weight,
                        port: *port,
                        target: target.clone(),
                        addresses: ips.iter().copied().collect(),
                    });
                }
                if endpoints.is_empty() {
                    continue;
                }
                endpoints.sort();
                add_snapshot_bytes(&mut bytes, 8 + name_bytes(instance), self.limits.max_bytes)?;
                let mut txt_records = Vec::new();
                for fields in texts.get(instance).into_iter().flatten() {
                    add_snapshot_bytes(
                        &mut bytes,
                        fields.iter().map(|field| field.len() + 1).sum(),
                        self.limits.max_bytes,
                    )?;
                    txt_records.push((*fields).clone());
                }
                let service = Service {
                    scope,
                    instance: instance.clone(),
                    endpoints,
                    txt_records,
                };
                result.insert(
                    Identity {
                        scope,
                        instance: instance.clone(),
                    },
                    service,
                );
            }
        }
        Ok(result)
    }
}

fn changes(previous: &Services, next: &Services, at: Duration) -> Vec<Event> {
    let identities: BTreeSet<_> = previous.keys().chain(next.keys()).collect();
    identities
        .into_iter()
        .filter_map(
            |identity| match (previous.get(identity), next.get(identity)) {
                (None, Some(service)) => Some(Event::Added {
                    at,
                    service: service.clone(),
                }),
                (Some(service), None) => Some(Event::Removed {
                    at,
                    service: service.clone(),
                }),
                (Some(before), Some(service)) if before != service => Some(Event::Changed {
                    at,
                    service: service.clone(),
                }),
                _ => None,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Message, encode};
    use std::net::Ipv4Addr;

    fn address(last: u8) -> Record {
        Record {
            name: "order.local".parse().unwrap(),
            class: 1,
            cache_flush: false,
            ttl: 120,
            data: RecordData::A(Ipv4Addr::new(192, 0, 2, last)),
        }
    }

    fn response(answers: Vec<Record>) -> Vec<u8> {
        encode(&Message {
            flags: 0x8400,
            answers,
            ..Message::default()
        })
        .unwrap()
    }

    #[test]
    fn rejected_packets_preserve_receipt_counter_and_overflow_is_atomic() {
        let mut browser = Browser::with_limits(
            "_example._tcp.local".parse().unwrap(),
            BrowserLimits {
                max_records: 2,
                ..BrowserLimits::default()
            },
        )
        .unwrap();
        browser
            .ingest(0, &response(vec![address(1), address(2)]), Duration::ZERO)
            .unwrap();
        let before = browser.records(0).collect::<Vec<_>>();
        assert_eq!(browser.next_order, 2);
        assert_eq!(
            browser.ingest(0, &response(vec![address(1), address(3)]), GRACE),
            Err(Error::Limit("browser record limit"))
        );
        assert_eq!(browser.next_order, 2);
        assert_eq!(browser.records(0).collect::<Vec<_>>(), before);

        browser.next_order = u64::MAX - 1;
        assert_eq!(
            browser.ingest(0, &response(vec![address(1), address(2)]), GRACE),
            Err(Error::Limit("browser receipt order overflow"))
        );
        assert_eq!(browser.next_order, u64::MAX - 1);
        assert_eq!(browser.records(0).collect::<Vec<_>>(), before);
        browser
            .ingest(0, &response(vec![address(1)]), Duration::ZERO)
            .unwrap();
        assert_eq!(browser.next_order, u64::MAX);
        let before = browser.records(0).collect::<Vec<_>>();
        assert_eq!(before, vec![address(2), address(1)]);
        assert_eq!(
            browser.ingest(0, &response(vec![address(2)]), GRACE),
            Err(Error::Limit("browser receipt order overflow"))
        );
        assert_eq!(browser.next_order, u64::MAX);
        assert_eq!(browser.records(0).collect::<Vec<_>>(), before);
    }

    #[test]
    fn only_positive_supported_answers_consume_orders_and_cache_removal_never_resets_them() {
        let mut browser = Browser::new("_example._tcp.local".parse().unwrap());
        let mut other_class = address(2);
        other_class.class = 3;
        let mut goodbye = address(1);
        goodbye.ttl = 0;
        let mut unsupported = address(2);
        unsupported.data = RecordData::Other {
            rr_type: 65000,
            data: vec![0],
        };
        browser
            .ingest(
                0,
                &response(vec![
                    address(1),
                    other_class,
                    unsupported,
                    goodbye.clone(),
                    address(1),
                ]),
                Duration::ZERO,
            )
            .unwrap();
        assert_eq!(browser.next_order, 2);
        let query = encode(&Message {
            answers: vec![address(2)],
            ..Message::default()
        })
        .unwrap();
        browser.ingest(0, &query, Duration::ZERO).unwrap();
        browser
            .ingest(0, &response(vec![goodbye]), Duration::ZERO)
            .unwrap();
        assert_eq!(browser.next_order, 2);
        browser.advance(GRACE).unwrap();
        assert_eq!(browser.records(0).count(), 0);
        assert_eq!(browser.next_order, 2);
        browser
            .ingest(0, &response(vec![address(1)]), GRACE)
            .unwrap();
        browser.remove_scope(0);
        assert_eq!(browser.records(0).count(), 0);
        assert_eq!(browser.next_order, 3);
        browser
            .ingest(1, &response(vec![address(2)]), GRACE)
            .unwrap();
        assert_eq!(browser.next_order, 4);
    }
}
