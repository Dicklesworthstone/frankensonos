//! Adding to, removing from or playing a room's group's queue (see [`crate::surface::queue`]).
//!
//! | Route | Body | Answer |
//! |---|---|---|
//! | `POST /queue` | [`crate::surface::queue::QueueRequest`] | [`crate::surface::queue::QueueAddOutcome`] |
//! | `POST /queue/tracks` | [`crate::surface::queue::QueueTracksRequest`] | [`crate::surface::queue::QueueAddOutcome`] |
//! | `POST /play/tracks` | [`crate::surface::queue::PlayTracksRequest`] | [`crate::OutcomeDto`] |
//! | `POST /queue/remove` | [`crate::surface::queue::QueueRemoveRequest`] | [`crate::surface::queue::QueueRemovedDto`] |
//! | `POST /queue/play` | [`crate::surface::queue::QueuePlayRequest`] | [`crate::OutcomeDto`] |

use fastapi::core::RouteEntry;

use super::{CONTROL, Ctx, Op, answer, body};
use crate::OutcomeDto;
use crate::surface::queue::{
    ADD, MOVE, PLAY, PlayTracksRequest, QueueAddOutcome, QueueMoveRequest, QueueMovedDto,
    QueuePlayRequest, QueueRemoveRequest, QueueRemovedDto, QueueRequest, QueueSelectionDto,
    QueueSelectionRequest, QueueTracksRequest, REMOVE,
};

mod crossfade;
mod mode;
mod search;

/// Queue addition, playback and identity-checked removal routes.
pub(super) fn routes(cx: &Ctx<'_>) -> Vec<RouteEntry> {
    let mut routes = vec![
        cx.route(
            &Op::post(
                "/queue",
                ADD,
                CONTROL,
                "Queue a Spotify source, favorite or saved Sonos playlist in each selected group without starting playback; set receipts report every confirmed range and failure",
            ),
            |s, c, req| answer(body::<QueueRequest>(req).and_then(|r| s.queue_request_targets(c, &r))),
        )
        .request_schema::<QueueRequest>(true)
        .response_schema::<QueueAddOutcome>(200, "Single-group insertion or complete/partial set receipt; never replay the whole batch"),
        cx.route(
            &Op::post(
                "/queue/tracks",
                "add_tracks_to_queue",
                CONTROL,
                "Queue an ordered selection of 1-10 Spotify tracks or episodes in each selected group, next or at the end; preserve duplicates and playback with per-group receipts and one undo action",
            ),
            |s, c, req| answer(body::<QueueTracksRequest>(req).and_then(|r| s.queue_tracks_targets(c, &r))),
        )
        .request_schema::<QueueTracksRequest>(true)
        .response_schema::<QueueAddOutcome>(200, "Single-group insertion or complete/partial set receipt; never replay the whole batch"),
        cx.route(
            &Op::post(
                "/queue/selection",
                "queue_selection",
                CONTROL,
                "Play, queue next or append 1-10 exact native queue occurrences in each selected group in the same household, preserving their order, repetitions and service metadata",
            ),
            |s, c, req| answer(body::<QueueSelectionRequest>(req).and_then(|r| s.queue_selection(c, &r))),
        )
        .request_schema::<QueueSelectionRequest>(true)
        .response_schema::<QueueSelectionDto>(200, "Confirmed native selection and every destination receipt; never replay an incomplete batch"),
        cx.route(
            &Op::post(
                "/play/tracks",
                "play_tracks",
                CONTROL,
                "Play an ordered selection of 1-10 Spotify tracks or episodes, preserving duplicates and replacing the queue under the ordinary play permission and volume caps",
            ),
            |s, c, req| answer(body::<PlayTracksRequest>(req).and_then(|r| s.play_tracks(c, &r))),
        )
        .request_schema::<PlayTracksRequest>(true)
        .response_schema::<OutcomeDto>(200, "The ordered selection is playing from its first occurrence"),
        cx.route(
            &Op::post(
                "/queue/play",
                PLAY,
                CONTROL,
                "Play an existing queue position without adding tracks (policy-capped, undoable)",
            ),
            |s, c, req| answer(body::<QueuePlayRequest>(req).and_then(|r| s.queue_play(c, &r))),
        )
        .request_schema::<QueuePlayRequest>(true)
        .response_schema::<OutcomeDto>(200, "The selected queue entry is playing"),
        cx.route(
            &Op::post(
                "/queue/remove",
                REMOVE,
                CONTROL,
                "Remove identified consecutive queue entries once (undoable when a complete backup is saved)",
            ),
            |s, c, req| answer(body::<QueueRemoveRequest>(req).and_then(|r| s.queue_remove(c, &r))),
        )
        .request_schema::<QueueRemoveRequest>(true)
        .response_schema::<QueueRemovedDto>(200, "The selected entries were removed"),
        cx.route(
            &Op::post(
                "/queue/move",
                MOVE,
                CONTROL,
                "Move identified queue entries natively without restarting playback (undoable when a complete backup is saved)",
            ),
            |s, c, req| answer(body::<QueueMoveRequest>(req).and_then(|r| s.queue_move(c, &r))),
        )
        .request_schema::<QueueMoveRequest>(true)
        .response_schema::<QueueMovedDto>(200, "The queue order was confirmed"),
    ];
    routes.extend(mode::routes(cx));
    routes.extend(crossfade::routes(cx));
    routes.extend(search::routes(cx));
    routes
}
