//! Forward crossfade to the selected daemon once; never fall back after failure.

use super::super::{Backend, respond};
use fastmcp::FinalCallToolResult;
use fastmcp::prelude::*;
use fsonos_api::surface::queue::{CrossfadeDto, CrossfadeRequest, CrossfadeSetDto};
use fsonos_api::{ErrorCode, Failure};
use std::fmt::Write as _;

impl Backend {
    pub fn get_crossfade(&self, zone: &str) -> McpResult<FinalCallToolResult> {
        if let Some(result) =
            self.on_daemon::<CrossfadeDto>("GET", &crossfade_path(zone), None, CrossfadeDto::text)
        {
            return result;
        }
        respond(|| {
            let state = self.surface.get_crossfade(&self.client, zone)?;
            Ok((state.text(), state))
        })
    }
    pub fn set_crossfade(&self, req: &CrossfadeRequest) -> McpResult<FinalCallToolResult> {
        let body = serde_json::to_value(req).map_err(|error| {
            crate::tool_error(&Failure::new(ErrorCode::Internal, error.to_string()))
        })?;
        if let Some(result) = self.on_daemon::<CrossfadeSetDto>(
            "POST",
            "/crossfade",
            Some(&body),
            CrossfadeSetDto::text,
        ) {
            return result;
        }
        respond(|| {
            let changed = self.surface.set_crossfade(&self.client, req)?;
            Ok((changed.text(), changed))
        })
    }
}

fn crossfade_path(zone: &str) -> String {
    let mut path = String::from("/zones/");
    for byte in zone.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            path.push(char::from(byte));
        } else {
            let _ = write!(path, "%{byte:02X}");
        }
    }
    path.push_str("/crossfade");
    path
}

#[cfg(test)]
mod tests;
