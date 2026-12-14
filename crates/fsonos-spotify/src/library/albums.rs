//! Recover an album's tracks when its embedded page cannot cover the album.
//! Album metadata still comes from the owner's save, including its timestamp.

use super::coverage::Coverage;
use super::intake::invalid;
use super::{Fetch, LibraryRead};
use crate::SpotifyError;
use crate::client::SavedAlbum;

impl LibraryRead {
    pub(super) fn saved_album(&mut self, saved: SavedAlbum) -> Result<(), SpotifyError> {
        if let Some(restrictions) = &saved.album.restrictions {
            // Album-level denials retire the entire old completion cache,
            // including movements absent from this save's embedded page.
            // Only a canonical identity and well-formed restriction can
            // authorize that negative evidence.
            if saved.album.id.is_empty()
                || saved.album.id.len() > 128
                || !saved
                    .album
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric())
                || saved.album.uri != format!("spotify:album:{}", saved.album.id)
                || restrictions
                    .get("reason")
                    .is_some_and(|reason| !reason.is_string())
            {
                return Err(invalid("saved album has malformed restriction evidence"));
            }
            self.unavailable_albums.insert(saved.album.uri.clone());
        }
        if let Some(page) = &saved.album.tracks {
            self.unavailable
                .extend(page.items.iter().filter_map(|track| {
                    crate::client::unavailable_uri(
                        &track.uri,
                        track.is_local,
                        track.is_playable,
                        track.restrictions.as_ref(),
                        saved.album.restrictions.as_ref(),
                    )
                    .map(str::to_owned)
                }));
        }
        // The containing page still counts this save as a raw source entry.
        // Known-unavailable albums must neither contribute embedded tracks
        // nor trigger hydration that could lose the album's restriction.
        if saved.album.restrictions.is_some() {
            return Ok(());
        }
        let added_at = saved.added_unix();
        let mut coverage = Coverage {
            offset: Some(0),
            total: saved
                .album
                .tracks
                .as_ref()
                .map(|page| page.total)
                .filter(|total| *total > 0),
        };
        coverage.inherit((saved.album.total_tracks > 0).then_some(saved.album.total_tracks))?;
        let reload = saved.album.tracks.as_ref().is_none_or(|page| {
            page.offset != 0
                || (page.next.is_none()
                    && u32::try_from(page.items.len())
                        .is_ok_and(|count| coverage.total.is_some_and(|total| count < total)))
        });
        let first = self.endpoints.album_tracks(&saved.album.id, 0);
        let next = if reload {
            // Missing tracks are not an empty album. Re-read from zero rather
            // than append to an embedded fragment with unknown coverage.
            Some(first)
        } else if let Some(page) = &saved.album.tracks {
            let next = coverage.next(
                page.items.len(),
                &first,
                &self.endpoints,
                page.next.clone(),
                |offset| self.endpoints.album_tracks(&saved.album.id, offset),
            )?;
            self.items.extend(saved.library_items());
            next
        } else {
            None
        };
        if let Some(url) = next {
            let album = Box::new(crate::client::Album {
                tracks: None,
                ..saved.album
            });
            self.follow(Some(url), |url| {
                Fetch::AlbumTracks(url, album, added_at, coverage.total)
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Endpoints;
    use crate::library::Origin;
    use serde_json::{Value, json};

    const ALBUM: &str = "RecoveryAlbum000000001";

    fn track(number: u32) -> Value {
        json!({
            "id": format!("RecoveryTrack{number}"),
            "uri": format!("spotify:track:RecoveryTrack{number}"),
            "name": format!("Movement {number}"),
            "artists": [{ "name": "Test Performer" }],
            "disc_number": 1, "track_number": number,
            "duration_ms": 120_000, "is_playable": number != 2, "explicit": false
        })
    }

    fn page(numbers: &[u32], offset: u32, next: Option<String>) -> Value {
        json!({
            "items": numbers.iter().copied().map(track).collect::<Vec<_>>(),
            "offset": offset, "limit": 50, "total": 3, "next": Value::from(next)
        })
    }

    fn saved(embedded: Option<Value>) -> Value {
        json!({ "items": [{
            "added_at": "2025-01-15T20:31:02Z",
            "album": {
                "id": ALBUM, "uri": format!("spotify:album:{ALBUM}"),
                "name": "Test Album", "total_tracks": 3,
                "artists": [{ "name": "Test Album Artist" }],
                "genres": ["chamber music"], "release_date": "1982",
                "label": "Test Label", "tracks": Value::from(embedded)
            }
        }], "offset": 0, "total": 1, "next": null })
    }

    fn ingest(read: &mut LibraryRead, page: &Value) {
        read.ingest(&serde_json::to_vec(page).unwrap()).unwrap();
    }

    fn liked(read: &mut LibraryRead) {
        let url = Endpoints::default().saved_tracks(0);
        assert_eq!(read.next_url(), Some(url.as_str()));
        ingest(read, &json!({ "items": [], "total": 0, "next": null }));
    }

    fn assert_recovered(read: LibraryRead) {
        assert!(read.next_url().is_none());
        let items = read.into_items();
        assert_eq!(items.len(), 2, "unplayable entries stay excluded");
        assert_eq!(items[0].track_number, Some(1));
        assert_eq!(items[1].track_number, Some(3));
        for item in items {
            assert_eq!(item.album.as_deref(), Some("Test Album"));
            assert_eq!(item.album_artists, ["Test Album Artist"]);
            assert_eq!(item.artists, ["Test Performer"]);
            assert_eq!(item.origin, Origin::SavedAlbum);
            assert_eq!(item.added_at, Some(1_736_973_062));
            assert_eq!(item.release_year, Some(1982));
            assert_eq!(item.genres, ["chamber music"]);
            assert_eq!(item.label.as_deref(), Some("Test Label"));
            assert_eq!(item.duration_secs, Some(120));
        }
    }

    #[test]
    fn unavailable_hydration_discards_the_album_prefix_but_preserves_its_liked_copy() {
        for status in [404, 410] {
            let mut read = LibraryRead::default();
            assert!(!read.ingest_unavailable_album(status).unwrap());
            let next = Endpoints::default().album_tracks(ALBUM, 1);
            ingest(&mut read, &saved(Some(page(&[1], 0, Some(next.clone())))));
            assert!(!read.ingest_unavailable_album(status).unwrap());
            let mut liked = track(1);
            liked["album"] = json!({ "name": "Independently liked album" });
            ingest(
                &mut read,
                &json!({
                    "items": [{ "track": liked }], "offset": 0, "total": 1, "next": null
                }),
            );
            assert_eq!(read.next_url(), Some(next.as_str()));
            let before = serde_json::to_value(&read).unwrap();
            for transient in [401, 403, 408, 429, 500, 503] {
                assert!(!read.ingest_unavailable_album(transient).unwrap());
                assert_eq!(serde_json::to_value(&read).unwrap(), before);
            }
            assert!(read.ingest_unavailable_album(status).unwrap());
            assert!(read.next_url().is_none());
            assert_eq!(read.pages_read(), 3);
            let items = read.into_items();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].source_uri, "spotify:track:RecoveryTrack1");
            assert_eq!(items[0].origin, Origin::LikedTrack);
            assert_eq!(items[0].album.as_deref(), Some("Independently liked album"));
        }
    }

    #[test]
    fn album_content_flags_must_be_booleans_before_a_page_is_accepted() {
        for explicit in [
            None,
            Some(Value::Null),
            Some(json!(false)),
            Some(json!(true)),
        ] {
            for embedded in [true, false] {
                let mut read = LibraryRead::default();
                if !embedded {
                    ingest(&mut read, &saved(None));
                    liked(&mut read);
                }
                let outstanding = read.next_url().unwrap().to_owned();
                let before = read.items.clone();
                let pages = read.pages_read();
                let mut tracks = page(&[1, 2, 3], 0, None);
                if let Some(value) = &explicit {
                    tracks["items"][0]["explicit"] = value.clone();
                } else {
                    tracks["items"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("explicit");
                }
                let body = if embedded {
                    saved(Some(tracks))
                } else {
                    tracks
                };
                let result = read.ingest(&serde_json::to_vec(&body).unwrap());
                if let Some(explicit) = explicit.as_ref().and_then(Value::as_bool) {
                    result.unwrap();
                    if embedded {
                        liked(&mut read);
                    }
                    assert_eq!(read.into_items()[0].explicit, explicit);
                } else {
                    assert!(matches!(result, Err(SpotifyError::Decode(_))));
                    assert_eq!(read.items, before);
                    assert_eq!(read.pages_read(), pages);
                    assert_eq!(read.next_url(), Some(outstanding.as_str()));
                    let corrected = page(&[1, 2, 3], 0, None);
                    if embedded {
                        ingest(&mut read, &saved(Some(corrected)));
                        liked(&mut read);
                    } else {
                        ingest(&mut read, &corrected);
                    }
                    assert_recovered(read);
                }
            }
        }
    }

    #[test]
    fn absent_and_null_embedded_tracks_are_fetched_and_paged_with_save_metadata() {
        for absent in [false, true] {
            let mut body = saved(None);
            if absent {
                body["items"][0]["album"]
                    .as_object_mut()
                    .unwrap()
                    .remove("tracks");
            }
            let mut read = LibraryRead::default();
            ingest(&mut read, &body);
            liked(&mut read);
            let first = Endpoints::default().album_tracks(ALBUM, 0);
            assert_eq!(read.next_url(), Some(first.as_str()));
            let next = Endpoints::default().album_tracks(ALBUM, 2);
            ingest(&mut read, &page(&[1, 2], 0, Some(next.clone())));
            assert_eq!(read.next_url(), Some(next.as_str()));
            ingest(&mut read, &page(&[3], 2, None));
            assert_eq!(read.pages_read(), 4);
            assert_recovered(read);
        }
    }

    #[test]
    fn truncated_or_noninitial_embedded_pages_restart_without_duplicating_the_fragment() {
        for embedded in [page(&[], 0, None), page(&[1], 0, None), page(&[3], 2, None)] {
            let mut read = LibraryRead::default();
            ingest(&mut read, &saved(Some(embedded)));
            liked(&mut read);
            let first = Endpoints::default().album_tracks(ALBUM, 0);
            assert_eq!(read.next_url(), Some(first.as_str()));
            ingest(&mut read, &page(&[1, 2, 3], 0, None));
            assert_recovered(read);
        }
    }

    #[test]
    fn complete_embedded_pages_need_no_extra_request() {
        let mut read = LibraryRead::default();
        ingest(&mut read, &saved(Some(page(&[1, 2, 3], 0, None))));
        liked(&mut read);
        assert_eq!(read.pages_read(), 2);
        assert_recovered(read);
    }

    #[test]
    fn declared_album_restrictions_skip_embedded_tracks_and_hydration() {
        for embedded in [
            None,
            Some(page(&[1], 0, None)),
            Some(page(&[1, 2, 3], 0, None)),
        ] {
            let mut body = saved(embedded);
            body["items"][0]["album"]["restrictions"] = json!({ "reason": "market" });
            let mut read = LibraryRead::default();
            ingest(&mut read, &body);
            liked(&mut read);
            assert!(
                read.next_url().is_none(),
                "restricted saves need no track fetch"
            );
            assert_eq!(read.pages_read(), 2);
            assert_eq!(
                read.unavailable_albums,
                std::collections::HashSet::from([format!("spotify:album:{ALBUM}")])
            );
            assert!(read.into_items().is_empty());
        }
    }

    #[test]
    fn a_valid_embedded_continuation_is_followed_without_refetching_its_prefix() {
        let mut read = LibraryRead::default();
        let next = Endpoints::default().album_tracks(ALBUM, 2);
        let embedded = page(&[1, 2], 0, Some(next.clone()));
        ingest(&mut read, &saved(Some(embedded)));
        liked(&mut read);
        assert_eq!(read.next_url(), Some(next.as_str()));
        ingest(&mut read, &page(&[3], 2, None));
        assert_eq!(read.pages_read(), 3);
        assert_recovered(read);
    }

    #[test]
    fn missing_count_is_not_proof_that_an_album_has_no_tracks() {
        let mut body = saved(None);
        body["items"][0]["album"]
            .as_object_mut()
            .unwrap()
            .remove("total_tracks");
        let mut read = LibraryRead::default();
        ingest(&mut read, &body);
        liked(&mut read);
        let first = Endpoints::default().album_tracks(ALBUM, 0);
        assert_eq!(read.next_url(), Some(first.as_str()));
        ingest(&mut read, &page(&[1, 2, 3], 0, None));
        assert_recovered(read);
    }

    #[test]
    fn hydration_retains_album_total_when_every_track_page_omits_it() {
        let mut read = LibraryRead::default();
        ingest(&mut read, &saved(None));
        liked(&mut read);
        for number in 1..=3 {
            let expected = Endpoints::default().album_tracks(ALBUM, number - 1);
            assert_eq!(read.next_url(), Some(expected.as_str()));
            let mut body = page(&[number], number - 1, None);
            body.as_object_mut().unwrap().remove("total");
            ingest(&mut read, &body);
        }
        assert_eq!(read.pages_read(), 5);
        assert_recovered(read);
    }

    #[test]
    fn embedded_continuations_cannot_skip_or_repeat_raw_track_positions() {
        for offset in [0, 1, 3] {
            let mut read = LibraryRead::default();
            let wrong = Endpoints::default().album_tracks(ALBUM, offset);
            let body = saved(Some(page(&[1, 2], 0, Some(wrong))));
            assert!(read.ingest(&serde_json::to_vec(&body).unwrap()).is_err());
            assert!(read.items.is_empty());
            assert_eq!(read.pages_read(), 0);
            assert_eq!(read.pending.len(), 2);
            let right = Endpoints::default().album_tracks(ALBUM, 2);
            ingest(
                &mut read,
                &saved(Some(page(&[1, 2], 0, Some(right.clone())))),
            );
            liked(&mut read);
            assert_eq!(read.next_url(), Some(right.as_str()));
            let mut tail = page(&[3], 2, None);
            tail.as_object_mut().unwrap().remove("total");
            ingest(&mut read, &tail);
            assert_recovered(read);
        }
    }

    #[test]
    fn conflicting_album_and_embedded_totals_leave_the_save_page_pending() {
        let mut read = LibraryRead::default();
        let next = Endpoints::default().album_tracks(ALBUM, 2);
        let mut embedded = page(&[1, 2], 0, Some(next.clone()));
        embedded["total"] = 2.into();
        let body = saved(Some(embedded));
        assert!(read.ingest(&serde_json::to_vec(&body).unwrap()).is_err());
        assert!(read.items.is_empty());
        assert_eq!(read.pages_read(), 0);
        let initial = Endpoints::default().saved_albums(0);
        assert_eq!(read.next_url(), Some(initial.as_str()));
        ingest(&mut read, &saved(Some(page(&[1, 2], 0, Some(next)))));
        liked(&mut read);
        ingest(&mut read, &page(&[3], 2, None));
        assert_recovered(read);
    }
}
