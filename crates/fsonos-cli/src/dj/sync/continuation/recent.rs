//! A lightweight listening read runs before the normal enrichment selection.
//! It shares the worker slot and server cooldown, but never consumes an
//! enrichment turn or changes the last full-library publication timestamp.

use super::{Checkpoint, LibrarySync, Running, load, store_failure, write};
use crate::dj::sync::{STACK, StoreLease, failure};
use asupersync::{Cx, http::Client};
use fsonos_api::surface::dj_sync::RecentListeningDto;
use fsonos_api::{ErrorCode, Failure};
use fsonos_core::store::{SpotifyLibraryOwner, Store};
use fsonos_spotify::SpotifyError;
use fsonos_spotify::client::TokenCache;
use fsonos_spotify::recent::{RecentListening, refresh_recent_listening};
use fsonos_spotify::session::Session;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct RecentCheckpoint {
    pub(super) report: Option<RecentListening>,
    pub(super) retry_at: i64,
    stalled: usize,
    error: Option<String>,
}

impl RecentCheckpoint {
    fn owner_bound(&self) -> bool {
        self.report.as_ref().is_some_and(|report| {
            report.owner.is_some()
                || report.generation.is_some()
                || report.checked_at.is_some()
                || report.received > 0
                || report.accepted > 0
                || report.skipped > 0
        })
    }

    /// Counts and freshness belong to one exact account adoption. Missing
    /// grants and an unadopted account contain no personal observations and
    /// can remain visible without a receipt. An unreadable receipt cannot
    /// prove that a previously accepted window still describes this cache.
    fn retain_owner(&mut self, owner: Option<&SpotifyLibraryOwner>) -> bool {
        if !self.owner_bound() {
            return false;
        }
        if let (Some(report), Some(owner)) = (&self.report, owner)
            && report.owner.as_deref() == Some(owner.owner_id.as_str())
            && report.generation == Some(owner.generation)
        {
            return false;
        }
        self.report = None;
        self.error = None;
        true
    }

    fn reserve(&mut self, now: i64) {
        self.stalled = self.stalled.saturating_add(1);
        self.retry_at = now.saturating_add(Checkpoint::wait(self.stalled));
    }

    fn accept(&mut self, report: RecentListening, now: i64) {
        self.report = Some(report);
        self.stalled = 0;
        self.error = None;
        self.retry_at = now.saturating_add(Checkpoint::wait(0));
    }

    /// A full refresh may adopt a different account. Its listening read is
    /// separate evidence; discard this old status and recheck next tick.
    pub(super) fn after_full_refresh(&mut self, now: i64) {
        *self = Self {
            retry_at: now,
            ..Self::default()
        };
    }
}

impl Checkpoint {
    /// Recover the wake-up even when a prior process committed the catalog but
    /// stopped before writing its status. Existing deadlines and cursors stay
    /// intact; the normal bounded scheduler observes the added music later.
    fn observe_recent_catalog(&mut self, report: &RecentListening) -> bool {
        let previous = self
            .recent
            .report
            .as_ref()
            .and_then(|report| report.catalog_revision);
        let changed = report.checked_at.is_some()
            && (report.catalog_changed
                || report
                    .catalog_revision
                    .is_some_and(|revision| revision > 0 && Some(revision) != previous));
        if changed {
            self.album_catalog_changed = true;
            self.genre_catalog_changed = true;
        }
        changed
    }
}

pub(super) fn recent_status(
    saved: &Checkpoint,
    running: &Running,
    now: i64,
) -> Option<RecentListeningDto> {
    let state = &saved.recent;
    if state.report.is_none() && state.error.is_none() && state.retry_at == 0 && !running.recent {
        return None;
    }
    let report = state.report.clone().unwrap_or_default();
    Some(RecentListeningDto {
        running: running.recent,
        checked_at: report.checked_at,
        received: report.received,
        accepted: report.accepted,
        skipped: report.skipped,
        more_available: report.more_available,
        missing_scope: report.missing_scope,
        requires_refresh: report.requires_refresh,
        retry_at: Some(state.retry_at.max(saved.not_before)),
        not_before: (saved.not_before > now).then_some(saved.not_before),
        error: state.error.clone(),
    })
}

struct Read {
    result: Result<RecentListening, SpotifyError>,
    retry_after: u64,
}

impl LibrarySync {
    /// Worker boundaries observe the local receipt, including during a
    /// cooldown and after failed reads. Public status remains stamp-only.
    /// This changes no history and preserves admission/server deadlines.
    pub(in crate::dj::sync) fn fence_recent_status(&self, saved: &mut Checkpoint) -> bool {
        if !saved.recent.owner_bound() {
            return false;
        }
        let owner = self
            .checkout_store()
            .and_then(|lease| lease.store().spotify_library_owner())
            .ok()
            .flatten();
        saved.recent.retain_owner(owner.as_ref())
    }

    /// The caller owns the common worker slot. Persist admission before HTTP
    /// so a restart retains the retry deadline, including a failed attempt.
    pub(in crate::dj::sync) fn refresh_recent_if_due(&self) -> Result<bool, Failure> {
        let now = self.now();
        let mut saved = load(&self.data_dir).unwrap_or_default();
        let before = self.last();
        let fenced = self.fence_recent_status(&mut saved);
        if now < saved.not_before
            || now < saved.recent.retry_at
            || saved.authorization_id != saved.accepted_authorization_id
            || !self.signed_in()
        {
            if fenced {
                write(&self.data_dir, before.as_ref(), &saved).map_err(store_failure)?;
            }
            return Ok(fenced);
        }
        saved.recent.reserve(now);
        saved.recent.retry_at = saved.recent.retry_at.max(saved.not_before);
        write(&self.data_dir, before.as_ref(), &saved).map_err(store_failure)?;
        self.running().recent = true;
        let read = self.read_recent(now, saved.authorization_id.clone());
        self.running().recent = false;
        let at = self.now();
        let (result, retry_after) = match read {
            Ok(read) => (read.result.map_err(failure), read.retry_after),
            Err(error) => (Err(error), 0),
        };
        let authorization = self.authorization_id()?;
        if authorization != saved.authorization_id {
            saved.cooldown(at, retry_after);
            saved.observe_authorization(authorization, at);
            write(&self.data_dir, before.as_ref(), &saved).map_err(store_failure)?;
            return Ok(true);
        }
        match result {
            Ok(report) => {
                if saved.observe_recent_catalog(&report) {
                    self.fresh.store(true, Ordering::Release);
                }
                if report.requires_refresh && !saved.requires_refresh {
                    saved.requires_refresh = true;
                    saved.retry_at = at;
                }
                saved.cooldown(at, report.retry_after_secs.max(retry_after));
                saved.recent.accept(report, at);
            }
            Err(error) => {
                // The old accepted report stays visible with its original
                // timestamp. A failed/empty response never fabricates freshness.
                let authentication_wait = if error.code == ErrorCode::SpotifyAuthRequired {
                    u64::try_from(Checkpoint::wait(saved.recent.stalled)).unwrap_or(u64::MAX)
                } else {
                    0
                };
                saved.recent.error = Some(error.detail);
                saved.cooldown(at, retry_after.max(authentication_wait));
            }
        }
        self.fence_recent_status(&mut saved);
        saved.recent.retry_at = saved.recent.retry_at.max(saved.not_before);
        write(&self.data_dir, before.as_ref(), &saved).map_err(store_failure)?;
        Ok(true)
    }

    fn read_recent(&self, now: i64, authorization: Option<String>) -> Result<Read, Failure> {
        let config = self.settings.resolve(&self.data_dir)?;
        let dir = self.data_dir.clone();
        let store_slot = Arc::clone(&self.store);
        thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let runtime = crate::runtime().map_err(|e| SpotifyError::Http(format!("{e:#}")))?;
                runtime.block_on(async move {
                    let cx = Cx::current()
                        .ok_or_else(|| SpotifyError::Http("no async context".into()))?;
                    let mut session = Session::open(
                        config,
                        TokenCache::in_data_dir(&dir),
                        Client::default_for_runtime(&cx),
                    )?;
                    if !session.is_authorized() {
                        return Err(SpotifyError::Auth("not signed in to Spotify".into()));
                    }
                    if session.authorization_id() != authorization.as_deref() {
                        return Err(SpotifyError::Auth(
                            "Spotify sign-in changed before the listening read; retry the refresh"
                                .into(),
                        ));
                    }
                    let mut lease =
                        StoreLease::checkout(store_slot, &dir.join(crate::daemon::DB_FILE))?;
                    let result =
                        refresh_recent_listening(&mut session, &cx, lease.store_mut(), now).await;
                    Ok(Read {
                        result,
                        retry_after: session.retry_after_secs(),
                    })
                })
            })
            .map_err(|error| {
                Failure::new(
                    ErrorCode::Internal,
                    format!("start recent listening: {error}"),
                )
            })?
            .join()
            .map_err(|_| Failure::new(ErrorCode::Internal, "the recent-listening reader panicked"))?
            .map_err(failure)
    }
}

#[cfg(test)]
mod ownership_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_candidates_wake_completed_enrichment_without_bypassing_deadlines() {
        let mut saved = Checkpoint {
            albums: Some(fsonos_spotify::cache::AlbumContinuation::default()),
            genres: Some(fsonos_spotify::cache::GenreContinuation::default()),
            album_retry_at: 2_000,
            genre_retry_at: 3_000,
            not_before: 4_000,
            ..Checkpoint::default()
        };
        let report = RecentListening {
            checked_at: Some(100),
            catalog_changed: true,
            catalog_revision: Some(1),
            ..RecentListening::default()
        };
        assert!(saved.observe_recent_catalog(&report));
        assert!(saved.has_genres());
        assert_eq!((saved.album_retry_at, saved.genre_retry_at), (2_000, 3_000));
        assert!(!saved.album_due(3_999) && !saved.genre_due(3_999));
        assert!(saved.album_due(4_000) && saved.genre_due(4_000));
        let mut restored: Checkpoint =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert!(restored.album_due(4_000) && restored.genre_due(4_000));
        restored.observed_genres(
            &fsonos_spotify::cache::GenreContinuation::default(),
            4_000,
            false,
        );
        restored.observed_albums(
            &fsonos_spotify::cache::AlbumContinuation::default(),
            4_000,
            false,
        );
        assert!(!restored.album_due(10_000) && !restored.genre_due(10_000));
        assert!(!restored.requires_refresh);
    }

    #[test]
    fn an_unacknowledged_catalog_receipt_recovers_once_after_restart() {
        let mut saved = Checkpoint::default();
        // Store publication succeeded before the previous process wrote status.
        let repeated = RecentListening {
            checked_at: Some(100),
            catalog_changed: false,
            catalog_revision: Some(3),
            ..RecentListening::default()
        };
        assert!(saved.observe_recent_catalog(&repeated));
        saved.recent.accept(repeated.clone(), 100);
        let mut restored: Checkpoint =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        restored.album_catalog_changed = false;
        restored.genre_catalog_changed = false;
        assert!(!restored.observe_recent_catalog(&repeated));
        assert!(!restored.album_catalog_changed && !restored.genre_catalog_changed);
        let failed = RecentListening {
            catalog_revision: Some(4),
            ..RecentListening::default()
        };
        assert!(!restored.observe_recent_catalog(&failed));
    }

    #[test]
    fn recent_catalog_wakeup_retains_unfinished_cursors_and_backoff() {
        let mut saved = Checkpoint {
            albums: Some(
                serde_json::from_value(serde_json::json!({
                    "owner":"listener","generation":1,"pending":2,"cursor":"spotify:album:Later"
                }))
                .unwrap(),
            ),
            genres: Some(
                serde_json::from_value(serde_json::json!({
                    "owner":"listener","generation":1,"pending":3,"cursor":"LaterArtist"
                }))
                .unwrap(),
            ),
            album_stalled: 3,
            genre_stalled: 2,
            album_retry_at: 5_000,
            genre_retry_at: 6_000,
            ..Checkpoint::default()
        };
        let previous = saved.clone();
        assert!(saved.observe_recent_catalog(&RecentListening {
            checked_at: Some(100),
            catalog_changed: true,
            catalog_revision: Some(1),
            ..RecentListening::default()
        }));
        assert_eq!(saved.albums, previous.albums);
        assert_eq!(saved.genres, previous.genres);
        assert_eq!((saved.album_stalled, saved.genre_stalled), (3, 2));
        assert_eq!((saved.album_retry_at, saved.genre_retry_at), (5_000, 6_000));
        assert!(!saved.album_due(4_999) && !saved.genre_due(5_999));
    }

    #[test]
    fn accepted_windows_and_interrupted_admission_have_separate_deadlines() {
        let mut saved = RecentCheckpoint::default();
        saved.accept(
            RecentListening {
                checked_at: Some(100),
                accepted: 2,
                ..RecentListening::default()
            },
            100,
        );
        assert_eq!(saved.retry_at, 1_000);
        saved.reserve(1_000);
        assert_eq!(saved.retry_at, 2_800);
        assert_eq!(saved.report.as_ref().unwrap().checked_at, Some(100));
        let encoded = serde_json::to_string(&saved).unwrap();
        let restored: RecentCheckpoint = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, saved);
    }

    #[test]
    fn status_retains_last_accepted_window_beside_failure_and_shared_cooldown() {
        let mut saved = Checkpoint::default();
        saved.recent.accept(
            RecentListening {
                checked_at: Some(100),
                received: 3,
                accepted: 2,
                skipped: 1,
                ..RecentListening::default()
            },
            100,
        );
        saved.recent.error = Some("unavailable".into());
        saved.cooldown(200, 3_600);
        let status = recent_status(&saved, &Running::default(), 200).unwrap();
        assert_eq!(status.checked_at, Some(100));
        assert_eq!(status.not_before, Some(3_800));
        assert_eq!(status.retry_at, Some(3_800));
        assert_eq!(status.error.as_deref(), Some("unavailable"));
        saved.recent.after_full_refresh(400);
        let status = recent_status(&saved, &Running::default(), 400).unwrap();
        assert_eq!(
            status.checked_at, None,
            "another account's full refresh must not retain old listening status"
        );
    }

    #[test]
    fn listening_checkpoint_preserves_full_stamp_and_unfinished_intake() {
        let directory = std::env::temp_dir().join(format!(
            "fsonos-recent-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let full = serde_json::from_value::<crate::dj::sync::SyncedDto>(serde_json::json!({
            "at":100,"tracks":0,"candidates":0,"classical":0,"retired":0
        }))
        .unwrap();
        let mut saved = Checkpoint {
            intake_pending: true,
            requires_refresh: true,
            ..Checkpoint::default()
        };
        saved.observe_recent_catalog(&RecentListening {
            checked_at: Some(500),
            catalog_changed: true,
            catalog_revision: Some(1),
            ..RecentListening::default()
        });
        saved.recent.accept(
            RecentListening {
                checked_at: Some(500),
                ..RecentListening::default()
            },
            500,
        );
        write(&directory, Some(&full), &saved).unwrap();
        assert_eq!(crate::dj::sync::last_synced(&directory), Some(full));
        assert_eq!(load(&directory).unwrap(), saved);
    }
}
