//! New saved playlists are composed independently of every live playing queue.

use fsonos_api::surface::queue::QueueTrackInput;
use fsonos_api::surface::sonos_playlists::{
    CreateSonosPlaylistRequest, PlaySonosPlaylistRequest, SonosPlaylistContentsRequest,
};
use fsonos_api::{ErrorCode, Surface};
use fsonos_core::clock::SystemClock;
use fsonos_core::policy::{Client, Policy};
use fsonos_core::store::{ActionFilter, MemStore};
use fsonos_core::{HouseholdState, control, inventory, playlists, resolve_room};
use fsonos_proto::content::{QUEUE, browse_all};
use fsonos_proto::play_mode::{get_play_mode, set_play_mode};
use fsonos_proto::{ProtoError, Transport, control as soap};
use fsonos_sim::{SimHandle, SimHousehold, SimModel, SimPlayerSpec};
use fsonos_types::PlayMode;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn sim() -> SimHandle {
    SimHousehold::builder()
        .s1([
            SimPlayerSpec::new("Den", SimModel::Play5Gen1),
            SimPlayerSpec::new("Office", SimModel::Play5Gen1),
        ])
        .s2([
            SimPlayerSpec::new("Den", SimModel::One),
            SimPlayerSpec::new("Office", SimModel::Play1),
        ])
        .spawn()
        .unwrap()
}

fn households(sim: &SimHandle) -> Vec<HouseholdState> {
    inventory::survey(&sim.lan(), &[], Duration::from_millis(500))
        .unwrap()
        .households
}

fn surface(
    transport: Box<dyn Transport + Send + Sync>,
    houses: &[HouseholdState],
    policy: Policy,
) -> Surface {
    let houses = houses.to_vec();
    Surface::new(
        transport,
        Box::new(move |_| Ok(houses.clone())),
        policy,
        Box::new(SystemClock),
    )
    .with_action_log(Box::new(MemStore::default()), "playlist-creation")
}

fn request(zone: &str) -> CreateSonosPlaylistRequest {
    CreateSonosPlaylistRequest {
        zone: zone.into(),
        title: " Evening & friends ".into(),
        tracks: [
            ("spotify:track:0000000000000000000001", "First & last"),
            ("spotify:episode:0000000000000000000002", "Episode <two>"),
            ("spotify:track:0000000000000000000001", "First & last"),
        ]
        .into_iter()
        .map(|(source, title)| QueueTrackInput {
            source_uri: source.into(),
            title: Some(title.into()),
        })
        .collect(),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn selected_music_creates_a_distinct_playlist_without_touching_active_queues_on_s1_and_s2() {
    for generation in ["S1", "S2"] {
        let sim = sim();
        let initial = households(&sim);
        let lead = resolve_room(&initial, &format!("Den@{generation}")).unwrap();
        let member = resolve_room(&initial, &format!("Office@{generation}")).unwrap();
        soap::join_group(&sim.lan(), member.player.ip, &lead.coordinator.id).unwrap();
        let houses = households(&sim);
        let zone = format!("Office@{generation}");
        let target = resolve_room(&houses, &zone).unwrap();
        let host = target.coordinator.ip;
        let existing = playlists::list(&sim.lan(), &houses, &target.coordinator.id).unwrap();
        surface(Box::new(sim.lan()), &houses, Policy::default())
            .play_sonos_playlist(
                &Client::McpStdio,
                &PlaySonosPlaylistRequest {
                    zone: zone.clone(),
                    playlist: "SQ:7".into(),
                },
            )
            .unwrap();
        soap::pause(&sim.lan(), host).unwrap();
        soap::seek_position(&sim.lan(), host, 17).unwrap();
        set_play_mode(&sim.lan(), host, PlayMode::ShuffleRepeatOne).unwrap();
        soap::set_volume(&sim.lan(), host, 80).unwrap();
        let before_queue = browse_all(&sim.lan(), host, QUEUE).unwrap();
        let before_playback =
            control::playback(&sim.lan(), &houses, &target.coordinator.id).unwrap();
        let other = resolve_room(
            &houses,
            if generation == "S1" {
                "Den@S2"
            } else {
                "Den@S1"
            },
        )
        .unwrap();
        let other_catalog = playlists::list(&sim.lan(), &houses, &other.coordinator.id).unwrap();
        let policy = Policy::from_toml("[clients.\"mcp-stdio\"]\nallow=['read','house-config']\ndeny=['play','add_to_queue','set_volume']\n").unwrap();
        let s = surface(Box::new(sim.lan()), &houses, policy);
        let start = sim.soap_log().len();
        let created = s
            .create_sonos_playlist(&Client::McpStdio, &request(&zone))
            .unwrap();
        assert_eq!(created.zone, "Den");
        assert_eq!(created.total, 3);
        assert_eq!(created.playlist.title, "Evening & friends");
        assert!(!existing.iter().any(|item| item.id == created.playlist.id));
        let page = s
            .sonos_playlist_contents(
                &Client::McpStdio,
                &SonosPlaylistContentsRequest {
                    zone: zone.clone(),
                    playlist: created.playlist.id.clone(),
                    offset: 0,
                    limit: 100,
                    expected_revision: None,
                },
            )
            .unwrap();
        assert_eq!(page.revision, created.revision);
        assert_eq!(page.total, 3);
        assert_eq!(
            page.items
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            ["First & last", "Episode <two>", "First & last"]
        );
        assert_eq!(page.items[0].uri, page.items[2].uri);
        assert!(page.items[1].uri.as_deref().unwrap().contains("episode"));
        let calls = sim.soap_log();
        let writes: Vec<_> = calls[start..]
            .iter()
            .filter(|entry| entry.action != "Browse" && !entry.action.starts_with("Get"))
            .collect();
        assert_eq!(
            writes
                .iter()
                .map(|entry| entry.action.as_str())
                .collect::<Vec<_>>(),
            [
                "CreateSavedQueue",
                "AddURIToSavedQueue",
                "AddURIToSavedQueue"
            ]
        );
        assert!(
            writes
                .iter()
                .all(|entry| entry.player == target.coordinator.id.0)
        );
        assert_eq!(browse_all(&sim.lan(), host, QUEUE).unwrap(), before_queue);
        assert_eq!(
            control::playback(&sim.lan(), &houses, &target.coordinator.id).unwrap(),
            before_playback
        );
        assert_eq!(
            get_play_mode(&sim.lan(), host).unwrap(),
            PlayMode::ShuffleRepeatOne
        );
        assert_eq!(soap::get_volume(&sim.lan(), host).unwrap(), 80);
        assert_eq!(
            playlists::list(&sim.lan(), &houses, &other.coordinator.id).unwrap(),
            other_catalog
        );
        assert!(created.logged);
        let actions = s
            .recent_actions(&Client::Cli, &ActionFilter::default())
            .unwrap();
        assert!(actions.iter().any(
            |row| row.action.intent.starts_with("create_sonos_playlist:")
                && row.action.before_state.is_none()
        ));
        let repeated = s
            .create_sonos_playlist(&Client::McpStdio, &request(&zone))
            .unwrap();
        assert_ne!(
            repeated.playlist.id, created.playlist.id,
            "equal titles never overwrite"
        );
    }
}

struct Interrupt {
    inner: fsonos_sim::SimLan,
    create_lost: bool,
    appends: AtomicUsize,
}

impl Transport for Interrupt {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        if action.contains("#AddURIToSavedQueue")
            && self.appends.fetch_add(1, Ordering::SeqCst) == 1
        {
            return Err(ProtoError::SoapFault {
                code: 501,
                reason: "synthetic second-append refusal".into(),
            });
        }
        let result = self.inner.soap_post(host, path, action, body)?;
        if self.create_lost && action.contains("#CreateSavedQueue") {
            return Err(ProtoError::Network {
                target: "simulated acknowledgement".into(),
                detail: "lost after create".into(),
            });
        }
        Ok(result)
    }

    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }
}

#[test]
fn interrupted_creation_retains_progress_and_never_replays_or_deletes() {
    for create_lost in [false, true] {
        let sim = sim();
        let houses = households(&sim);
        let target = resolve_room(&houses, "Den@S2").unwrap();
        let before = playlists::list(&sim.lan(), &houses, &target.coordinator.id).unwrap();
        let s = surface(
            Box::new(Interrupt {
                inner: sim.lan(),
                create_lost,
                appends: AtomicUsize::new(0),
            }),
            &houses,
            Policy::default(),
        );
        let start = sim.soap_log().len();
        let failure = s
            .create_sonos_playlist(&Client::McpStdio, &request("Den@S2"))
            .unwrap_err();
        assert_eq!(failure.code, ErrorCode::OutcomeUncertain);
        let after = playlists::list(&sim.lan(), &houses, &target.coordinator.id).unwrap();
        let created: Vec<_> = after
            .iter()
            .filter(|item| !before.iter().any(|old| old.id == item.id))
            .collect();
        assert_eq!(created.len(), 1);
        let page = playlists::contents(
            &sim.lan(),
            &houses,
            &target.coordinator.id,
            &created[0].id,
            0,
            100,
            None,
        )
        .unwrap();
        assert_eq!(page.total, if create_lost { 1 } else { 2 });
        if !create_lost {
            assert!(failure.detail.contains(&created[0].id));
            assert!(failure.detail.contains("2 of 3"));
        }
        assert!(failure.hint.contains("do not repeat"));
        let calls = sim.soap_log();
        assert_eq!(
            calls[start..]
                .iter()
                .filter(|entry| entry.action == "CreateSavedQueue")
                .count(),
            1
        );
        assert!(
            !calls[start..]
                .iter()
                .any(|entry| entry.action == "DestroyObject"
                    || entry.action == "RemoveAllTracksFromQueue")
        );
    }
}

#[test]
fn creation_uses_catalog_save_authority_and_validates_all_tracks_before_io() {
    struct NoIo;
    impl Transport for NoIo {
        fn soap_post(&self, _: IpAddr, _: &str, _: &str, _: &str) -> Result<String, ProtoError> {
            panic!("no speaker I/O")
        }
    }
    for rule in [
        "deny=['save_sonos_playlist']",
        "deny=['house-config']",
        "allow=['read']",
    ] {
        let policy = Policy::from_toml(&format!("[clients.\"mcp-stdio\"]\n{rule}\n")).unwrap();
        let failure = surface(Box::new(NoIo), &[], policy)
            .create_sonos_playlist(&Client::McpStdio, &request("Den"))
            .unwrap_err();
        assert_eq!(failure.code, ErrorCode::PolicyDenied);
    }
    let mut invalid = request("Den");
    invalid.tracks[2].source_uri = "spotify:album:0000000000000000000001".into();
    assert!(
        surface(Box::new(NoIo), &[], Policy::default())
            .create_sonos_playlist(&Client::McpStdio, &invalid)
            .is_err()
    );
}
