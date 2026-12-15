//! Crossfade through the shared surface and real virtual-player sockets.

use fsonos_api::surface::queue::CrossfadeRequest;
use fsonos_api::{ErrorCode, Surface};
use fsonos_core::HouseholdState;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::{ActionFilter, MemStore};
use fsonos_proto::control as soap;
use fsonos_proto::control::{get_crossfade_mode, set_crossfade_mode};
use fsonos_proto::topology::get_zone_group_state;
use fsonos_proto::{ProtoError, Transport};
use fsonos_sim::{SimHandle, SimHousehold, SimLan, SimModel, SimPlayerSpec};
use fsonos_types::PlayerId;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const RADIO: &str = "x-rincon-mp3radio://example.invalid/other.mp3";

#[derive(Debug, Clone, Copy)]
enum Fault {
    None,
    LostReply,
    MalformedReply,
    FailedReadBack,
    SourceChanged,
    SettingChangedBeforeWrite,
    SettingChangedAfterReadBack,
    SourceChangedAfterReadBack,
    AfterSettingUnavailable,
    AfterRoomUnavailable,
}

struct Wired {
    lan: SimLan,
    fault: Fault,
    writes: Arc<AtomicUsize>,
    reads: AtomicUsize,
    after_reads: AtomicUsize,
    member: IpAddr,
}

impl Transport for Wired {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let setting = action.ends_with("#SetCrossfadeMode\"");
        let reading = action.ends_with("#GetCrossfadeMode\"");
        let after_write = self.writes.load(Ordering::Acquire) > 0;
        let after_read =
            (reading && after_write).then(|| self.after_reads.fetch_add(1, Ordering::AcqRel));
        if reading
            && (matches!(self.fault, Fault::FailedReadBack) && after_write
                || matches!(self.fault, Fault::AfterSettingUnavailable)
                    && after_read.is_some_and(|read| read > 0))
        {
            return Err(ProtoError::Network {
                target: "virtual crossfade reader".into(),
                detail: "injected read-back failure".into(),
            });
        }
        if after_write
            && matches!(self.fault, Fault::AfterRoomUnavailable)
            && host == self.member
            && action.ends_with("#GetVolume\"")
        {
            return Err(ProtoError::Network {
                target: "virtual member volume reader".into(),
                detail: "injected after-state failure".into(),
            });
        }
        if setting {
            self.writes.fetch_add(1, Ordering::AcqRel);
        }
        let response = self.lan.soap_post(host, path, action, body)?;
        if reading
            && self.reads.fetch_add(1, Ordering::AcqRel) == 1
            && matches!(self.fault, Fault::SettingChangedBeforeWrite)
        {
            // An independent controller changes the mode during undo capture.
            set_crossfade_mode(&self.lan, host, true)?;
        }
        if after_read == Some(0) {
            match self.fault {
                Fault::SettingChangedAfterReadBack => set_crossfade_mode(&self.lan, host, false)?,
                Fault::SourceChangedAfterReadBack => {
                    soap::set_av_transport_uri(&self.lan, host, RADIO, "")?;
                }
                _ => {}
            }
        }
        if setting {
            match self.fault {
                Fault::LostReply => {
                    return Err(ProtoError::Network {
                        target: "virtual crossfade writer".into(),
                        detail: "the successful reply was lost".into(),
                    });
                }
                Fault::MalformedReply => return Ok("not a SOAP response".into()),
                Fault::SourceChanged => soap::set_av_transport_uri(&self.lan, host, RADIO, "")?,
                _ => {}
            }
        }
        Ok(response)
    }
}

fn setup(generation: u8, fault: Fault) -> (SimHandle, Surface, Arc<AtomicUsize>) {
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
    let alpha = sim.player("Alpha").unwrap();
    let coordinator = PlayerId(alpha.uuid.clone());
    let host = alpha.ip;
    for name in ["first", "second", "third"] {
        soap::enqueue_uri(
            &lan,
            host,
            &format!("x-file-cifs://example.invalid/{name}.flac"),
            "",
            0,
            false,
        )
        .unwrap();
    }
    soap::set_av_transport_uri(
        &lan,
        sim.player("Beta").unwrap().ip,
        &format!("x-rincon:{}", coordinator.0),
        "",
    )
    .unwrap();
    soap::play_from_queue(&lan, host, &coordinator).unwrap();
    soap::seek_track(&lan, host, 2).unwrap();
    soap::play(&lan, host).unwrap();
    sim.advance(Duration::from_secs(17));
    let mut household = HouseholdState::default();
    household.apply_topology(&get_zone_group_state(&lan, host).unwrap());
    let writes = Arc::new(AtomicUsize::new(0));
    let surface = Surface::new(
        Box::new(Wired {
            lan,
            fault,
            writes: Arc::clone(&writes),
            reads: AtomicUsize::new(0),
            after_reads: AtomicUsize::new(0),
            member: sim.player("Beta").unwrap().ip,
        }),
        Box::new(move |_| Ok(vec![household.clone()])),
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(MemStore::default()), "test");
    (sim, surface, writes)
}

fn ask(wanted: bool) -> CrossfadeRequest {
    CrossfadeRequest {
        zone: "Beta".into(),
        enabled: wanted,
        expected_enabled: None,
    }
}

#[test]
fn unchanged_and_stale_settings_send_no_write() {
    let (sim, surface, writes) = setup(1, Fault::None);
    assert!(
        !surface
            .set_crossfade(&Client::Cli, &ask(false))
            .unwrap()
            .changed
    );
    let request = CrossfadeRequest {
        expected_enabled: Some(true),
        ..ask(true)
    };
    assert_eq!(
        surface
            .set_crossfade(&Client::Cli, &request)
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(writes.load(Ordering::Acquire), 0);
    assert!(surface.undo(&Client::Cli, false).unwrap().is_none());
    sim.shutdown();
}

#[test]
fn a_crossfade_change_can_be_explicitly_undone() {
    for generation in [1, 2] {
        let (sim, surface, _) = setup(generation, Fault::None);
        surface
            .set_crossfade(
                &Client::Cli,
                &CrossfadeRequest {
                    expected_enabled: Some(false),
                    ..ask(true)
                },
            )
            .unwrap();
        let report = surface.undo(&Client::Cli, false).unwrap().unwrap();
        assert!(report.failures.is_empty(), "{report:?}");
        assert!(!get_crossfade_mode(&sim.lan(), sim.player("Alpha").unwrap().ip).unwrap());
        sim.shutdown();
    }
}

#[test]
fn later_changes_and_incomplete_reads_do_not_become_undo_ownership() {
    for generation in [1, 2] {
        for fault in [
            Fault::SettingChangedAfterReadBack,
            Fault::SourceChangedAfterReadBack,
            Fault::AfterSettingUnavailable,
            Fault::AfterRoomUnavailable,
        ] {
            let (sim, surface, writes) = setup(generation, fault);
            let result = surface.set_crossfade(&Client::Cli, &ask(true)).unwrap();
            assert!(result.changed && result.logged, "{fault:?}: {result:?}");
            assert_eq!(writes.load(Ordering::Acquire), 1, "{fault:?}");
            let log = surface
                .recent_actions(&Client::Cli, &ActionFilter::default())
                .unwrap();
            let saved = fsonos_core::actions::BeforeState::parse(
                log[0].action.before_state.as_deref().unwrap(),
            )
            .unwrap();
            assert!(saved.not_undoable.is_some(), "{fault:?}: {saved:?}");
            let calls = sim.soap_log().len();
            for force in [false, true] {
                assert!(
                    surface.undo_forced(&Client::Cli, false, force).is_err(),
                    "{fault:?}, force={force}"
                );
            }
            assert_eq!(sim.soap_log().len(), calls, "{fault:?}");
            let host = sim.player("Alpha").unwrap().ip;
            assert_eq!(
                get_crossfade_mode(&sim.lan(), host).unwrap(),
                !matches!(fault, Fault::SettingChangedAfterReadBack)
            );
            if matches!(fault, Fault::SourceChangedAfterReadBack) {
                assert_eq!(soap::get_media_info(&sim.lan(), host).unwrap().uri, RADIO);
            }
            sim.shutdown();
        }
    }
}

#[test]
fn a_subsequent_crossfade_change_blocks_normal_undo() {
    let (sim, surface, writes) = setup(2, Fault::None);
    surface.set_crossfade(&Client::Cli, &ask(true)).unwrap();
    let host = sim.player("Alpha").unwrap().ip;
    set_crossfade_mode(&sim.lan(), host, false).unwrap();
    let calls = sim.soap_log().len();
    assert!(surface.undo(&Client::Cli, false).is_err());
    assert!(!get_crossfade_mode(&sim.lan(), host).unwrap());
    assert_eq!(writes.load(Ordering::Acquire), 1);
    assert!(
        sim.soap_log()[calls..]
            .iter()
            .all(|call| call.action.starts_with("Get") || call.action == "Browse")
    );
    sim.shutdown();
}

#[test]
fn lost_and_malformed_write_replies_are_read_back_without_replay() {
    for fault in [Fault::LostReply, Fault::MalformedReply] {
        let (sim, surface, writes) = setup(2, fault);
        let result = surface.set_crossfade(&Client::Cli, &ask(true)).unwrap();
        assert!(result.changed && result.recovered && result.state.enabled);
        assert_eq!(writes.load(Ordering::Acquire), 1);
        sim.shutdown();
    }
}

#[test]
fn failed_confirmation_or_new_source_remains_uncertain_with_one_write() {
    for fault in [Fault::FailedReadBack, Fault::SourceChanged] {
        let (sim, surface, writes) = setup(2, fault);
        let error = surface.set_crossfade(&Client::Cli, &ask(true)).unwrap_err();
        assert_eq!(error.code, ErrorCode::OutcomeUncertain);
        assert!(!error.retryable());
        assert_eq!(writes.load(Ordering::Acquire), 1);
        let log = surface
            .recent_actions(&Client::Cli, &ActionFilter::default())
            .unwrap();
        assert!(
            log[0]
                .action
                .before_state
                .as_ref()
                .is_some_and(|before| before.contains("uncertain crossfade"))
        );
        sim.shutdown();
    }
}

#[test]
fn changed_preconditions_and_policy_denials_do_not_dispatch() {
    let (sim, surface, writes) = setup(2, Fault::SettingChangedBeforeWrite);
    assert!(surface.set_crossfade(&Client::Cli, &ask(true)).is_err());
    assert_eq!(writes.load(Ordering::Acquire), 0);
    assert_eq!(
        surface
            .set_crossfade(&Client::Unknown, &ask(true))
            .unwrap_err()
            .code,
        ErrorCode::PolicyDenied
    );
    assert_eq!(writes.load(Ordering::Acquire), 0);
    sim.shutdown();
}

#[test]
fn refusals_and_ignored_writes_do_not_report_success() {
    for ignored in [false, true] {
        let (sim, surface, writes) = setup(2, Fault::None);
        if ignored {
            sim.ignore_action("Alpha", "SetCrossfadeMode").unwrap();
        } else {
            sim.upnp_fault("Alpha", "SetCrossfadeMode", 401).unwrap();
        }
        let error = surface.set_crossfade(&Client::Cli, &ask(true)).unwrap_err();
        assert_eq!(
            error.code,
            if ignored {
                ErrorCode::OutcomeUncertain
            } else {
                ErrorCode::UpnpFault
            }
        );
        assert_eq!(writes.load(Ordering::Acquire), 1);
        assert!(!get_crossfade_mode(&sim.lan(), sim.player("Alpha").unwrap().ip).unwrap());
        sim.shutdown();
    }
}

#[test]
fn on_and_off_preserve_playback_on_both_generations() {
    for generation in [1, 2] {
        let (sim, surface, writes) = setup(generation, Fault::None);
        let lan = sim.lan();
        let host = sim.player("Alpha").unwrap().ip;
        let position = soap::get_position_info(&lan, host).unwrap();
        let media = soap::get_media_info(&lan, host).unwrap();
        let transport = soap::get_transport_info(&lan, host).unwrap();
        let queue = fsonos_proto::content::browse_snapshot(&lan, host, "Q:0").unwrap();
        let level = soap::get_volume(&lan, host).unwrap();
        for wanted in [true, false] {
            let start = sim.soap_log().len();
            let result = surface.set_crossfade(&Client::Cli, &ask(wanted)).unwrap();
            assert!(result.changed && result.logged && !result.recovered);
            assert_eq!(result.state.enabled, wanted);
            assert_eq!(result.state.zone, "Alpha");
            assert!(result.state.queue_active);
            assert_eq!(soap::get_position_info(&lan, host).unwrap(), position);
            assert_eq!(soap::get_media_info(&lan, host).unwrap(), media);
            assert_eq!(soap::get_transport_info(&lan, host).unwrap(), transport);
            assert_eq!(soap::get_volume(&lan, host).unwrap(), level);
            assert_eq!(
                fsonos_proto::content::browse_snapshot(&lan, host, "Q:0").unwrap(),
                queue
            );
            assert!(
                sim.soap_log()[start..]
                    .iter()
                    .all(|call| call.action.starts_with("Get")
                        || call.action == "Browse"
                        || call.action == "SetCrossfadeMode")
            );
        }
        assert_eq!(writes.load(Ordering::Acquire), 2);
        sim.shutdown();
    }
}

#[test]
fn paused_queues_and_radio_stay_selected_during_preconfiguration() {
    for radio in [false, true] {
        let (sim, surface, writes) = setup(2, Fault::None);
        let lan = sim.lan();
        let host = sim.player("Alpha").unwrap().ip;
        if radio {
            soap::set_av_transport_uri(&lan, host, RADIO, "").unwrap();
        } else {
            soap::pause(&lan, host).unwrap();
        }
        let media = soap::get_media_info(&lan, host).unwrap();
        let transport = soap::get_transport_info(&lan, host).unwrap();
        surface.set_crossfade(&Client::Cli, &ask(true)).unwrap();
        let observed = surface.get_crossfade(&Client::Unknown, "Beta").unwrap();
        assert_eq!(observed.queue_active, !radio);
        assert!(observed.enabled);
        assert_eq!(soap::get_media_info(&lan, host).unwrap(), media);
        assert_eq!(soap::get_transport_info(&lan, host).unwrap(), transport);
        assert_eq!(writes.load(Ordering::Acquire), 1);
        sim.shutdown();
    }
}
