//! The restarted API restores with the saved initiator's current policy.

use super::*;

fn restarted(h: &House) -> Arc<Surface> {
    let rooms = Arc::clone(&h.rooms);
    Arc::new(
        Surface::new(
            Box::new(h.sim.lan()),
            Box::new(move |_| Ok(rooms.lock().unwrap().clone())),
            Policy::from_toml(
                "[defaults]\nmax_volume = 11\n[clients.\"mcp-stdio\"]\nmax_volume = 7\n[clients.cli]\ncapped = false\n",
            )
            .unwrap(),
            Box::new(SystemClock),
        )
        .with_sleep(Sleep::default().saved_in(h.scratch.path())),
    )
}

fn forget_legacy_clients(h: &House) {
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.scratch.path()).unwrap()).unwrap();
    for timer in saved["timers"].as_array_mut().unwrap() {
        timer.as_object_mut().unwrap().remove("client");
    }
    for fade in saved["fades"].as_array_mut().unwrap() {
        fade["timer"].as_object_mut().unwrap().remove("client");
    }
    std::fs::write(h.scratch.path(), serde_json::to_vec(&saved).unwrap()).unwrap();
}

#[test]
fn restart_restores_as_the_saved_client_and_caps_legacy_files_without_provenance() {
    for s2 in [false, true] {
        for client in [Some(Client::McpStdio), Some(Client::Cli), None] {
            let h = House::new(s2);
            let saved = crash_as(&h, "#Pause", 1, client.as_ref().unwrap_or(&Client::Cli));
            assert_eq!(levels(&h), (0, 0));
            if let Some(client) = &client {
                assert_eq!(saved.timers[0].client.as_deref(), Some(client.key()));
                assert_eq!(saved.fades[0].timer.client.as_deref(), Some(client.key()));
            } else {
                forget_legacy_clients(&h);
            }
            let expected = match &client {
                Some(Client::McpStdio) => (7, 7),
                Some(Client::Cli) => (30, 20),
                _ => (11, 11),
            };
            let before = h.sim.soap_log().len();
            assert_eq!(restarted(&h).adopt_sleep_timers(), 0);
            assert_eq!(levels(&h), expected);
            assert!(read(&h).fades.is_empty());
            assert!(read(&h).timers.is_empty());
            assert!(
                h.sim.soap_log()[before..]
                    .iter()
                    .all(|entry| entry.action != "Pause")
            );
        }
    }
}

#[test]
fn restart_caps_unchanged_original_levels_and_preserves_a_newer_listener_level() {
    for s2 in [false, true] {
        for manual in [false, true] {
            let h = House::new(s2);
            let saved = crash_as(&h, "#Pause", 1, &Client::McpStdio);
            let journal = serde_json::to_value(&saved.fades[0]).unwrap();
            assert!(journal["levels"].as_array().unwrap().iter().any(|level| {
                level["original"] == 30 && level["confirmed"] == 30 && level["pending"] == 0
            }));
            // A restore may have reached the original level before a crash.
            // It is still owned evidence, but must now obey the lower cap.
            soap::set_volume(&h.sim.lan(), h.ip("RecoverA"), if manual { 47 } else { 30 }).unwrap();
            assert_eq!(restarted(&h).adopt_sleep_timers(), 0);
            assert_eq!(levels(&h), (if manual { 47 } else { 7 }, 7));
            assert!(read(&h).fades.is_empty());
            assert!(read(&h).timers.is_empty());
        }
    }
}
