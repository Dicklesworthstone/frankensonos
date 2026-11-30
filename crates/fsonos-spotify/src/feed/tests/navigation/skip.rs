//! A skip carries its original navigation evidence through refill and
//! dependent writes, including lost acknowledgements.

use std::cell::RefCell;

use super::*;

#[derive(Clone, Copy, Debug)]
enum Change {
    Source,
    RemoveSuccessor,
    Pause,
    Append,
    RewriteRevision,
}

fn apply_change(lan: &SimLan, host: IpAddr, first: u32, change: Change) -> Result<(), ProtoError> {
    match change {
        Change::Source => {
            temporary_source(lan, host);
            Ok(())
        }
        Change::RemoveSuccessor => {
            fsonos_proto::control::remove_track_range_from_queue(lan, host, 0, first, 1)
        }
        Change::Pause => fsonos_proto::control::pause(lan, host),
        Change::Append => fsonos_proto::control::add_uri_to_queue(
            lan,
            host,
            "http://example.invalid/owner.wav",
            "",
            false,
        )
        .map(|_| ()),
        Change::RewriteRevision => {
            let added = fsonos_proto::control::add_uri_to_queue(
                lan,
                host,
                "http://example.invalid/temporary.wav",
                "",
                false,
            )?;
            fsonos_proto::control::remove_track_range_from_queue(lan, host, 0, added, 1)
        }
    }
}

struct AfterRefill {
    inner: SimLan,
    remaining: Cell<usize>,
    browses: Cell<usize>,
    changed: Cell<bool>,
    first: u32,
    change: Change,
    legacy: bool,
    writes: RefCell<Vec<String>>,
}

impl Transport for AfterRefill {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let action_name = action.trim_matches('"').rsplit('#').next().unwrap();
        if matches!(
            action_name,
            "SetAVTransportURI" | "SetPlayMode" | "Seek" | "Play"
        ) {
            self.writes.borrow_mut().push(action_name.into());
        }
        let response = self.inner.soap_post(host, path, action, body)?;
        if action_name == "AddURIToQueue" {
            self.remaining.set(self.remaining.get().saturating_sub(1));
        } else if action_name == "Browse" && self.remaining.get() == 0 && !self.changed.get() {
            self.browses.set(self.browses.get() + 1);
            // The first read confirms the added slot; the second is the
            // batch's final head read. The response still describes the
            // completed append; another controller acts before it is delivered.
            if self.browses.get() == 2 {
                self.changed.set(true);
                apply_change(&self.inner, host, self.first, self.change)?;
            }
        }
        Ok(if self.legacy && action_name == "GetZoneGroupState" {
            // Unknown boot identity cannot create a reusable continuity cache.
            // The skip still needs the last confirmed append's UpdateID.
            response.replace("BootSeq", "UnreportedBootSeq")
        } else {
            response
        })
    }
}

#[test]
fn a_source_or_successor_changed_after_refill_is_not_started_by_skip() {
    for s2 in [false, true] {
        for change in [Change::Source, Change::RemoveSuccessor] {
            let mut run = partially_enqueued(s2, PartialWork::Waiting);
            let waiting = run.feed.queued().last().unwrap().clone();
            let before = run.rig.position();
            let transport = AfterRefill {
                inner: run.rig.lan.clone(),
                remaining: Cell::new(waiting.movements.iter().filter(|m| !m.added).count()),
                browses: Cell::new(0),
                changed: Cell::new(false),
                first: waiting.first().unwrap(),
                change,
                legacy: false,
                writes: RefCell::new(Vec::new()),
            };
            let result = run.feed.skip(
                &run.rig.speakers(&transport),
                plan(&run.pool, MIDNIGHT + 900),
                &mut run.store,
            );
            assert!(
                matches!(result, Err(FeedError::Inactive)),
                "{change:?}: {result:?}"
            );
            assert!(transport.changed.get(), "the independent edit ran");
            assert!(
                transport.writes.borrow().is_empty(),
                "skip must not reset, seek or play after the handoff"
            );
            assert!(
                run.feed.is_active(),
                "a preflight failure is retryable after rereading"
            );
            assert_eq!(run.feed.queue_len, None);
            let media =
                fsonos_proto::control::get_media_info(&run.rig.lan, run.rig.host()).unwrap();
            match change {
                Change::Source => assert_eq!(media.uri, "http://example.invalid/announcement.wav"),
                Change::RemoveSuccessor => {
                    assert_eq!(run.rig.position(), before);
                    let queue = run.rig.queue();
                    assert_eq!(
                        queue[usize::try_from(waiting.first().unwrap() - 1).unwrap()],
                        waiting.movements[1].uri
                    );
                }
                Change::Pause | Change::Append | Change::RewriteRevision => unreachable!(),
            }
        }
    }
}

enum Effect {
    Edit(Change),
    EditAndLoseReply(Change),
    Join(IpAddr, PlayerId),
    LostReply,
}

struct AfterStage {
    inner: SimLan,
    stage: &'static str,
    effect: Effect,
    first: u32,
    changed: Cell<bool>,
    writes: RefCell<Vec<String>>,
}

impl Transport for AfterStage {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let name = action.trim_matches('"').rsplit('#').next().unwrap();
        if matches!(name, "SetAVTransportURI" | "SetPlayMode" | "Seek" | "Play") {
            self.writes.borrow_mut().push(name.into());
        }
        let response = self.inner.soap_post(host, path, action, body)?;
        if name == self.stage && !self.changed.replace(true) {
            match &self.effect {
                Effect::Edit(change) => {
                    apply_change(&self.inner, host, self.first, *change)?;
                }
                Effect::EditAndLoseReply(change) => {
                    apply_change(&self.inner, host, self.first, *change)?;
                    return Err(ProtoError::Network {
                        target: "simulated skip reply".into(),
                        detail: "the source write completed before an independent edit".into(),
                    });
                }
                Effect::Join(member, coordinator) => {
                    fsonos_proto::control::join_group(&self.inner, *member, coordinator)?;
                }
                Effect::LostReply => {
                    return Err(ProtoError::Network {
                        target: "simulated skip reply".into(),
                        detail: "the write completed but its reply was lost".into(),
                    });
                }
            }
        }
        Ok(response)
    }
}

#[test]
fn changes_after_acknowledged_skip_stages_stop_later_writes_and_retire_the_feed() {
    for stage in ["SetPlayMode", "Seek"] {
        for change in [Change::Source, Change::RemoveSuccessor] {
            let mut run = Running::classical();
            let first = run.started[3].first().unwrap();
            let transport = AfterStage {
                inner: run.rig.lan.clone(),
                stage,
                effect: Effect::Edit(change),
                first,
                changed: Cell::new(false),
                writes: RefCell::new(Vec::new()),
            };
            let result = run.feed.skip(
                &run.rig.speakers(&transport),
                plan(&run.pool, MIDNIGHT + 900),
                &mut run.store,
            );
            assert!(
                matches!(result, Err(FeedError::Core(CoreError::Uncertain(_)))),
                "{stage}: {change:?}: {result:?}"
            );
            assert!(transport.changed.get());
            assert_eq!(
                transport.writes.borrow().last().map(String::as_str),
                Some(stage)
            );
            let expected = if stage == "Seek" {
                vec!["SetAVTransportURI", "SetPlayMode", "Seek"]
            } else {
                vec!["SetAVTransportURI", "SetPlayMode"]
            };
            assert_eq!(*transport.writes.borrow(), expected);
            assert!(!run.feed.is_active());
            assert!(
                run.feed.snapshot().is_none(),
                "uncertain navigation cannot return after restart"
            );
            if matches!(change, Change::Source) {
                assert_eq!(
                    fsonos_proto::control::get_media_info(&run.rig.lan, run.rig.host())
                        .unwrap()
                        .uri,
                    "http://example.invalid/announcement.wav",
                );
            }
        }
    }
}

#[test]
fn lost_skip_replies_advance_only_after_confirmation_and_never_replay_a_write() {
    for stage in ["SetAVTransportURI", "SetPlayMode", "Seek", "Play"] {
        let mut run = Running::classical();
        let target = run.started[3].clone();
        let queue = run.rig.queue();
        let transport = AfterStage {
            inner: run.rig.lan.clone(),
            stage,
            effect: Effect::LostReply,
            first: target.first().unwrap(),
            changed: Cell::new(false),
            writes: RefCell::new(Vec::new()),
        };
        assert_eq!(
            run.feed
                .skip(
                    &run.rig.speakers(&transport),
                    plan(&run.pool, MIDNIGHT + 900),
                    &mut run.store,
                )
                .unwrap(),
            &target,
        );
        assert!(transport.changed.get());
        assert_eq!(
            *transport.writes.borrow(),
            ["SetAVTransportURI", "SetPlayMode", "Seek", "Play"],
        );
        assert_eq!(run.rig.queue(), queue);
        assert_eq!(run.rig.position(), target.first().unwrap());
        assert_eq!(run.sample().transport, Some(TransportState::Playing));
    }
}

#[test]
fn a_changed_audience_after_setting_order_prevents_skip_seek_and_play() {
    for s2 in [false, true] {
        let rig = Rig::rooms(s2, &[ROOM, "Joining Room"]);
        let pool = multi_movement_pool();
        let mut store = MemStore::default();
        let mut feed = QueueFeed::new(&rig.coordinator, DjConfig::default(), 7);
        let started = feed
            .start(&rig.speakers(&rig.lan), plan(&pool, MIDNIGHT), &mut store)
            .unwrap()
            .to_vec();
        let position = rig.position();
        let queue = rig.queue();
        let transport = AfterStage {
            inner: rig.lan.clone(),
            stage: "SetPlayMode",
            effect: Effect::Join(
                rig.sim.player("Joining Room").unwrap().ip,
                rig.coordinator.clone(),
            ),
            first: started[1].first().unwrap(),
            changed: Cell::new(false),
            writes: RefCell::new(Vec::new()),
        };
        let result = feed.skip(
            &rig.speakers(&transport),
            plan(&pool, MIDNIGHT + 900),
            &mut store,
        );
        assert!(matches!(
            result,
            Err(FeedError::Core(CoreError::Uncertain(_)))
        ));
        assert!(transport.changed.get());
        assert_eq!(
            *transport.writes.borrow(),
            ["SetAVTransportURI", "SetPlayMode"],
        );
        assert_eq!(rig.queue(), queue);
        assert_eq!(rig.position(), position);
        assert!(!feed.is_active());
        let topology = get_zone_group_state(&rig.lan, rig.host()).unwrap();
        assert_eq!(
            topology.groups.len(),
            1,
            "the real simulator accepted the join"
        );
    }
}

#[test]
fn a_new_pause_during_refill_is_not_resumed_by_skip() {
    for s2 in [false, true] {
        let mut run = partially_enqueued(s2, PartialWork::Waiting);
        let waiting = run.feed.queued().last().unwrap().clone();
        let position = run.rig.position();
        let transport = AfterRefill {
            inner: run.rig.lan.clone(),
            remaining: Cell::new(waiting.movements.iter().filter(|m| !m.added).count()),
            browses: Cell::new(0),
            changed: Cell::new(false),
            first: waiting.first().unwrap(),
            change: Change::Pause,
            legacy: false,
            writes: RefCell::new(Vec::new()),
        };
        let result = run.feed.skip(
            &run.rig.speakers(&transport),
            plan(&run.pool, MIDNIGHT + 900),
            &mut run.store,
        );
        assert!(
            matches!(
                result,
                Err(FeedError::Core(CoreError::Proto(ProtoError::Malformed(_))))
            ),
            "{result:?}",
        );
        assert!(transport.changed.get());
        assert!(transport.writes.borrow().is_empty());
        assert_eq!(run.rig.position(), position);
        assert_eq!(run.sample().transport, Some(TransportState::Paused));
    }
}

#[test]
fn unknown_boot_identity_still_fences_the_final_refill_revision() {
    for s2 in [false, true] {
        let mut run = partially_enqueued(s2, PartialWork::Waiting);
        let waiting = run.feed.queued().last().unwrap().clone();
        let position = run.rig.position();
        let transport = AfterRefill {
            inner: run.rig.lan.clone(),
            remaining: Cell::new(waiting.movements.iter().filter(|m| !m.added).count()),
            browses: Cell::new(0),
            changed: Cell::new(false),
            first: waiting.first().unwrap(),
            change: Change::Append,
            legacy: true,
            writes: RefCell::new(Vec::new()),
        };
        let result = run.feed.skip(
            &run.rig.speakers(&transport),
            plan(&run.pool, MIDNIGHT + 900),
            &mut run.store,
        );
        assert!(matches!(result, Err(FeedError::Inactive)), "{result:?}");
        assert!(transport.changed.get());
        assert!(run.feed.queue_continuity.is_none());
        assert!(transport.writes.borrow().is_empty());
        assert_eq!(run.rig.position(), position);
        let queue = run.rig.queue();
        let first = usize::try_from(waiting.first().unwrap() - 1).unwrap();
        let expected: Vec<_> = waiting
            .movements
            .iter()
            .map(|movement| movement.uri.clone())
            .collect();
        assert_eq!(
            &queue[first..first + waiting.movements.len()],
            expected.as_slice(),
        );
        let all = browse_all(&run.rig.lan, run.rig.host(), QUEUE).unwrap();
        assert_eq!(
            all.last().unwrap().res.as_ref().unwrap().uri,
            "http://example.invalid/owner.wav",
        );
    }
}

#[test]
fn refill_does_not_carry_occurrences_through_unobserved_queue_mutations() {
    for s2 in [false, true] {
        let mut run = partially_enqueued(s2, PartialWork::Waiting);
        let before = run.rig.queue();
        let position = run.rig.position();
        let transport = AfterStage {
            inner: run.rig.lan.clone(),
            stage: "AddURIToQueue",
            effect: Effect::Edit(Change::RewriteRevision),
            first: 0,
            changed: Cell::new(false),
            writes: RefCell::new(Vec::new()),
        };
        let result = run.feed.skip(
            &run.rig.speakers(&transport),
            plan(&run.pool, MIDNIGHT + 900),
            &mut run.store,
        );
        assert!(
            matches!(result, Err(FeedError::UncertainEnqueue(_))),
            "{result:?}",
        );
        assert!(transport.changed.get());
        assert!(transport.writes.borrow().is_empty());
        assert!(run.rig.queue().starts_with(&before));
        assert_eq!(run.rig.position(), position);
        assert!(!run.feed.is_active());
    }
}

#[test]
fn a_skip_without_refill_keeps_the_initial_revision_and_transport_state() {
    for change in [Change::RewriteRevision, Change::Pause] {
        let mut run = Running::classical();
        let before = run.rig.queue();
        let position = run.rig.position();
        let transport = AfterStage {
            inner: run.rig.lan.clone(),
            stage: "GetTransportInfo",
            effect: Effect::Edit(change),
            first: 0,
            changed: Cell::new(false),
            writes: RefCell::new(Vec::new()),
        };
        let result = run.feed.skip(
            &run.rig.speakers(&transport),
            plan(&run.pool, MIDNIGHT + 900),
            &mut run.store,
        );
        assert!(
            matches!(
                result,
                Err(FeedError::Core(CoreError::Proto(ProtoError::Malformed(_))))
            ),
            "{change:?}: {result:?}",
        );
        assert!(transport.changed.get());
        assert!(transport.writes.borrow().is_empty());
        assert_eq!(run.rig.queue(), before);
        assert_eq!(run.rig.position(), position);
        if matches!(change, Change::Pause) {
            assert_eq!(run.sample().transport, Some(TransportState::Paused));
        }
    }
}

#[test]
fn an_unconfirmed_first_source_write_retires_the_feed_without_replaying() {
    let mut run = Running::classical();
    let queue = run.rig.queue();
    let transport = AfterStage {
        inner: run.rig.lan.clone(),
        stage: "SetAVTransportURI",
        effect: Effect::EditAndLoseReply(Change::Source),
        first: 0,
        changed: Cell::new(false),
        writes: RefCell::new(Vec::new()),
    };
    let result = run.feed.skip(
        &run.rig.speakers(&transport),
        plan(&run.pool, MIDNIGHT + 900),
        &mut run.store,
    );
    assert!(
        matches!(result, Err(FeedError::Core(CoreError::Uncertain(_)))),
        "{result:?}",
    );
    assert!(transport.changed.get());
    assert_eq!(*transport.writes.borrow(), ["SetAVTransportURI"]);
    assert!(!run.feed.is_active());
    assert!(run.feed.snapshot().is_none());
    assert_eq!(run.rig.queue(), queue);
    assert_eq!(
        fsonos_proto::control::get_media_info(&run.rig.lan, run.rig.host())
            .unwrap()
            .uri,
        "http://example.invalid/announcement.wav",
    );
}
