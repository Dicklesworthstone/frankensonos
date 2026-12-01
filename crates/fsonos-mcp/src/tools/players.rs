//! Player inventory and on-demand discovery.

use fastmcp::prelude::*;
use fastmcp::{CompleteResult, FinalCallToolResult};
use fsonos_api::surface::players::{DiscoverDto, PlayerDto};
use serde::Serialize;

use super::{Backend, respond, with_backend_off_thread};

/// `list_players` structured content (MCP wants an object).
#[derive(Serialize)]
struct PlayersDto {
    players: Vec<PlayerDto>,
}

/// One player in a line: room, household, model, generation, address, and
/// the room that leads its group when another does.
fn player_line(p: &PlayerDto) -> String {
    let model = if p.model.is_empty() {
        "Sonos"
    } else {
        p.model.as_str()
    };
    format!(
        "{} [{}] {model} ({}) at {}{}",
        p.room,
        p.household,
        p.generation,
        p.ip,
        p.grouped()
    )
}

fn discovery_text(found: &DiscoverDto) -> String {
    let mut lines: Vec<_> = found.players.iter().map(player_line).collect();
    if lines.is_empty() {
        lines.push("No players found.".into());
    }
    for (addr, why) in &found.unreachable {
        lines.push(format!("{addr}: unreachable: {why}"));
    }
    if let Some(err) = &found.ssdp_error {
        lines.push(format!("SSDP discovery failed: {err}"));
    }
    lines.join("\n")
}

impl Backend {
    /// Survey the selected house and include discovery failures in the reply.
    pub fn refresh_discovery(&self) -> McpResult<FinalCallToolResult> {
        if let Some(answer) = self.on_daemon(
            "POST",
            "/discovery/refresh",
            Some(&serde_json::json!({})),
            discovery_text,
        ) {
            return answer;
        }
        respond(|| {
            let found = self.surface.discover(&self.client)?;
            Ok((discovery_text(&found), found))
        })
    }

    /// The `list_players` tool.
    pub fn list_players(&self) -> McpResult<FinalCallToolResult> {
        respond(|| {
            let players = self.read("/players", || self.surface.players(&self.client))?;
            let text = players
                .iter()
                .map(player_line)
                .collect::<Vec<_>>()
                .join("\n");
            Ok((text, PlayersDto { players }))
        })
    }
}

#[tool(
    description = "List every Sonos player of every household: its room, household (S1/S2), model, generation, and IP address. Use refresh_discovery to look for newly available players or diagnose missing ones, list_zones for groups and list_rooms for aliases.",
    annotations(read_only, idempotent)
)]
async fn list_players(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::list_players).await
}

#[tool(
    description = "Run a fresh discovery survey of the selected house. Returns players, unreachable addresses with reasons, and any SSDP error. Use after adding a speaker or to diagnose missing players.",
    annotations(read_only, idempotent)
)]
async fn refresh_discovery(ctx: &McpContext) -> McpResult<CompleteResult<FinalCallToolResult>> {
    with_backend_off_thread(ctx, Backend::refresh_discovery).await
}
