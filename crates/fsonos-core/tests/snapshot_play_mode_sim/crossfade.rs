//! Crossfade is independent of ordering and is restored only with owned source
//! evidence. These tests exercise the same real S1/S2 sockets as the mode suite.

use super::*;

#[test]
fn queue_snapshots_retain_known_on_and_off_before_resuming() {
    for generation in [1, 2] {
        for enabled in [false, true] {
            for playing in [false, true] {
                let f = Fixture::new(generation);
                if !playing {
                    soap::pause(&f.lan, f.host).unwrap();
                }
                soap::set_crossfade_mode(&f.lan, f.host, enabled).unwrap();
                let snap = f.capture(PlayMode::RepeatAll);
                assert_eq!(snap.crossfade, Some(enabled));
                let encoded = serde_json::to_value(&snap).unwrap();
                assert_eq!(encoded["crossfade"], enabled);
                let snap: ZoneSnapshot = serde_json::from_value(encoded).unwrap();
                f.disturb(PlayMode::Shuffle);
                soap::set_crossfade_mode(&f.lan, f.host, !enabled).unwrap();
                let start = f.sim.soap_log().len();
                let report = snapshot::restore(&f.lan, &f.houses, &snap).unwrap();
                assert!(report.skipped.is_empty(), "{report:?}");
                f.assert_restored(PlayMode::RepeatAll, playing);
                assert_eq!(soap::get_crossfade_mode(&f.lan, f.host).unwrap(), enabled);
                let sent = f.actions_since(start);
                assert_eq!(
                    sent.iter()
                        .filter(|name| *name == "SetCrossfadeMode")
                        .count(),
                    1
                );
                if playing {
                    assert!(
                        sent.iter().position(|a| a == "SetCrossfadeMode").unwrap()
                            < sent.iter().position(|a| a == "Play").unwrap()
                    );
                } else {
                    assert!(!sent.iter().any(|name| name == "Play"));
                }
            }
        }
    }
}

#[test]
fn original_empty_sources_still_stop_later_playback_and_restore_the_setting() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        soap::set_av_transport_uri(&f.lan, f.host, "", "").unwrap();
        soap::stop(&f.lan, f.host).unwrap();
        soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
        let snap = snapshot::capture(&f.lan, &f.houses, &f.coordinator, 1).unwrap();
        assert!(matches!(snap.source, snapshot::SnapshotSource::Nothing));
        f.disturb(PlayMode::Shuffle);
        soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
        let start = f.sim.soap_log().len();
        let report = snapshot::restore(&f.lan, &f.houses, &snap).unwrap();
        assert!(report.skipped.is_empty(), "{report:?}");
        assert_eq!(
            soap::get_transport_info(&f.lan, f.host).unwrap().state,
            TransportState::Stopped
        );
        assert!(soap::get_crossfade_mode(&f.lan, f.host).unwrap());
        assert_eq!(soap::get_media_info(&f.lan, f.host).unwrap().uri, STREAM);
        let sent = f.actions_since(start);
        assert!(sent.iter().any(|name| name == "Stop"));
        assert!(
            sent.iter()
                .all(|name| name != "Play" && name != "SetAVTransportURI")
        );
    }
}

struct Unreadable<'a>(&'a SimLan);

impl Transport for Unreadable<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if action.contains("#GetCrossfadeMode") {
            Err(ProtoError::NotWired("crossfade unavailable"))
        } else {
            self.0.soap_post(host, path, action, body)
        }
    }
}

#[test]
fn old_and_unsupported_snapshots_do_not_invent_crossfade_off() {
    for unsupported in [false, true] {
        let f = Fixture::new(2);
        let snap = if unsupported {
            snapshot::capture(&Unreadable(&f.lan), &f.houses, &f.coordinator, 1).unwrap()
        } else {
            let mut encoded = serde_json::to_value(f.capture(PlayMode::Normal)).unwrap();
            encoded.as_object_mut().unwrap().remove("crossfade");
            serde_json::from_value(encoded).unwrap()
        };
        assert_eq!(snap.crossfade, None);
        assert!(
            serde_json::to_value(&snap)
                .unwrap()
                .get("crossfade")
                .is_none()
        );
        f.disturb(PlayMode::RepeatOne);
        soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
        let start = f.sim.soap_log().len();
        let report = snapshot::restore(&f.lan, &f.houses, &snap).unwrap();
        assert!(report.skipped.is_empty(), "{report:?}");
        assert!(soap::get_crossfade_mode(&f.lan, f.host).unwrap());
        assert!(
            !f.actions_since(start)
                .iter()
                .any(|name| name == "SetCrossfadeMode")
        );
    }
}

struct SettingReply<'a> {
    inner: &'a SimLan,
    fault: Fault,
    writes: Cell<usize>,
}

impl Transport for SettingReply<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if action.contains("#GetCrossfadeMode")
            && self.writes.get() > 0
            && matches!(self.fault, Fault::ReadFailed)
        {
            return Err(ProtoError::Malformed(
                "crossfade read-back unavailable".into(),
            ));
        }
        if !action.contains("#SetCrossfadeMode") {
            return self.inner.soap_post(host, path, action, body);
        }
        self.writes.set(self.writes.get() + 1);
        if matches!(self.fault, Fault::Refused) {
            return Err(ProtoError::SoapFault {
                code: 701,
                reason: "crossfade refused".into(),
            });
        }
        if matches!(self.fault, Fault::Ignored) {
            return Ok(concat!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">",
                "<s:Body><u:SetCrossfadeModeResponse xmlns:u=\"urn:x\"/>",
                "</s:Body></s:Envelope>"
            )
            .into());
        }
        let reply = self.inner.soap_post(host, path, action, body)?;
        match self.fault {
            Fault::Lost => Err(ProtoError::Network {
                target: host.to_string(),
                detail: "lost reply".into(),
            }),
            Fault::Malformed => Ok("<broken-reply>".into()),
            _ => Ok(reply),
        }
    }
}

#[test]
fn lost_or_malformed_crossfade_replies_are_observed_without_replay() {
    for generation in [1, 2] {
        for fault in [Fault::Lost, Fault::Malformed] {
            let f = Fixture::new(generation);
            soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
            let snap = f.capture(PlayMode::RepeatOne);
            f.disturb(PlayMode::Normal);
            soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
            let reply = SettingReply {
                inner: &f.lan,
                fault,
                writes: Cell::new(0),
            };
            let report = snapshot::restore(&reply, &f.houses, &snap).unwrap();
            assert!(report.skipped.is_empty(), "{report:?}");
            assert_eq!(reply.writes.get(), 1);
            assert!(soap::get_crossfade_mode(&f.lan, f.host).unwrap());
            f.assert_restored(PlayMode::RepeatOne, true);
        }
    }
}

#[test]
fn unconfirmed_crossfade_never_allows_seek_or_resume() {
    for generation in [1, 2] {
        for fault in [Fault::Refused, Fault::Ignored, Fault::ReadFailed] {
            let f = Fixture::new(generation);
            soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
            let snap = f.capture(PlayMode::RepeatOne);
            f.disturb(PlayMode::Normal);
            soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
            let reply = SettingReply {
                inner: &f.lan,
                fault,
                writes: Cell::new(0),
            };
            let start = f.sim.soap_log().len();
            let report = snapshot::restore(&reply, &f.houses, &snap).unwrap();
            assert!(
                report
                    .skipped
                    .iter()
                    .any(|(aspect, _)| *aspect == Aspect::Source)
            );
            assert!(!report.restored.contains(&Aspect::Transport));
            assert_eq!(reply.writes.get(), 1);
            assert!(
                f.actions_since(start)
                    .iter()
                    .all(|name| name != "Seek" && name != "Play")
            );
        }
    }
}

#[test]
fn unchanged_settings_need_no_write_permission_but_changed_settings_do() {
    for changed in [false, true] {
        let f = Fixture::new(2);
        soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
        let snap = f.capture(PlayMode::RepeatOne);
        f.disturb(PlayMode::Normal);
        if changed {
            soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
        }
        let requests = Cell::new(0);
        let start = f.sim.soap_log().len();
        let report = snapshot::restore_vetted(&f.lan, &f.houses, &snap, &Aspect::ALL, &|op| {
            if matches!(op, RestoreOp::SetCrossfade(_)) {
                requests.set(requests.get() + 1);
                Err("crossfade denied".into())
            } else {
                Ok(op.clone())
            }
        })
        .unwrap();
        assert_eq!(requests.get(), usize::from(changed));
        assert_eq!(report.skipped.is_empty(), !changed, "{report:?}");
        assert_eq!(soap::get_crossfade_mode(&f.lan, f.host).unwrap(), !changed);
        assert!(
            !f.actions_since(start)
                .iter()
                .any(|name| name == "SetCrossfadeMode")
        );
    }
}

#[test]
fn changed_source_or_setting_during_authorization_is_not_overwritten() {
    for source_changed in [false, true] {
        let f = Fixture::new(2);
        soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
        let snap = f.capture(PlayMode::RepeatOne);
        f.disturb(PlayMode::Normal);
        soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
        let changed = Cell::new(false);
        let start = f.sim.soap_log().len();
        let report = snapshot::restore_vetted(&f.lan, &f.houses, &snap, &Aspect::ALL, &|op| {
            if matches!(op, RestoreOp::SetCrossfade(_)) && !changed.replace(true) {
                if source_changed {
                    soap::set_av_transport_uri(&f.lan, f.host, STREAM, "").unwrap();
                } else {
                    soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
                }
            }
            Ok(op.clone())
        })
        .unwrap();
        assert!(changed.get());
        assert!(
            report
                .skipped
                .iter()
                .any(|(aspect, _)| *aspect == Aspect::Source)
        );
        let sent = f.actions_since(start);
        assert_eq!(
            sent.iter()
                .filter(|name| *name == "SetCrossfadeMode")
                .count(),
            usize::from(!source_changed)
        );
        assert!(sent.iter().all(|name| name != "Seek" && name != "Play"));
    }
}

#[test]
fn a_refused_source_step_does_not_change_crossfade_on_an_already_selected_queue() {
    let f = Fixture::new(2);
    soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
    let snap = f.capture(PlayMode::Normal);
    soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
    let start = f.sim.soap_log().len();
    let report = snapshot::restore_vetted(&f.lan, &f.houses, &snap, &Aspect::ALL, &|op| {
        if matches!(op, RestoreOp::PlayQueue) {
            Err("source restoration denied".into())
        } else {
            Ok(op.clone())
        }
    })
    .unwrap();
    assert!(
        report
            .skipped
            .iter()
            .any(|(aspect, _)| *aspect == Aspect::Source)
    );
    assert!(!soap::get_crossfade_mode(&f.lan, f.host).unwrap());
    assert!(
        !f.actions_since(start)
            .iter()
            .any(|name| name == "SetCrossfadeMode")
    );
}

#[test]
fn later_crossfade_choices_or_unreadable_settings_block_normal_undo() {
    for generation in [1, 2] {
        for unreadable in [false, true] {
            let f = Fixture::new(generation);
            let snap = f.capture(PlayMode::Normal);
            assert_eq!(snap.crossfade, Some(false));
            soap::set_crossfade_mode(&f.lan, f.host, true).unwrap();
            let after = actions::rooms_after(&f.lan, &f.houses, &snap.members);
            let mut store = MemStore::default();
            actions::record(
                &mut store,
                &Action {
                    at: 1,
                    client: "cli".into(),
                    surface: "test".into(),
                    intent: "crossfade on".into(),
                    decision: "allow".into(),
                    result: "on".into(),
                    before_state: actions::with_after(actions::before_state(&[snap]), &after),
                    undo_of: None,
                },
            )
            .unwrap();
            if !unreadable {
                soap::set_crossfade_mode(&f.lan, f.host, false).unwrap();
            }
            let missing = Unreadable(&f.lan);
            let transport: &dyn Transport = if unreadable { &missing } else { &f.lan };
            let start = f.sim.soap_log().len();
            let error = actions::undo_last(
                transport,
                &f.houses,
                &mut store,
                None,
                &Client::Cli,
                "test",
                2,
            )
            .unwrap_err();
            assert!(
                matches!(error, fsonos_core::CoreError::NotUndoable(ref why) if why.contains("crossfade")),
                "{error}"
            );
            assert!(
                f.actions_since(start)
                    .iter()
                    .all(|name| name.starts_with("Get") || name == "Browse")
            );
        }
    }
}

struct OwnerCrossfade<'a> {
    inner: &'a SimLan,
    changed: AtomicBool,
}

impl Transport for OwnerCrossfade<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let reply = self.inner.soap_post(host, path, action, body)?;
        if action.contains("#SetAVTransportURI")
            && body.contains(CLIP)
            && !self.changed.swap(true, Ordering::SeqCst)
        {
            soap::set_crossfade_mode(self.inner, host, true)?;
        }
        Ok(reply)
    }
}

#[test]
fn announcement_cleanup_preserves_a_later_crossfade_choice() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        f.capture(PlayMode::Shuffle);
        let owner = OwnerCrossfade {
            inner: &f.lan,
            changed: AtomicBool::new(false),
        };
        let targets = [resolve_room(&f.houses, "Room").unwrap()];
        let clip = Clip {
            url: CLIP.into(),
            title: "Crossfade test".into(),
            duration: Duration::ZERO,
        };
        let start = f.sim.soap_log().len();
        let report = Announcer::with_timing(Duration::from_millis(1), Duration::ZERO)
            .announce(&owner, &targets, &clip, 35, &|_| 100)
            .unwrap();
        assert!(owner.changed.load(Ordering::SeqCst));
        assert!(report.households[0].restore_failed.is_empty(), "{report:?}");
        assert!(
            report.households[0]
                .restored
                .iter()
                .all(|(_, report)| report.skipped.is_empty()),
            "{report:?}"
        );
        f.assert_restored(PlayMode::Shuffle, true);
        assert!(soap::get_crossfade_mode(&f.lan, f.host).unwrap());
        assert_eq!(
            f.actions_since(start)
                .iter()
                .filter(|name| *name == "SetCrossfadeMode")
                .count(),
            1
        );
    }
}

#[test]
fn a_missing_room_does_not_block_crossfade_restoration_for_the_surviving_group() {
    for generation in [1, 2] {
        let model = if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        };
        let players = [
            SimPlayerSpec::new("Alpha", model),
            SimPlayerSpec::new("Beta", model),
        ];
        let builder = SimHousehold::builder();
        let sim = if generation == 1 {
            builder.s1(players)
        } else {
            builder.s2(players)
        }
        .spawn()
        .unwrap();
        let lan = sim.lan();
        let host = sim.player("Alpha").unwrap().ip;
        let coordinator = PlayerId(sim.player("Alpha").unwrap().uuid.clone());
        soap::join_group(&lan, sim.player("Beta").unwrap().ip, &coordinator).unwrap();
        soap::set_av_transport_uri(&lan, host, STREAM, "").unwrap();
        soap::play(&lan, host).unwrap();
        soap::set_crossfade_mode(&lan, host, true).unwrap();
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        let snap = snapshot::capture(&lan, &[house], &coordinator, 1).unwrap();
        assert_eq!(snap.members.len(), 2);
        sim.set_offline("Beta", true).unwrap();
        soap::set_crossfade_mode(&lan, host, false).unwrap();
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, host).unwrap());
        let report = snapshot::restore(&lan, &[house], &snap).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|(aspect, _)| *aspect == Aspect::Group)
        );
        assert!(report.restored.contains(&Aspect::Source), "{report:?}");
        assert!(report.restored.contains(&Aspect::Transport), "{report:?}");
        assert!(soap::get_crossfade_mode(&lan, host).unwrap());
    }
}
