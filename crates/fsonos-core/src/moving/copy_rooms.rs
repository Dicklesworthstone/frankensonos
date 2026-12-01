//! Queue and renderer proofs address coordinators. When the user named a
//! follower or a bonded room, keep that room attached to every copy write.

use super::{ControlTarget, CoreError, HouseholdState, MoveError, MoveReport};
use crate::topology;
use fsonos_proto::{ProtoError, Transport};
use std::cell::{Cell, RefCell};
use std::net::IpAddr;

struct Checked<'a, 'h, T: ?Sized> {
    inner: &'a T,
    rooms: Vec<&'a ControlTarget<'h>>,
    blocked: RefCell<Option<CoreError>>,
    sent: Cell<bool>,
}

impl<T: Transport + ?Sized> Checked<'_, '_, T> {
    fn require_rooms(&self) -> Result<(), CoreError> {
        for room in &self.rooms {
            let coordinator = room.coordinator;
            let topology = topology::read_at(self.inner, coordinator.ip, &coordinator.id)?;
            if !topology::coordinator_at(&topology, coordinator.ip, &coordinator.id)? {
                return Err(CoreError::TargetChanged(format!(
                    "{}'s group coordinator changed; refresh the rooms before copying playback",
                    room.room.name
                )));
            }
            let mut current = HouseholdState::default();
            current.apply_topology(&topology);
            room.require_group(&current, &coordinator.id)?;
        }
        Ok(())
    }
}

impl<T: Transport + ?Sized> Transport for Checked<'_, '_, T> {
    fn http_get(&self, url: &str) -> Result<String, ProtoError> {
        self.inner.http_get(url)
    }

    fn soap_post(
        &self,
        host: IpAddr,
        path: &str,
        action: &str,
        body: &str,
    ) -> Result<String, ProtoError> {
        let verb = action
            .trim_matches('"')
            .rsplit('#')
            .next()
            .unwrap_or(action);
        if !verb.starts_with("Get") && verb != "Browse" {
            // A failed pre-write read is a definite non-send. Lost-reply
            // recovery must never adopt someone else's write as our own.
            if self.blocked.borrow().is_some() {
                return Err(ProtoError::NotWired("playback copy was interrupted"));
            }
            if let Err(error) = self.require_rooms() {
                *self.blocked.borrow_mut() = Some(error);
                return Err(ProtoError::NotWired("playback copy was interrupted"));
            }
            self.sent.set(true);
        }
        self.inner.soap_post(host, path, action, body)
    }
}

pub(super) fn checked<T: Transport + ?Sized>(
    t: &T,
    from: &ControlTarget<'_>,
    to: &ControlTarget<'_>,
    operation: impl FnOnce(&dyn Transport) -> Result<MoveReport, MoveError>,
) -> Result<MoveReport, MoveError> {
    // An ordinary single-player coordinator is already identified by the
    // replay engine. Only indirect and bonded targets need additional reads.
    let checked = Checked {
        inner: t,
        rooms: [from, to]
            .into_iter()
            .filter(|r| r.room.primary != r.coordinator.id || r.room.players.len() > 1)
            .collect(),
        blocked: RefCell::new(None),
        sent: Cell::new(false),
    };
    checked.require_rooms()?;
    let outcome = operation(&checked);
    match checked.blocked.into_inner() {
        Some(error) if checked.sent.get() => Err(CoreError::Uncertain(format!(
            "playback copy was interrupted after changes were sent: {error}; inspect both groups"
        ))
        .into()),
        Some(error) => Err(error.into()),
        None => outcome,
    }
}
