//! Native catalog authoring shares playback's independently verified DHCP
//! repair. All catalog reads and writes still use real simulator sockets.

use super::*;
use fsonos_core::{favorites, playlists};
use fsonos_proto::content::{QUEUE, browse_snapshot};

fn assert_playback_unchanged(f: &Fixture, before: &control::Playback) {
    let lan = f.sim.lan();
    assert_eq!(
        control::playback(&lan, &f.repaired(), &f.target).unwrap(),
        *before
    );
    assert_eq!(soap::get_volume(&lan, f.host).unwrap(), 31);
    assert_eq!(soap::get_media_info(&lan, f.peer).unwrap().uri, ORIGINAL);
    let queue = control::queue_removal::read(&lan, f.host).unwrap();
    assert_eq!(queue.uris, TRACKS);
}

#[test]
fn saved_playlists_can_be_saved_browsed_and_edited_after_a_verified_address_move() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let houses = f.repaired();
        let lan = f.sim.lan();
        let before = control::playback(&lan, &houses, &f.target).unwrap();
        let old_queue = browse_snapshot(&lan, f.host, QUEUE).unwrap();
        let t = f.evidence();
        let marker = f.sim.soap_log().len();
        let saved = playlists::save_queue(&t, &houses, &f.target, "Saved after DHCP").unwrap();
        let first = playlists::contents(&t, &houses, &f.target, &saved.id, 0, 1, None).unwrap();
        let fresh = playlists::contents(&lan, &houses, &f.target, &saved.id, 0, 1, None).unwrap();
        assert_eq!(first, fresh, "repair preserves the catalog revision");
        assert_eq!(first.total, 2);
        assert_eq!(first.next_offset, Some(1));
        let second = playlists::contents(
            &t,
            &houses,
            &f.target,
            &saved.id,
            1,
            1,
            Some(&first.revision),
        )
        .unwrap();
        assert_eq!(second.items[0].res.as_ref().unwrap().uri, TRACKS[1]);
        assert_eq!(second.next_offset, None);
        let moved =
            playlists::move_tracks(&t, &houses, &f.target, &saved.id, &first.revision, 1, 1, 3)
                .unwrap();
        assert!(moved.changed);
        let reordered =
            playlists::contents(&t, &houses, &f.target, &saved.id, 0, 10, None).unwrap();
        assert_eq!(
            reordered
                .items
                .iter()
                .map(|item| item.res.as_ref().unwrap().uri.as_str())
                .collect::<Vec<_>>(),
            [TRACKS[1], TRACKS[0]]
        );
        let shortened =
            playlists::remove_tracks(&t, &houses, &f.target, &saved.id, &reordered.revision, 1, 1)
                .unwrap();
        assert_eq!(shortened.total, 1);
        let renamed = playlists::rename(
            &t,
            &houses,
            &f.target,
            &saved.id,
            &shortened.revision,
            "Edited after DHCP",
        )
        .unwrap();
        assert_eq!(renamed.playlist.title, "Edited after DHCP");
        let current = playlists::contents(&t, &houses, &f.target, &saved.id, 0, 1, None).unwrap();
        playlists::remove(&t, &houses, &f.target, &saved.id, &current.revision).unwrap();
        assert_eq!(
            writes(&f.sim, marker),
            [
                "SaveQueue",
                "ReorderTracksInSavedQueue",
                "ReorderTracksInSavedQueue",
                "UpdateObject",
                "DestroyObject"
            ]
            .map(|verb| ("Target".into(), verb.into()))
        );
        assert_eq!(browse_snapshot(&lan, f.host, QUEUE).unwrap(), old_queue);
        assert_playback_unchanged(&f, &before);
        assert!(t.descriptions.borrow().len() > 1, "each proof stays fresh");
    }
}

#[test]
fn favorites_can_be_created_renamed_and_removed_through_the_repaired_endpoint() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let houses = f.repaired();
        let lan = f.sim.lan();
        let before = control::playback(&lan, &houses, &f.target).unwrap();
        let t = f.evidence();
        let marker = f.sim.soap_log().len();
        let preview = favorites::current(&t, &houses, &f.target).unwrap();
        assert_eq!(
            preview,
            favorites::current(&lan, &houses, &f.target).unwrap()
        );
        let saved = favorites::save_current(
            &t,
            &houses,
            &f.target,
            &preview.revision,
            "Station after DHCP",
        )
        .unwrap();
        let selected = favorites::inspect(&t, &houses, &f.target, &saved.favorite.id).unwrap();
        let renamed = favorites::rename(
            &t,
            &houses,
            &f.target,
            &saved.favorite.id,
            &selected.revision,
            "Renamed station",
        )
        .unwrap();
        assert_eq!(renamed.favorite.uri.as_deref(), Some(ORIGINAL));
        let selected = favorites::inspect(&t, &houses, &f.target, &saved.favorite.id).unwrap();
        favorites::remove(
            &t,
            &houses,
            &f.target,
            &saved.favorite.id,
            &selected.revision,
        )
        .unwrap();
        assert_eq!(
            writes(&f.sim, marker),
            ["CreateObject", "UpdateObject", "DestroyObject"]
                .map(|verb| ("Target".into(), verb.into()))
        );
        assert_playback_unchanged(&f, &before);
    }
}

#[test]
fn native_catalog_repairs_do_not_authorize_changed_or_unproved_endpoints() {
    for generation in [1, 2] {
        let f = Fixture::new(generation);
        let houses = f.repaired();
        let lan = f.sim.lan();
        let before = control::playback(&lan, &houses, &f.target).unwrap();
        let observed = playlists::contents(&lan, &houses, &f.target, "SQ:7", 0, 1, None).unwrap();
        let favorite = favorites::inspect(&lan, &houses, &f.target, "FV:2/0").unwrap();
        let cases = [
            (DescriptionFault::DuplicateUdn, f.stale.clone(), None),
            (DescriptionFault::Unavailable, f.stale.clone(), None),
            (
                DescriptionFault::None,
                set_member_attribute(&f.stale, &f.peer_id, "Location", &description_url(f.host)),
                None,
            ),
            (
                DescriptionFault::None,
                f.stale.clone(),
                Some(set_member_attribute(&f.stale, &f.target, "BootSeq", "999")),
            ),
        ];
        for (fault, topology, after_description) in cases {
            let mut t = f.evidence();
            t.fault = fault;
            t.topology = topology;
            t.after_description = after_description;
            let marker = f.sim.soap_log().len();
            assert!(
                playlists::rename(
                    &t,
                    &houses,
                    &f.target,
                    "SQ:7",
                    &observed.revision,
                    "Must not rename"
                )
                .is_err()
            );
            assert!(
                favorites::rename(
                    &t,
                    &houses,
                    &f.target,
                    "FV:2/0",
                    &favorite.revision,
                    "Must not rename"
                )
                .is_err()
            );
            assert!(
                writes(&f.sim, marker).is_empty(),
                "S{generation}: {fault:?}"
            );
            assert_playback_unchanged(&f, &before);
        }
    }
}
