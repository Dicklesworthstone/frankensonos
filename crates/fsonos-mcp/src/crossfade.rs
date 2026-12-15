//! Crossfade uses the same explicit-value command across every agent transport.

use crate::worker;
use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::surface::queue::CrossfadeRequest;

#[tool(
    description = "Read the current group's crossfade setting and whether its queue is selected. A member resolves to its coordinator. Unknown or unsupported values return an error; reading does not change playback.",
    annotations(read_only, idempotent)
)]
async fn get_crossfade(
    ctx: &McpContext,
    zone: String,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    ctx.checkpoint()?;
    worker::run(ctx, move |backend| backend.get_crossfade(&zone)).await
}

#[tool(
    description = "Enable or disable crossfade between queue tracks without restarting playback or replacing the current source, track or queue. enabled is an explicit boolean, never a toggle. Pass expected_enabled from get_crossfade to reject a stale setting. Another source may remain selected; the setting applies to queue transitions. A logged mutation retains best-effort full-playback snapshot undo. An uncertain response must be inspected with get_crossfade, never automatically replayed. A confirmed result with logged=false must not be repeated to obtain a log entry."
)]
async fn set_crossfade(
    ctx: &McpContext,
    zone: String,
    enabled: bool,
    expected_enabled: Option<bool>,
) -> McpResult<CompleteResult<FinalCallToolResult>> {
    ctx.checkpoint()?;
    worker::run(ctx, move |backend| {
        backend.set_crossfade(&CrossfadeRequest {
            zone,
            enabled,
            expected_enabled,
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crossfade_tools_register_with_the_dual_era_server() {
        fastmcp_server::ServerBuilder::try_new_with_fixed_protocol_policy(
            "crossfade-test",
            "1.0",
            fastmcp::ProtocolPolicy::Auto,
        )
        .unwrap()
        .tool(GetCrossfade)
        .tool(SetCrossfade)
        .try_build()
        .unwrap();
    }
}
