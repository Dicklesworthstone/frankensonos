//! Bind announcement admission to the physical rooms the caller reviewed.
//! Delivery already retains the admitted player identities while jobs wait.

use std::collections::BTreeSet;

use super::AnnounceRequest;
use crate::failure::Failure;
use crate::plan::Rooms;
use crate::request::zone_name;
use crate::surface::source_control::{confirm_revision, validate_revision};

impl AnnounceRequest {
    pub(super) fn validate_audience(&self) -> Result<(), Failure> {
        let Some(revisions) = &self.expected_revisions else {
            return Ok(());
        };
        let invalid = || {
            Failure::invalid(
                "expected_revisions must contain exactly one /rooms/resolve revision for each explicit rooms target (1 to 512 distinct targets)",
            )
        };
        if self.rooms.is_empty() || self.rooms.len() > 512 || revisions.len() != self.rooms.len() {
            return Err(invalid());
        }
        let mut targets = BTreeSet::new();
        for room in &self.rooms {
            let target = zone_name("rooms", room)?;
            if !targets.insert(target) {
                return Err(invalid());
            }
            let revision = revisions.get(target).ok_or_else(invalid)?;
            validate_revision(revision)?;
        }
        Ok(())
    }

    /// Use the same inventory and aliases as the immediately following target
    /// resolution. A second survey could otherwise admit different recipients.
    pub(super) fn confirm_audience(&self, rooms: &Rooms<'_>) -> Result<(), Failure> {
        if let Some(revisions) = &self.expected_revisions {
            for target in &self.rooms {
                let target = zone_name("rooms", target)?;
                let revision = revisions.get(target).ok_or_else(|| {
                    Failure::invalid("the announcement is missing a reviewed room revision")
                })?;
                confirm_revision(rooms, target, revision)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
