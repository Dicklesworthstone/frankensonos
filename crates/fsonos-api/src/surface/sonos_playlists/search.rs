//! Find original track occurrences in a household's native saved playlist.
use fastapi::{JsonSchema, fastapi_openapi};
use fsonos_core::policy::Client;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::contents::{one_line, segment};
use super::{
    SonosPlaylistContentsDto, SonosPlaylistContentsRequest, SonosPlaylistDto, SonosPlaylistItemDto,
    Surface,
};
use crate::Failure;
use crate::surface::track_search;

// Each native page performs its own topology, content and catalog checks.
const PAGE_LIMIT: u32 = 100;
const MAX_PAGES: usize = 5;
const BUDGET: Duration = Duration::from_secs(8);

const fn default_limit() -> u32 {
    50
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SonosPlaylistSearchRequest {
    /// Room on the source household, qualified when names repeat.
    pub zone: String,
    /// Native SQ: id, catalog number or unambiguous title; continuations require the native id.
    pub playlist: String,
    /// Match every word across the title, creator and album.
    pub query: String,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "default_limit")]
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
}

impl SonosPlaylistSearchRequest {
    pub fn validate(&self) -> Result<(), Failure> {
        self.first_page().validate()?;
        track_search::query(&self.query)?;
        if !(1..=PAGE_LIMIT).contains(&self.limit) {
            return Err(Failure::invalid("playlist search limit must be 1 to 100"));
        }
        Ok(())
    }

    fn first_page(&self) -> SonosPlaylistContentsRequest {
        SonosPlaylistContentsRequest {
            zone: self.zone.clone(),
            playlist: self.playlist.clone(),
            offset: self.offset,
            limit: PAGE_LIMIT.min(u32::MAX - self.offset),
            expected_revision: self.expected_revision.clone(),
        }
    }

    pub fn path(&self) -> Result<String, Failure> {
        self.validate()?;
        let mut path = format!(
            "/sonos/playlists/search?zone={}&playlist={}&query={}&offset={}&limit={}",
            segment(self.zone.trim()),
            segment(self.playlist.trim()),
            segment(self.query.trim()),
            self.offset,
            self.limit,
        );
        if let Some(revision) = &self.expected_revision {
            let _ = write!(path, "&expected_revision={}", segment(revision));
        }
        Ok(path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SonosPlaylistSearchDto {
    pub zone: String,
    pub playlist: SonosPlaylistDto,
    pub query: String,
    pub revision: String,
    pub total: u32,
    pub offset: u32,
    /// Includes nonmatching positions advanced through by this search section.
    pub scanned: u32,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    pub items: Vec<SonosPlaylistItemDto>,
}

impl SonosPlaylistSearchDto {
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = format!(
            "{}: {} match(es) in {:?} ({}) for {:?}. Examined {} of {} entries from offset {}.\n",
            one_line(&self.zone),
            self.items.len(),
            self.playlist.title,
            one_line(&self.playlist.id),
            self.query,
            self.scanned,
            self.total,
            self.offset,
        );
        for item in &self.items {
            let _ = write!(out, "{:>5}. {}", item.position, one_line(&item.title));
            for value in [&item.creator, &item.album].into_iter().flatten() {
                let _ = write!(out, " · {}", one_line(value));
            }
            out.push('\n');
        }
        let _ = writeln!(out, "Revision: {}", one_line(&self.revision));
        if let Some(offset) = self.next_offset {
            let _ = writeln!(
                out,
                "Continue with playlist={}, offset={offset}, the same query and this expected_revision.",
                one_line(&self.playlist.id),
            );
        }
        out
    }
}

fn scan(
    req: &SonosPlaylistSearchRequest,
    mut read: impl FnMut(&SonosPlaylistContentsRequest) -> Result<SonosPlaylistContentsDto, Failure>,
) -> Result<SonosPlaylistSearchDto, Failure> {
    let normalized = track_search::query(&req.query)?;
    let terms: Vec<_> = normalized.split_whitespace().collect();
    let started = Instant::now();
    let mut request = req.first_page();
    let mut page = read(&request)?;
    let mut cursor = req.offset;
    let mut items = Vec::new();
    for count in 1..=MAX_PAGES {
        for item in page.items.drain(..) {
            cursor = item.position;
            if track_search::matches(
                &terms,
                &item.title,
                item.creator.as_deref(),
                item.album.as_deref(),
            ) {
                items.push(item);
                if items.len() == req.limit as usize {
                    break;
                }
            }
        }
        if items.len() == req.limit as usize
            || page.next_offset.is_none()
            || count == MAX_PAGES
            || started.elapsed() >= BUDGET
        {
            break;
        }
        request.playlist.clone_from(&page.playlist.id);
        request.expected_revision = Some(page.revision.clone());
        request.offset = cursor;
        request.limit = PAGE_LIMIT.min(u32::MAX - cursor);
        page = read(&request)?;
    }
    let complete = cursor >= page.total;
    Ok(SonosPlaylistSearchDto {
        zone: page.zone,
        playlist: page.playlist,
        query: req.query.trim().to_owned(),
        revision: page.revision,
        total: page.total,
        offset: req.offset,
        scanned: cursor - req.offset,
        complete,
        next_offset: (!complete).then_some(cursor),
        items,
    })
}

impl Surface {
    pub fn sonos_playlist_search(
        &self,
        client: &Client,
        req: &SonosPlaylistSearchRequest,
    ) -> Result<SonosPlaylistSearchDto, Failure> {
        self.guard(client).authorize("list_favorites", true)?;
        req.validate()?;
        scan(req, |page| self.sonos_playlist_contents(client, page))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> SonosPlaylistSearchRequest {
        SonosPlaylistSearchRequest {
            zone: "Room@S1".into(),
            playlist: "Morning".into(),
            query: "bach cello".into(),
            offset: 0,
            limit: 1,
            expected_revision: None,
        }
    }

    fn page(request: &SonosPlaylistContentsRequest) -> SonosPlaylistContentsDto {
        let end = (request.offset + 60).min(650);
        let items = (request.offset + 1..=end)
            .map(|position| SonosPlaylistItemDto {
                position,
                title: "Concerto".into(),
                creator: Some("Bach".into()),
                album: Some(
                    if [101, 103].contains(&position) {
                        "Cello"
                    } else {
                        "Violin"
                    }
                    .into(),
                ),
                art_uri: None,
                duration_secs: None,
                uri: Some("same-recording".into()),
            })
            .collect();
        SonosPlaylistContentsDto {
            zone: "Room".into(),
            playlist: SonosPlaylistDto {
                id: "SQ:7".into(),
                title: "Morning".into(),
                art_uri: None,
            },
            revision: "r1".into(),
            total: 650,
            offset: request.offset,
            next_offset: (end < 650).then_some(end),
            items,
        }
    }

    #[test]
    fn search_preserves_occurrences_and_resumes_from_the_first_unexamined_item() {
        let req = request();
        let result = scan(&req, |r| {
            if r.offset > 0 {
                assert_eq!(r.playlist, "SQ:7");
                assert_eq!(r.expected_revision.as_deref(), Some("r1"));
            }
            Ok(page(r))
        })
        .unwrap();
        assert_eq!(result.items[0].position, 101);
        assert_eq!(result.scanned, 101);
        assert_eq!(result.next_offset, Some(101));

        let next = SonosPlaylistSearchRequest {
            offset: 101,
            playlist: result.playlist.id,
            expected_revision: Some(result.revision),
            ..req
        };
        let result = scan(&next, |r| Ok(page(r))).unwrap();
        assert_eq!(result.items[0].position, 103);
        assert_eq!(result.scanned, 2);
        assert_eq!(result.next_offset, Some(103));
    }

    #[test]
    fn short_pages_stop_at_the_budget_and_stale_continuations_discard_earlier_matches() {
        let request = SonosPlaylistSearchRequest {
            query: "missing".into(),
            ..request()
        };
        let mut reads = 0;
        let result = scan(&request, |r| {
            reads += 1;
            Ok(page(r))
        })
        .unwrap();
        assert_eq!(reads, MAX_PAGES);
        assert!(result.items.is_empty() && !result.complete);
        assert_eq!(result.next_offset, Some(300));

        let any = SonosPlaylistSearchRequest {
            query: "bach".into(),
            limit: 100,
            ..request
        };
        let mut attempted_continuation = false;
        let stale = scan(&any, |r| {
            if r.offset > 0 {
                attempted_continuation = true;
                return Err(Failure::invalid("stale saved playlist"));
            }
            Ok(page(r))
        });
        assert!(attempted_continuation && stale.is_err());
    }
}
