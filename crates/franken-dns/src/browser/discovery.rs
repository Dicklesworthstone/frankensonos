//! Query scheduling over the browser's single, bounded record cache.
//!
//! Callers supply time, send returned packets on their scopes, and call `poll`
//! at `next_deadline`. This layer owns only registration and question timing;
//! observations and complete-service events belong to the wrapped browser.

use super::{Browser, BrowserError, BrowserLimits, Event, Rrset, Service};
use crate::{
    CLASS_IN, Message, Name, Question, Record, RecordData, TYPE_A, TYPE_AAAA, TYPE_PTR, TYPE_SRV,
    TYPE_TXT, encode,
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const INITIAL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_INTERVAL: Duration = Duration::from_secs(3600);
const QUESTIONS_PER_PACKET: usize = 32;

/// A query to transmit using the registered link identified by `scope`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub scope: u64,
    pub bytes: Vec<u8>,
}

/// Complete-service changes and query packets produced by one driver call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryUpdate {
    pub events: Vec<Event>,
    pub queries: Vec<Query>,
}

#[derive(Clone, Debug)]
struct Asking {
    due: Option<Duration>,
    interval: Duration,
    sent: bool,
    known: bool,
}

impl Asking {
    fn new(now: Duration) -> Self {
        Self {
            due: Some(now),
            interval: INITIAL_INTERVAL,
            sent: false,
            known: false,
        }
    }
}

/// Deterministic DNS-SD discovery without sockets, tasks or an ambient clock.
///
/// Register links with `add_scope`. Partial PTR/SRV observations trigger
/// follow-up questions before `services()` can publish a complete service.
/// Questions retry after 1, 2, 4, ... seconds, capped at one hour. Active cached
/// records are refreshed at 80% of accepted TTL, then every 5% while unanswered.
/// First questions request unicast and retries request multicast; transports
/// that require unicast can change that wire flag.
///
/// A rejected packet changes neither observations nor scheduling. Call `poll`
/// separately when time should still advance after a rejected packet.
#[derive(Clone, Debug)]
pub struct Discovery {
    browser: Browser,
    scopes: BTreeMap<u64, BTreeMap<Rrset, Asking>>,
}

impl Discovery {
    #[must_use]
    pub fn new(service_type: Name) -> Self {
        Self {
            browser: Browser::new(service_type),
            scopes: BTreeMap::new(),
        }
    }

    pub fn with_limits(service_type: Name, limits: BrowserLimits) -> Result<Self, BrowserError> {
        Ok(Self {
            browser: Browser::with_limits(service_type, limits)?,
            scopes: BTreeMap::new(),
        })
    }

    /// Register a link and emit its initial PTR question. Repeated registration
    /// preserves the cache and backoff. Empty links count toward the scope limit.
    pub fn add_scope(
        &mut self,
        scope: u64,
        now: Duration,
    ) -> Result<DiscoveryUpdate, BrowserError> {
        if !self.scopes.contains_key(&scope) && self.scopes.len() >= self.browser.limits.max_scopes
        {
            return Err(BrowserError::Limit("discovery scope limit"));
        }
        let events = self.browser.advance(now)?;
        self.scopes.entry(scope).or_default();
        self.update(events)
    }

    /// Admit a packet on a registered link. Wire, time and cache-limit failures
    /// preserve both browser observations and question timing.
    pub fn ingest(
        &mut self,
        scope: u64,
        packet: &[u8],
        now: Duration,
    ) -> Result<DiscoveryUpdate, BrowserError> {
        if !self.scopes.contains_key(&scope) {
            return Err(BrowserError::UnknownScope(scope));
        }
        let events = self.browser.ingest(scope, packet, now)?;
        self.update(events)
    }

    /// Expire records and produce due queries, including during quiet periods.
    pub fn poll(&mut self, now: Duration) -> Result<DiscoveryUpdate, BrowserError> {
        let events = self.browser.advance(now)?;
        self.update(events)
    }

    /// Cancel all observations and questions on a link immediately. Event
    /// timestamps use the browser's last accepted caller time.
    pub fn remove_scope(&mut self, scope: u64) -> DiscoveryUpdate {
        self.scopes.remove(&scope);
        DiscoveryUpdate {
            events: self.browser.remove_scope(scope),
            queries: Vec::new(),
        }
    }

    /// Supported records in positive receipt order, including partial services.
    pub fn records(&self, scope: u64) -> impl Iterator<Item = Record> + '_ {
        self.browser.records(scope)
    }

    /// Complete services in deterministic scope/instance order.
    pub fn services(&self) -> impl ExactSizeIterator<Item = &Service> {
        self.browser.services()
    }

    /// Earliest record expiry, active refresh or pending question, using the
    /// same monotonic time coordinate as `ingest`, `poll` and `add_scope`.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        let mut next = self.browser.next_expiry();
        for (scope, asking) in &self.scopes {
            for (key, state) in asking {
                let browse = key.name == self.browser.service_type && key.rr_type == TYPE_PTR;
                if !state.known || browse {
                    if let Some(due) = state.due {
                        next = Some(next.map_or(due, |current| current.min(due)));
                    }
                }
            }
            if let Some(records) = self.browser.cache.get(scope) {
                for (key, entry) in records {
                    if asking.contains_key(&key.set) {
                        next =
                            Some(next.map_or(entry.refresh_due, |current| {
                                current.min(entry.refresh_due)
                            }));
                    }
                }
            }
        }
        next
    }

    fn update(&mut self, events: Vec<Event>) -> Result<DiscoveryUpdate, BrowserError> {
        Ok(DiscoveryUpdate {
            events,
            queries: self.queries()?,
        })
    }

    fn queries(&mut self) -> Result<Vec<Query>, BrowserError> {
        let now = self.browser.now.unwrap_or_default();
        let browse = rrset(&self.browser.service_type, TYPE_PTR);
        let mut output = Vec::new();
        for (&scope, asking) in &mut self.scopes {
            let wanted = wanted_questions(&self.browser, scope);
            asking.retain(|key, _| wanted.contains(key));
            let mut records = self.browser.cache.get_mut(&scope);
            let mut questions = Vec::new();
            for key in wanted {
                let known = records
                    .as_ref()
                    .is_some_and(|records| records.keys().any(|entry| entry.set == key));
                let refresh = records.as_ref().is_some_and(|records| {
                    records
                        .iter()
                        .any(|(entry, cached)| entry.set == key && cached.refresh_due <= now)
                });
                let state = asking
                    .entry(key.clone())
                    .or_insert_with(|| Asking::new(now));
                if state.known && !known {
                    *state = Asking::new(now);
                }
                state.known = known;
                let retry = (key == browse || !known) && state.due.is_some_and(|due| due <= now);
                if !refresh && !retry {
                    continue;
                }
                questions.push(Question {
                    name: key.name.clone(),
                    qtype: key.rr_type,
                    qclass: CLASS_IN,
                    unicast_response: !state.sent,
                });
                state.sent = true;
                state.due = now.checked_add(state.interval);
                state.interval = state.interval.saturating_mul(2).min(MAX_INTERVAL);
                if let Some(records) = records.as_mut() {
                    for (entry, cached) in records.iter_mut() {
                        // Early browse retries must preserve the first refresh
                        // deadline instead of replacing 80% TTL with 5% TTL.
                        if entry.set == key && cached.refresh_due <= now {
                            cached.refresh_due = now.saturating_add(cached.refresh_interval);
                        }
                    }
                }
            }
            // Maximum-length uncompressed names still fit within codec bounds.
            for questions in questions.chunks(QUESTIONS_PER_PACKET) {
                output.push(Query {
                    scope,
                    bytes: encode(&Message {
                        questions: questions.to_vec(),
                        ..Message::default()
                    })?,
                });
            }
        }
        Ok(output)
    }
}

fn rrset(name: &Name, rr_type: u16) -> Rrset {
    Rrset {
        name: name.clone(),
        class: CLASS_IN,
        rr_type,
    }
}

fn wanted_questions(browser: &Browser, scope: u64) -> BTreeSet<Rrset> {
    let mut wanted = BTreeSet::from([rrset(&browser.service_type, TYPE_PTR)]);
    let Some(records) = browser.cache.get(&scope) else {
        return wanted;
    };
    let mut instances = BTreeSet::new();
    for key in records.keys() {
        if key.set.name == browser.service_type {
            if let RecordData::Ptr(instance) = &key.data {
                instances.insert(instance);
                wanted.insert(rrset(instance, TYPE_SRV));
                wanted.insert(rrset(instance, TYPE_TXT));
            }
        }
    }
    for key in records.keys() {
        if instances.contains(&key.set.name) {
            if let RecordData::Srv { target, .. } = &key.data {
                if !target.is_root() {
                    wanted.insert(rrset(target, TYPE_A));
                    wanted.insert(rrset(target, TYPE_AAAA));
                }
            }
        }
    }
    wanted
}
