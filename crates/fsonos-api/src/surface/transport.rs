//! Playback controls on a single room, a group alias or the whole house.

use fsonos_core::policy::Client;

use super::{Surface, room_view, set_runs, source_control};
use crate::plan::{TransportAction, plan_transport_set};
use crate::{Failure, OutcomeDto, TransportRequest, ZoneRequest};

impl Surface {
    /// An optional room resolution revision binds the plan to the groups the
    /// caller reviewed. A reviewed group is checked live before each write.
    pub fn control_transport(
        &self,
        client: &Client,
        request: &TransportRequest,
        action: TransportAction,
    ) -> Result<OutcomeDto, Failure> {
        let tool = match action {
            TransportAction::Pause => "pause",
            TransportAction::Resume => "resume",
            TransportAction::Next => "next",
            TransportAction::Previous => "previous",
            TransportAction::Seek(_) => {
                return Err(Failure::invalid(
                    "use the seek request for a position change",
                ));
            }
        };
        let zone = ZoneRequest {
            zone: request.zone.clone(),
        };
        let Some(revision) = request.expected_revision.as_deref() else {
            return self.control_set(client, tool, |rooms| {
                plan_transport_set(rooms, &zone, action)
            });
        };

        self.authorize_logged(client, tool)?;
        source_control::validate_revision(revision)?;
        let target = zone.zone()?;
        let households = self.households()?;
        let aliases = self.aliases();
        let rooms = room_view(&households, aliases.as_ref(), client);
        source_control::confirm_revision(&rooms, target, revision)
            .map_err(|failure| self.explain(failure))?;
        let commands =
            plan_transport_set(&rooms, &zone, action).map_err(|failure| self.explain(failure))?;
        // Each group uses its original coordinator and physical audience.
        // A missing group can still return a receipt alongside successful peers.
        self.control_prepared_set(
            client,
            tool,
            &households,
            commands,
            set_runs::Execution::Reviewed,
        )
    }
}
