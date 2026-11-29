//! A bonded room keeps its logical identity while scene source commands and
//! queue restoration address the physical player that actually owns its queue.

use fsonos_api::surface::scenes::{SceneDto, SceneSaveRequest};
use fsonos_api::{NoteCode, Surface};
use fsonos_core::HouseholdState;
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::MemStore;
use fsonos_proto::content::{BrowseSnapshot, browse_snapshot};
use fsonos_proto::control::{self as soap, MediaInfo, PositionInfo, TransportInfo};
use fsonos_proto::play_mode::{get_play_mode, set_play_mode};
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHandle, SimHousehold, SimModel, SimPlayerInfo, SimPlayerSpec};
use fsonos_types::{HouseholdId, PlayMode, PlayerId, TransportState};
use serde_json::json;
use std::time::Duration;

const RADIO: &str = "x-rincon-mp3radio://example.invalid/intervening-radio.mp3";

struct Bonded {
    sim: SimHandle,
    surface: Surface,
}

impl Bonded {
    fn new(generation: u8, policy: Policy) -> Self {
        let model = if generation == 1 {
            SimModel::Play5Gen1
        } else {
            SimModel::One
        };
        let players = [
            SimPlayerSpec::pair_with_hidden_coordinator("Alpha", model),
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
        let owner = sim
            .players()
            .iter()
            .find(|player| player.room == "Alpha" && player.hidden)
            .unwrap();
        let lan = sim.lan();
        for name in ["repeated", "repeated", "last"] {
            soap::enqueue_uri(
                &lan,
                owner.ip,
                &format!("x-file-cifs://example.invalid/{name}.flac"),
                "",
                0,
                false,
            )
            .unwrap();
        }
        let owner_id = PlayerId(owner.uuid.clone());
        soap::join_group(&lan, sim.player("Beta").unwrap().ip, &owner_id).unwrap();
        soap::play_from_queue(&lan, owner.ip, &owner_id).unwrap();
        set_play_mode(&lan, owner.ip, PlayMode::RepeatAll).unwrap();
        soap::seek_track(&lan, owner.ip, 2).unwrap();
        soap::play(&lan, owner.ip).unwrap();
        sim.advance(Duration::from_secs(17));
        let witness = sim.player("Alpha").unwrap().ip;
        let household = owner.household.clone();
        let surface = Surface::new(
            Box::new(lan),
            Box::new(move |transport| {
                let mut house = HouseholdState {
                    id: Some(HouseholdId(household.clone())),
                    ..HouseholdState::default()
                };
                house.apply_topology(
                    &get_zone_group_state(transport, witness)
                        .map_err(fsonos_core::CoreError::from)?,
                );
                Ok(vec![house])
            }),
            policy,
            Box::new(SystemClock),
        )
        .with_action_log(Box::new(MemStore::default()), "bonded-scene-test");
        Self { sim, surface }
    }

    fn owner(&self) -> &SimPlayerInfo {
        self.sim
            .players()
            .iter()
            .find(|player| player.room == "Alpha" && player.hidden)
            .unwrap()
    }

    fn queue(&self) -> BrowseSnapshot {
        browse_snapshot(&self.sim.lan(), self.owner().ip, "Q:0").unwrap()
    }

    fn playback(&self) -> Playback {
        let lan = self.sim.lan();
        let host = self.owner().ip;
        Playback {
            media: soap::get_media_info(&lan, host).unwrap(),
            position: soap::get_position_info(&lan, host).unwrap(),
            transport: soap::get_transport_info(&lan, host).unwrap(),
            mode: get_play_mode(&lan, host).unwrap(),
        }
    }

    fn capture(&self, client: &Client, backup: bool) -> SceneDto {
        let saved = if backup {
            self.surface
                .save_scene_with_queue_backups(client, "Bonded evening")
        } else {
            self.surface.save_scene(client, "Bonded evening")
        }
        .unwrap();
        assert_eq!(saved.groups.len(), 1);
        assert_eq!(saved.groups[0].coordinator, "Alpha");
        assert_eq!(saved.groups[0].members, ["Beta"]);
        let queue = saved.groups[0].source.queue.as_ref().unwrap();
        assert_eq!(queue.coordinator, self.owner().uuid);
        assert_eq!(
            queue.household.as_deref(),
            Some(self.owner().household.as_str())
        );
        assert_eq!((queue.track, queue.position_secs), (2, 17));
        saved
    }

    fn edit(&self, client: &Client, saved: &SceneDto, volumes: serde_json::Value) -> SceneDto {
        let request: SceneSaveRequest = serde_json::from_value(json!({
            "expected_revision": saved.revision,
            "groups": [{ "coordinator": "Alpha", "members": ["Beta"],
                "source": { "kind": "saved", "name": "Alpha" } }],
            "volumes": volumes
        }))
        .unwrap();
        let edited = self
            .surface
            .save_scene_with(client, "Bonded evening", &request)
            .unwrap();
        assert_eq!(edited.groups, saved.groups);
        edited
    }

    fn radio(&self) {
        let lan = self.sim.lan();
        set_play_mode(&lan, self.owner().ip, PlayMode::Normal).unwrap();
        soap::set_av_transport_uri(&lan, self.owner().ip, RADIO, "").unwrap();
        soap::play(&lan, self.owner().ip).unwrap();
    }

    fn reads_only(&self, from: usize) {
        let log = self.sim.soap_log();
        assert!(
            log[from..]
                .iter()
                .all(|call| { call.action.starts_with("Get") || call.action == "Browse" }),
            "unexpected writes: {:?}",
            &log[from..]
        );
    }

    fn source_writes_use_owner(&self, from: usize) {
        let log = self.sim.soap_log();
        let source_writes = log[from..]
            .iter()
            .filter(|call| {
                !call.action.starts_with("Get")
                    && call.action != "Browse"
                    && !matches!(call.action.as_str(), "SetVolume" | "SetMute")
            })
            .collect::<Vec<_>>();
        assert!(!source_writes.is_empty(), "expected a source change");
        assert!(
            source_writes
                .iter()
                .all(|call| call.player == self.owner().uuid),
            "source writes addressed another player: {source_writes:?}"
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Playback {
    media: MediaInfo,
    position: PositionInfo,
    transport: TransportInfo,
    mode: PlayMode,
}

fn uris(queue: &BrowseSnapshot) -> Vec<String> {
    queue
        .objects
        .iter()
        .map(|object| object.res.as_ref().unwrap().uri.clone())
        .collect()
}

#[test]
fn hidden_queue_owners_survive_scene_capture_edit_recall_and_undo_on_both_generations() {
    for generation in [1, 2] {
        for backup in [false, true] {
            let house = Bonded::new(generation, Policy::default());
            if backup {
                soap::pause(&house.sim.lan(), house.owner().ip).unwrap();
            }
            let original = house.playback();
            let original_queue = house.queue();
            let mark = house.sim.soap_log().len();
            let saved = house.capture(&Client::Cli, backup);
            let edited = house.edit(&Client::Cli, &saved, json!({"Alpha": 19, "Beta": 23}));
            house.reads_only(mark);
            assert_ne!(edited.revision, saved.revision);

            if backup {
                let lan = house.sim.lan();
                soap::enqueue_uri(
                    &lan,
                    house.owner().ip,
                    "x-file-cifs://example.invalid/intervening.flac",
                    "",
                    0,
                    false,
                )
                .unwrap();
                soap::seek_track(&lan, house.owner().ip, 4).unwrap();
                set_play_mode(&lan, house.owner().ip, PlayMode::Normal).unwrap();
                soap::play(&lan, house.owner().ip).unwrap();
                house.sim.advance(Duration::from_secs(9));
            } else {
                house.radio();
            }
            let before_apply = house.playback();
            let before_queue = house.queue();
            let mark = house.sim.soap_log().len();
            let applied = house
                .surface
                .apply_scene(&Client::Cli, "Bonded evening")
                .unwrap();
            assert!(applied.complete && applied.changed, "{applied:?}");
            house.source_writes_use_owner(mark);
            assert_eq!(uris(&house.queue()), uris(&original_queue));
            let recalled = house.playback();
            assert_eq!(
                (
                    recalled.position.track,
                    recalled.position.position_secs,
                    &recalled.position.uri,
                ),
                (
                    original.position.track,
                    original.position.position_secs,
                    &original.position.uri,
                )
            );
            assert_eq!(recalled.mode, PlayMode::RepeatAll);
            assert_eq!(recalled.transport.state, original.transport.state);
            if backup {
                assert!(
                    house.sim.soap_log()[mark..]
                        .iter()
                        .all(|call| call.action != "Play"),
                    "silent backup recall must not start playback"
                );
            } else {
                assert_eq!(
                    house.queue(),
                    original_queue,
                    "bookmarks never rebuild the queue"
                );
            }
            for (name, volume) in [("Alpha", 19), ("Beta", 23)] {
                assert_eq!(
                    soap::get_volume(&house.sim.lan(), house.sim.player(name).unwrap().ip).unwrap(),
                    volume
                );
            }

            let mark = house.sim.soap_log().len();
            let undone = house.surface.undo(&Client::Cli, false).unwrap().unwrap();
            assert!(undone.failures.is_empty(), "{undone:?}");
            house.source_writes_use_owner(mark);
            assert_eq!(uris(&house.queue()), uris(&before_queue));
            let after_undo = house.playback();
            assert_eq!(
                (
                    after_undo.position.track,
                    after_undo.position.position_secs,
                    &after_undo.position.uri,
                ),
                (
                    before_apply.position.track,
                    before_apply.position.position_secs,
                    &before_apply.position.uri,
                )
            );
            assert_eq!(after_undo.transport.state, before_apply.transport.state);
            if backup {
                assert_eq!(after_undo.mode, before_apply.mode);
            }
            assert_eq!(after_undo.media.uri, before_apply.media.uri);
            house.sim.shutdown();
        }
    }
}

#[test]
fn hidden_queue_recall_keeps_caller_and_writer_permissions_atomic() {
    for backup in [false, true] {
        for denied_writer in [false, true] {
            let policy =
                Policy::from_toml("[clients.\"tag:restricted\"]\ndeny = [\"seek\"]\n").unwrap();
            let house = Bonded::new(2, policy);
            let restricted = Client::Tailnet("tag:restricted".into());
            let cli = Client::Cli;
            let (writer, caller) = if denied_writer {
                (&restricted, &cli)
            } else {
                (&cli, &restricted)
            };
            house.capture(writer, backup);
            house.radio();
            let before = house.playback();
            let queue = house.queue();
            let mark = house.sim.soap_log().len();
            let applied = house.surface.apply_scene(caller, "Bonded evening").unwrap();
            assert!(!applied.changed, "{applied:?}");
            assert!(
                applied
                    .notes
                    .iter()
                    .any(|note| note.code == NoteCode::Skipped && note.detail.contains("seek")),
                "{applied:?}"
            );
            house.reads_only(mark);
            assert_eq!(house.playback(), before);
            assert_eq!(house.queue(), queue);
            house.sim.shutdown();
        }
    }
}

#[test]
fn hidden_owner_playback_applies_the_writers_cap_to_visible_rooms_before_sound() {
    for generation in [1, 2] {
        let policy = Policy::from_toml("[clients.\"tag:writer\"]\nmax_volume = 18\n").unwrap();
        let house = Bonded::new(generation, policy);
        let writer = Client::Tailnet("tag:writer".into());
        let saved = house.capture(&writer, false);
        house.edit(&writer, &saved, json!({}));
        house.radio();
        soap::stop(&house.sim.lan(), house.owner().ip).unwrap();
        for name in ["Alpha", "Beta"] {
            soap::set_volume(&house.sim.lan(), house.sim.player(name).unwrap().ip, 65).unwrap();
        }
        let mark = house.sim.soap_log().len();
        let applied = house
            .surface
            .apply_scene(&Client::Cli, "Bonded evening")
            .unwrap();
        assert!(applied.complete && applied.changed, "{applied:?}");
        assert_eq!(house.playback().transport.state, TransportState::Playing);
        let log = house.sim.soap_log();
        let calls = &log[mark..];
        let play = calls.iter().position(|call| call.action == "Play").unwrap();
        assert_eq!(calls[play].player, house.owner().uuid);
        for name in ["Alpha", "Beta"] {
            let primary = house.sim.player(name).unwrap();
            assert_eq!(soap::get_volume(&house.sim.lan(), primary.ip).unwrap(), 18);
            assert!(calls[..play].iter().any(|call| {
                call.player == primary.uuid
                    && call.action == "SetVolume"
                    && call
                        .args
                        .iter()
                        .any(|(key, value)| key == "DesiredVolume" && value == "18")
            }));
        }
        assert!(
            calls
                .iter()
                .filter(|call| call.action == "SetVolume")
                .all(|call| call.player != house.owner().uuid),
            "room levels belong to visible primaries, not the hidden queue owner"
        );
        house.sim.shutdown();
    }
}
