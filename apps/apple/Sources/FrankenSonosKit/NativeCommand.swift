import Foundation

public struct CommandReceipt: Equatable, Sendable {
    public let title: String
    public let detail: String
    public let partial: Bool
    public let announcementJob: AnnouncementJob?
    public init(title: String, detail: String, partial: Bool = false, announcementJob: AnnouncementJob? = nil) {
        self.title = title; self.detail = detail; self.partial = partial; self.announcementJob = announcementJob
    }
}

public enum NativeCommand: Equatable, Sendable {
    case pause, resume, next, previous, tvInput
    case pauseEverywhere(WholeHousePause)
    case volume(Int, room: String?), groupVolume(Int), mute(Bool, room: String)
    case adjustGroupVolume(by: Int)
    case fadeVolume(Int, room: String, seconds: UInt32), fadePause(seconds: UInt32)
    case seek(UInt32)
    case playSource(String), playFavorite(String)
    case queueAdd(String, next: Bool)
    case queueFavorite(FavoriteQueue)
    case sonosPlaylist(SonosPlaylistSelection)
    case sonosPlaylistTracks(SonosPlaylistTracksSelection)
    case lineIn(LineInSelection)
    case playlistTrack(PlaylistTrackSelection)
    case cachedTracks(CachedTrackSelection)
    case queuePlay(QueueItem, revision: String)
    case queueRemove(QueueItem, revision: String)
    case queueRemoveBlock(QueueBlockRemoval)
    case queueMove(QueueMove)
    case queueSelection(QueueCopySelection)
    case djStart(mood: String?), djStop, djSkip, djFeedback(like: Bool)
    case djSteer(mood: String, seconds: UInt32), djClear
    case djFilters(DJSteeringChange)
    case join(room: String, to: RoomID), leave(room: String), party, move(to: RoomID, copy: Bool)
    case scene(Scene, fadeSeconds: UInt32? = nil)
    case sleep(SleepChange)
    case listeningSettings(ListeningSettingsChange)
    case announce(Announcement)
    case announceJob(Announcement)

    public var title: String {
        switch self {
        case .pause: "Pause music"
        case .pauseEverywhere: "Pause everywhere"
        case .resume: "Resume music"
        case .next: "Next track"
        case .previous: "Previous track"
        case .volume(let n, _): "Set room volume to \(n)"
        case .groupVolume(let n): "Set group volume to \(n)"
        case .adjustGroupVolume(let delta): "\(delta < 0 ? "Lower" : "Raise") group volume by \(delta.magnitude)"
        case .mute(let flag, _): flag ? "Mute room" : "Unmute room"
        case .fadeVolume(let level, let room, let seconds): "Fade \(room) to \(level)% over \(seconds) seconds"
        case .fadePause(let seconds): "Fade out and pause over \(seconds) seconds"
        case .seek: "Seek within this track"
        case .tvInput: "Select TV audio"
        case .playSource: "Play this source"
        case .playFavorite: "Play this favorite"
        case .queueAdd(_, let next): next ? "Queue next" : "Add to queue"
        case .queueFavorite(let favorite): favorite.title
        case .sonosPlaylist(let selection): selection.title
        case .sonosPlaylistTracks(let selection): selection.title
        case .lineIn(let selection): selection.title
        case .cachedTracks(let selection): selection.title
        case .playlistTrack(let selection): selection.title
        case .queuePlay(let item, _): "Play \(item.title)"
        case .queueRemove: "Remove queue entry"
        case .queueRemoveBlock(let removal): removal.title
        case .queueMove(let move): move.destination.title
        case .queueSelection(let selection): selection.title
        case .djStart: "Start your DJ"
        case .djStop: "Stop the DJ"
        case .djSkip: "Skip this whole work"
        case .djFeedback(let like): like ? "Like this DJ selection" : "Dislike this DJ selection"
        case .djSteer(let mood, _): "Shift to \(mood)"
        case .djFilters(let change): change.title
        case .djClear: "Follow the time-of-day program"
        case .join(let room, let to): "Join \(room) to \(to.room)"
        case .leave(let room): "Separate \(room)"
        case .party: "Group this household"
        case .move(let to, let copy): copy ? "Replay on \(to.room)" : "Move music to \(to.room)"
        case .scene(let scene, _): "Apply \(scene.name)"
        case .sleep(let change): change.title
        case .listeningSettings(let change): change.title
        case .announce(let announcement), .announceJob(let announcement): announcement.title
        }
    }
    public var destinationSummary: String? {
        switch self {
        case .pauseEverywhere(let pause): pause.groupsSummary
        case .cachedTracks(let selection): selection.destinationSummary
        case .sonosPlaylistTracks(let selection): selection.destinationSummary
        case .queueSelection(let selection): selection.destinationSummary
        default: nil
        }
    }
    public var explanation: String {
        switch self {
        case .queueAdd(let uri, _): Self.sourceExplanation(uri, queued: true)
        case .queueFavorite(let favorite): favorite.explanation
        case .sonosPlaylist(let selection): selection.explanation
        case .sonosPlaylistTracks(let selection): selection.explanation
        case .lineIn(let selection): selection.explanation
        case .cachedTracks(let selection): selection.explanation
        case .playlistTrack(let selection): selection.explanation
        case .queueRemove: "Removes this exact revision-bound entry. Removing the current entry can advance or stop playback. Undo requires a complete backup saved by the daemon; check the result."
        case .queueRemoveBlock(let removal): removal.explanation
        case .queueMove(let move): move.explanation
        case .queueSelection(let selection): selection.explanation
        case .listeningSettings(let change): change.explanation
        case .announce(let announcement): announcement.explanation
        case .announceJob(let announcement): announcement.explanation + "\n\nThis request returns once the daemon accepts a job. Open Announcement jobs to follow playback and restoration or request cancellation."
        case .groupVolume, .adjustGroupVolume: "Changes every member of this group. The daemon's per-room caps and quiet hours remain authoritative."
        case .fadeVolume: "Gradually changes the selected speaker’s volume. House volume caps apply. A newer adjustment can interrupt the fade."
        case .pauseEverywhere: "Pauses playback once per group across all discovered households. The receipt identifies any groups the daemon skipped."
        case .fadePause: "Fades every room in this group to silence, pauses playback, then restores each room’s volume. A newer volume change can interrupt the fade."
        case .volume, .mute: "Changes only the named room. The group's music and membership are unchanged."
        case .djSkip: "Advances to the DJ's next whole work, not merely the next movement."
        case .djFilters(let change): change.explanation
        case .djSteer, .djClear: "Affects future DJ picks, not works already queued. Standing taste preferences stay unchanged."
        case .djFeedback: "Teaches the DJ about its current selection. It does not send a playback command."
        case .djStop: "Stops DJ queue feeding. This is distinct from pausing the speakers."
        case .join: "Moves one room into another room’s group. Its current audio is replaced by that group’s music."
        case .leave: "Separates one room from its current group. The remaining rooms may elect a new coordinator."
        case .party: "Groups every room in this household around the selected group. The other household remains independent."
        case .move(_, let copy): copy
            ? "Replays the selected group’s current source at the destination and stops the source group. Cross-household playback is not synchronized."
            : "Moves playback to the destination by regrouping when possible. Other source-group rooms can keep playing."
        case .scene(_, let fade): "May regroup rooms, replace sources, start or pause music, and change levels and mutes. Review all listed scene settings. Partial outcomes are shown individually." + (fade.map { " Fade scene levels over \($0) seconds where the daemon supports it." } ?? "")
        case .sleep: "Changes this group’s sleep timer, not the remote’s lifetime. The daemon or speaker owns the deadline; its reply says whether a fade is available. Cancellation does not resume playback."
        case .seek: "Checks the current track before seeking. Does not resume paused music."
        case .tvInput: "Switches this group to the optical or HDMI input on its home theater speaker. The TV can be off when you select it."
        case .playSource(let uri): Self.sourceExplanation(uri, queued: false)
        case .playFavorite, .djStart: "Replaces what this group plays and can change its queue. The daemon applies playback volume caps."
        default: "Controls the selected group's coordinator. Other households remain independent."
        }
    }

    private static func sourceExplanation(_ uri: String, queued: Bool) -> String {
        let source = try? SceneDefinition.sourceURI(uri)
        let kind = source.flatMap { value in SpotifyCatalogKind.allCases.first { $0.contains(value) } }
        let selection: String
        switch kind {
        case .artist:
            selection = "The daemon uses the owner’s Spotify sign-in to select up to 10 actual tracks from this artist’s top tracks or a bounded album sample. It is a finite selection, not artist radio or a complete discography. "
        case .show:
            selection = "The daemon uses the owner’s Spotify sign-in to select up to 10 available episodes from this show’s first page, in Spotify’s returned order. It does not promise newest or unplayed order. "
        default: selection = ""
        }
        if queued {
            return selection + "Adds the selected source without starting or resuming playback. The daemon resolves the source and applies its queue rules."
        }
        if kind == .artist || kind == .show {
            return selection + "Replaces this group’s queue and plays the selected entries in order through the household’s own Sonos Spotify link. Undo depends on the daemon retaining and verifying a complete bounded queue backup; inspect the result and action history. Playback volume caps apply."
        }
        return "Replaces what this group plays and can change its queue. The daemon applies playback volume caps."
    }
    public var requiresDJ: Bool {
        switch self {
        case .djStart, .djStop, .djSkip, .djFeedback, .djSteer, .djClear, .djFilters: true
        default: false
        }
    }
    public var steeringChange: DJSteeringChange? { if case .djFilters(let change) = self { change } else { nil } }
    public var announcement: Announcement? {
        switch self { case .announce(let value), .announceJob(let value): value; default: nil }
    }
    public var isAnnouncement: Bool { announcement != nil }
    public var isQueueAdd: Bool {
        switch self {
        case .queueAdd, .queueFavorite: true
        case .sonosPlaylist(let selection): selection.action != .play
        case .sonosPlaylistTracks(let selection): selection.action != .play
        case .queueSelection(let selection): selection.action != .play
        case .cachedTracks(let selection): selection.action != .play
        case .playlistTrack(let selection): selection.isQueueAdd
        default: false
        }
    }
    var changesGroupVolume: Bool {
        switch self {
        case .groupVolume, .adjustGroupVolume: true
        default: false
        }
    }
    public var requiresFreshTopology: Bool {
        switch self { case .join, .leave, .party, .move, .announce, .announceJob, .fadePause: true; default: false }
    }
    public var room: String? {
        switch self {
        case .volume(_, let room): room
        case .mute(_, let room), .fadeVolume(_, let room, _): room
        case .listeningSettings(.speaker(let change)): change.target.room
        default: nil
        }
    }
    public var savedScene: Scene? { if case .scene(let scene, _) = self { scene } else { nil } }

    public var sleepChange: SleepChange? { if case .sleep(let change) = self { change } else { nil } }

    struct Payload {
        let path: [String]
        let body: [String: JSONValue]
        let timeout: TimeInterval
    }
    func payload(in zone: Zone) throws -> Payload {
        _ = try zone.validated()
        var path: [String] = [], body: [String: JSONValue] = ["zone": .string(zone.id.address)]
        let nativePlaylist: Bool = switch self { case .sonosPlaylist, .sonosPlaylistTracks, .queueSelection, .cachedTracks: true; default: false }
        let backgroundAnnouncement: Bool = if case .announceJob = self { true } else { false }
        var timeout: TimeInterval = backgroundAnnouncement ? Announcement.admissionTimeout : isAnnouncement ? Announcement.timeout
            : requiresDJ || savedScene != nil || isQueueAdd || requiresFreshTopology || nativePlaylist ? 600 : 120
        func require(_ flag: Bool, _ message: String) throws { if !flag { throw ContractError.invalid(message) } }
        func source(_ value: String) throws -> String {
            let value = value.trimmingCharacters(in: .whitespacesAndNewlines)
            try require(!value.isEmpty && value.utf8.count <= 4_096 && !value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains), "Enter a complete music source.")
            return value
        }
        if let room {
            try require(zone.members.contains(room), "The room no longer belongs to this group.")
            body["zone"] = .string(RoomID(household: zone.household, room: room).address)
        }
        switch self {
        case .pause: path = ["pause"]
        case .pauseEverywhere(let pause):
            path = ["pause"]; body["zone"] = .string("everywhere"); timeout = 600
            if let revision = pause.audience?.revision { body["expected_revision"] = .string(revision) }
        case .resume: path = ["resume"]
        case .next: path = ["next"]
        case .previous: path = ["previous"]
        case .volume(let n, _), .groupVolume(let n):
            try require((0...100).contains(n), "Volume must be between 0 and 100.")
            path = ["volume"]; body["volume"] = .integer(Int64(n))
            if case .groupVolume = self { body["group"] = .bool(true) }
        case .adjustGroupVolume(let delta):
            try require(delta != 0 && (-100...100).contains(delta), "Choose a group volume change of 1 to 100 points.")
            path = ["volume"]; body["group"] = .bool(true); body["delta"] = .integer(Int64(delta))
        case .mute(let value, _): path = ["mute"]; body["mute"] = .bool(value)
        case .fadeVolume(let level, _, let seconds):
            try require((0...100).contains(level), "Volume must be between 0 and 100.")
            try require((1...60).contains(seconds), "Choose a fade from 1 to 60 seconds.")
            timeout = 600 // Allow the full ramp plus speaker observations and acknowledgement.
            path = ["volume", "fade"]; body["volume"] = .integer(Int64(level))
            body["fade_secs"] = .integer(Int64(seconds))
        case .fadePause(let seconds):
            try require((1...60).contains(seconds), "Choose a fade from 1 to 60 seconds.")
            path = ["pause", "fade"]; body["fade_secs"] = .integer(Int64(seconds))
        case .seek(let secs): path = ["seek"]; body["to_secs"] = .integer(Int64(secs))
        case .tvInput: path = ["tv-input"]
        case .playSource(let uri): path = ["play"]; body["source_uri"] = .string(try source(uri))
        case .playFavorite(let favorite): path = ["play", "favorite"]; body["favorite"] = .string(try source(favorite))
        case .queueAdd(let uri, let next):
            path = ["queue"]; body["source_uri"] = .string(try source(uri)); body["next"] = .bool(next)
        case .queueFavorite(let favorite):
            path = ["queue"]; body = try favorite.fields(in: zone)
        case .sonosPlaylist(let selection):
            path = selection.path; body = try selection.fields(in: zone)
        case .sonosPlaylistTracks(let selection):
            path = ["sonos", "playlists", "tracks"]; body = try selection.fields(in: zone)
        case .lineIn(let selection):
            path = ["line-in", "play"]; body = try selection.fields(in: zone)
        case .cachedTracks(let selection):
            path = selection.path
            body = try selection.fields(in: zone)
        case .playlistTrack(let selection):
            path = selection.path; body = try selection.fields(in: zone)
        case .queuePlay(let item, let revision), .queueRemove(let item, let revision):
            try require(item.position > 0 && item.playable && !revision.isEmpty, "Refresh this queue before editing it.")
            body["position"] = .integer(Int64(item.position)); body["expected_revision"] = .string(revision)
            if case .queuePlay = self { path = ["queue", "play"]; body["expected_uri"] = .string(item.uri!) }
            else { path = ["queue", "remove"]; body["expected_uris"] = .array([.string(item.uri!)]) }
        case .queueRemoveBlock(let removal):
            path = ["queue", "remove"]; body = try removal.fields(in: zone)
        case .queueMove(let move):
            path = ["queue", "move"]; body = move.fields(in: zone)
        case .queueSelection(let selection):
            path = ["queue", "selection"]; body = try selection.fields(in: zone)
        case .djStart(let mood): path = ["dj", "start"]; if let mood { body["mood"] = .string(try source(mood)) }
        case .djStop: path = ["dj", "stop"]
        case .djSkip: path = ["dj", "skip"]
        case .djFeedback(let like): path = ["dj", "feedback"]; body["signal"] = .string(like ? "like" : "dislike")
        case .djSteer(let mood, let seconds):
            try require((60...604_800).contains(seconds), "Choose a steering duration from one minute to one week.")
            path = ["dj", "steer"]; body["mood"] = .string(try source(mood)); body["for_secs"] = .integer(Int64(seconds))
        case .djFilters(let change): path = ["dj", "steer"]; body = try change.fields(in: zone)
        case .djClear: path = ["dj", "steer"]; body["clear"] = .bool(true)
        case .join(let room, let to):
            try require(zone.members.contains(room), "The room no longer belongs to this group.")
            try require(to.household == zone.household, "Rooms in different households cannot share a group.")
            path = ["group"]
            body["zone"] = .string(RoomID(household: zone.household, room: room).address)
            body["to"] = .string(to.address)
        case .leave(let room):
            try require(zone.members.contains(room), "The room no longer belongs to this group.")
            try require(zone.members.count > 1, "This room already plays on its own.")
            path = ["ungroup"]
            body["zone"] = .string(RoomID(household: zone.household, room: room).address)
        case .party:
            path = ["party"]
        case .move(let to, let copy):
            try require(copy || to.household == zone.household,
                        "Different households cannot share a group. Replay there instead.")
            try require(to != zone.id, "Choose a different destination room.")
            path = ["move"]
            body["to"] = .string(to.address)
            body["copy"] = .bool(copy)
        case .announce(let announcement):
            path = ["announce"]; body = try announcement.fields(in: zone)
        case .announceJob(let announcement):
            path = ["announcements"]; body = try announcement.fields(in: zone)
        case .listeningSettings(let change):
            path = change.path; body = try change.fields(in: zone)
        case .sleep(let change):
            path = ["sleep"]; body.merge(try change.fields()) { _, new in new }
        case .scene(let scene, let fade):
            _ = try scene.validated()
            try require(!scene.name.isEmpty, "The scene has no name.")
            path = ["scenes", scene.name, "apply"]; body = [:]
            if let fade {
                try require((1...60).contains(fade), "Scene fades must be from 1 to 60 seconds.")
                body["fade_secs"] = .integer(Int64(fade))
            }
        }
        return Payload(path: path, body: body, timeout: timeout)
    }

    /// A client preflight is not an atomic reservation against other controllers.
    public func validate(before: ZoneState, current: ZoneState) throws {
        _ = try current.validated(for: before.zone)
        let matches: Bool
        switch self {
        case .volume: matches = before.volume != nil && before.volume == current.volume
        case .fadeVolume:
            matches = before.volume != nil && before.volume == current.volume
                && before.mute != nil && before.mute == current.mute
        case .fadePause:
            matches = current.isPlaying && !current.hasPlaybackError && current.track != nil
                && before.samePlayback(as: current)
        case .groupVolume, .adjustGroupVolume: matches = before.groupVolume != nil && before.groupVolume == current.groupVolume
        case .mute: matches = before.mute != nil && before.mute == current.mute
        case .pauseEverywhere, .queuePlay, .queueRemove, .queueRemoveBlock, .queueMove, .join, .leave, .party, .move, .scene, .sleep:
            matches = true // Native queue checks and fresh topology validation remain mandatory.
        case .djFilters:
            // Stored steering, not the current track, is compared separately.
            matches = true
        case .listeningSettings:
            // Tone is per speaker; order applies to the queue, not its current
            // track. The setting/source/DJ preflight is checked separately.
            matches = true
        case .queueAdd(_, let next): matches = !next || before.samePlayback(as: current)
        case .queueFavorite(let favorite): matches = !favorite.next || before.samePlayback(as: current)
        case .sonosPlaylist(let selection): matches = selection.action == .append || before.samePlayback(as: current)
        case .sonosPlaylistTracks(let selection):
            // Explicit destinations have their own playback and queue observations.
            matches = selection.target != nil || selection.action == .append || before.samePlayback(as: current)
        case .queueSelection:
            // Source playback can advance while its retained queue is copied.
            // Every destination has a separate playback and queue observation.
            matches = true
        case .cachedTracks(let selection): matches = selection.target != nil || selection.action == .append || before.samePlayback(as: current)
        case .playlistTrack(let selection): matches = selection.allowsTrackProgress || before.samePlayback(as: current)
        default: matches = before.samePlayback(as: current)
        }
        guard matches else { throw ContractError.invalid("The reviewed playback or level changed. Review its current state again.") }
        if case .seek(let seconds) = self {
            guard ["playing", "paused"].contains(current.transportState), let duration = current.track?.durationSecs,
                  duration > 0, seconds < duration, current.track?.positionSecs != nil else {
                throw ContractError.invalid("This source does not report a seekable position.")
            }
        }
    }
    /// Re-read topology immediately before a house-layout mutation. This closes
    /// stale-review mistakes, not the unavoidable race with another controller
    /// between this read and the daemon's write.
    public func validateTopology(reviewed: Zone, current: [Zone]) throws {
        guard requiresFreshTopology else { return }
        let current = try Zone.validate(current)
        guard let source = current.first(where: {
            $0.household == reviewed.household && $0.members.contains(reviewed.coordinatorRoom)
        }), source.sameGroup(as: reviewed) else {
            throw ContractError.invalid("The selected group changed. Refresh the house and review this action again.")
        }
        func destination(_ id: RoomID) throws -> Zone {
            guard let target = current.first(where: {
                $0.household == id.household && $0.members.contains(id.room)
            }) else {
                throw ContractError.invalid("The destination room is no longer in the house.")
            }
            return target
        }
        switch self {
        case .announce(let announcement), .announceJob(let announcement):
            try announcement.validateTopology(current)
        case .join(let room, let to):
            guard source.members.contains(room) else {
                throw ContractError.invalid("The room no longer belongs to the selected group.")
            }
            let target = try destination(to)
            guard source.household == target.household else {
                throw ContractError.invalid("Rooms in different households cannot share a group.")
            }
            guard !source.sameGroup(as: target) else {
                throw ContractError.invalid("These rooms already share a group.")
            }
        case .leave(let room):
            guard source.members.contains(room), source.members.count > 1 else {
                throw ContractError.invalid("This room no longer needs to be separated from this group.")
            }
        case .party:
            guard current.filter({ $0.household == source.household }).count > 1 else {
                throw ContractError.invalid("This household already has one group.")
            }
        case .move(let to, let copy):
            let target = try destination(to)
            guard copy || source.household == target.household else {
                throw ContractError.invalid("Different households cannot share a group. Replay there instead.")
            }
            guard !source.sameGroup(as: target) else {
                throw ContractError.invalid("Choose a destination outside the selected group.")
            }
        default:
            break
        }
    }

    func receipt(_ data: Data, in zone: Zone? = nil) throws -> CommandReceipt {
        switch self {
        case .pauseEverywhere(let pause):
            guard let audience = pause.audience else { throw ClientError.unreadable }
            return try audience.playbackReceipt(data)
        case .announceJob(let announcement):
            let job = try DaemonClient.decode(AnnouncementJob.self, from: data).admitted(for: announcement)
            return CommandReceipt(title: "Announcement accepted",
                                  detail: "Job \(job.id) · \(job.rooms.joined(separator: ", "))\nAdmission does not mean the clip has played. Follow Announcement jobs for its restoration receipt.",
                                  announcementJob: job)
        case .announce(let announcement):
            let report = try DaemonClient.decode(AnnouncementReport.self, from: data).validated(for: announcement)
            return CommandReceipt(title: report.clean ? report.done : "Announcement needs attention",
                                  detail: report.detail, partial: !report.clean)
        case .sleep(let change): return try change.receipt(data, in: zone)
        case .listeningSettings(let change): return try change.receipt(data)
        case .scene(let scene, _):
            let report = try DaemonClient.decode(SceneReport.self, from: data)
            guard report.scene == scene.name, !report.done.isEmpty,
                  !report.complete || (report.failed ?? []).isEmpty else { throw ClientError.unreadable }
            let lines = report.steps + (report.failed ?? []).map { "Failed: \($0.step) — \($0.error)" } +
                (report.skipped ?? []).map { "Skipped: \($0)" } + (report.notes ?? []).map(\.detail)
            return CommandReceipt(title: report.complete ? report.done : "Scene partially applied",
                                  detail: ([report.done] + lines).joined(separator: "\n"), partial: !report.complete)
        case .djFeedback(let like):
            // DjFeedbackDto is not OutcomeDto: it has no `changed` field.
            struct Feedback: Decodable { let zone: String; let work: String; let composer: String; let signal: String; let done: String }
            let report = try DaemonClient.decode(Feedback.self, from: data)
            guard !report.done.isEmpty, !report.work.isEmpty, !report.zone.isEmpty,
                  report.signal == (like ? "like" : "dislike"),
                  zone == nil || report.zone == zone?.coordinatorRoom else { throw ClientError.unreadable }
            return CommandReceipt(title: report.done, detail: report.work + "\n" + report.done)
        case .queueFavorite(let favorite): return try favorite.receipt(data, in: zone)
        case .sonosPlaylist(let selection): return try selection.receipt(data, in: zone)
        case .sonosPlaylistTracks(let selection): return try selection.receipt(data, in: zone)
        case .cachedTracks(let selection): return try selection.receipt(data, in: zone)
        case .playlistTrack(let selection): return try selection.receipt(data, in: zone)
        case .queueAdd:
            let report = try DaemonClient.decode(QueueAdded.self, from: data)
            guard report.first > 0 else { throw ClientError.unreadable }
            return CommandReceipt(title: report.done, detail: "Added \(report.count) entries at position \(report.first).\n" + (report.notes ?? []).map(\.detail).joined(separator: "\n"))
        case .queueRemove(let item, _):
            struct Removed: Decodable { let done: String; let position: UInt32; let count: UInt32; let remaining: UInt32; let undoable: Bool }
            let r = try DaemonClient.decode(Removed.self, from: data)
            guard r.position == item.position, r.count == 1 else { throw ClientError.unreadable }
            let undo = r.undoable
                ? "Undo is available while the queue and playback still match this edit."
                : "This removal cannot be undone."
            return CommandReceipt(title: r.done, detail: "\(r.remaining) queue entries remain. " + undo)
        case .queueRemoveBlock(let removal): return try removal.receipt(data, in: zone)
        case .queueMove(let move): return try move.receipt(data, in: zone)
        case .queueSelection(let selection): return try selection.receipt(data, in: zone)
        default:
            let report = try DaemonClient.decode(Outcome.self, from: data)
            guard !report.done.isEmpty else { throw ClientError.unreadable }
            if case .volume = self { guard let n = report.volume, (0...100).contains(n) else { throw ClientError.unreadable } }
            if changesGroupVolume {
                guard let n = report.volume, (0...100).contains(n) else { throw ClientError.unreadable }
                return CommandReceipt(title: report.done, detail: (["Group volume \(n)%"] + (report.notes ?? []).map(\.detail)).joined(separator: "\n"))
            }
            return CommandReceipt(title: report.done, detail: report.detail)
        }
    }
}
