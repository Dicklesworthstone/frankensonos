//! Crossfade read and explicit setting through the shared controller.

use super::super::{CONTROL, Ctx, Op, ZONES, answer, body, path_room};
use crate::surface::queue::{
    CROSSFADE_READ, CROSSFADE_WRITE, CrossfadeDto, CrossfadeRequest, CrossfadeSetDto,
};
use fastapi::core::RouteEntry;

pub(super) fn routes(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    vec![
        cx.route(
            &Op::get(
                "/zones/{room}/crossfade",
                CROSSFADE_READ,
                ZONES,
                "Read the coordinator's crossfade setting without changing playback",
            ),
            |s, c, req| answer(path_room(req).and_then(|room| s.get_crossfade(c, &room))),
        )
        .response_schema::<CrossfadeDto>(200, "Observed crossfade and queue selection"),
        cx.route(
            &Op::post(
                "/crossfade",
                CROSSFADE_WRITE,
                CONTROL,
                "Set crossfade without restarting playback; retain full-playback snapshot undo",
            ),
            |s, c, req| answer(body::<CrossfadeRequest>(req).and_then(|r| s.set_crossfade(c, &r))),
        )
        .request_schema::<CrossfadeRequest>(true)
        .response_schema::<CrossfadeSetDto>(200, "Confirmed crossfade setting and log status"),
    ]
}
