//! Controller changes during refill or startup take precedence over auto-play.

use super::*;

#[derive(Clone, Copy)]
enum Change {
    RadioAfterAppend,
    SeekAfterAppend,
    PauseAfterSeek,
    ReplaceAfterAppend,
}

struct Listener<'a> {
    rig: &'a Rig,
    change: Change,
    added: Cell<bool>,
    owner_read: Cell<bool>,
    acted: Cell<bool>,
}

impl Transport for Listener<'_> {
    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let response = self.rig.lan.soap_post(host, path, action, body)?;
        if action.contains("#AddURIToQueue") {
            self.added.set(true);
        }
        if self.added.get() && action.contains("#GetMediaInfo") {
            self.owner_read.set(true);
        }
        // Intervene just after the accepted append's final revision read.
        let intervene = match self.change {
            Change::RadioAfterAppend | Change::SeekAfterAppend | Change::ReplaceAfterAppend => {
                self.owner_read.get() && action.contains("#Browse")
            }
            Change::PauseAfterSeek => action.contains("#Seek"),
        };
        if intervene && !self.acted.replace(true) {
            let lan = &self.rig.lan;
            match self.change {
                Change::RadioAfterAppend => {
                    soap::set_av_transport_uri(lan, host, "http://example.invalid/radio.mp3", "")?;
                    soap::play(lan, host)?;
                }
                Change::SeekAfterAppend => soap::seek_track(lan, host, 2)?,
                Change::PauseAfterSeek => {
                    soap::play(lan, host)?;
                    soap::pause(lan, host)?;
                }
                Change::ReplaceAfterAppend => {
                    soap::remove_track_range_from_queue(lan, host, 0, 5, 1)?;
                    soap::add_uri_to_queue(
                        lan,
                        host,
                        "http://example.invalid/owner.mp3",
                        "",
                        false,
                    )?;
                }
            }
        }
        Ok(response)
    }
}

#[test]
fn a_listener_can_change_the_source_cursor_or_successor_during_refill() {
    for s2 in [false, true] {
        for change in [
            Change::RadioAfterAppend,
            Change::SeekAfterAppend,
            Change::ReplaceAfterAppend,
        ] {
            let rig = Rig::new(s2);
            let mut feed = rig.feed();
            let listener = Listener {
                rig: &rig,
                change,
                added: Cell::new(false),
                owner_read: Cell::new(false),
                acted: Cell::new(false),
            };
            let start = rig.sim.soap_log().len();
            let result = rig.tick(&listener, &mut feed, &rig.event());
            assert!(listener.acted.get());
            let writes = rig.writes_since(start);
            let live = soap::get_transport_info(&rig.lan, rig.host).unwrap();
            match change {
                Change::RadioAfterAppend => {
                    assert_eq!(result.unwrap(), 1);
                    assert!(feed.dry_end.is_none());
                    assert_eq!(writes, ["AddURIToQueue", "SetAVTransportURI", "Play"]);
                    assert_eq!(live.state, TransportState::Playing);
                    assert_eq!(
                        soap::get_media_info(&rig.lan, rig.host).unwrap().uri,
                        "http://example.invalid/radio.mp3"
                    );
                }
                Change::SeekAfterAppend => {
                    assert_eq!(result.unwrap(), 1);
                    assert!(feed.dry_end.is_none());
                    assert_eq!(writes, ["AddURIToQueue", "Seek"]);
                    assert_eq!(live.state, TransportState::Stopped);
                    assert_eq!(
                        soap::get_position_info(&rig.lan, rig.host).unwrap().track,
                        2
                    );
                }
                Change::ReplaceAfterAppend => {
                    assert!(result.is_err());
                    assert_eq!(
                        writes,
                        [
                            "AddURIToQueue",
                            "RemoveTrackRangeFromQueue",
                            "AddURIToQueue"
                        ]
                    );
                    assert_eq!(live.state, TransportState::Stopped);
                    let queue = browse_snapshot(&rig.lan, rig.host, QUEUE).unwrap();
                    assert_eq!(
                        queue.objects[4].res.as_ref().unwrap().uri,
                        "http://example.invalid/owner.mp3"
                    );
                }
                Change::PauseAfterSeek => unreachable!(),
            }
        }
    }
}

#[test]
fn a_listener_pause_after_the_restart_seek_prevents_the_final_play() {
    for s2 in [false, true] {
        let rig = Rig::new(s2);
        let mut feed = rig.feed();
        let listener = Listener {
            rig: &rig,
            change: Change::PauseAfterSeek,
            added: Cell::new(false),
            owner_read: Cell::new(false),
            acted: Cell::new(false),
        };
        let start = rig.sim.soap_log().len();
        let result = rig.tick(&listener, &mut feed, &rig.event());
        assert!(listener.acted.get());
        assert!(matches!(result, Err(FeedError::RecoveryStopped(_))));
        assert_eq!(
            rig.writes_since(start),
            [
                "AddURIToQueue",
                "SetAVTransportURI",
                "SetPlayMode",
                "Seek",
                "Play",
                "Pause"
            ]
        );
        assert_eq!(
            soap::get_transport_info(&rig.lan, rig.host).unwrap().state,
            TransportState::Paused
        );
        assert!(!feed.is_active());
    }
}
