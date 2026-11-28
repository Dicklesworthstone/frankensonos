import Foundation

/// Retain the observed source page so repeated URIs at separate album or playlist
/// positions stay distinct. At most ten pages of fifty rows are retained.
private enum CachedTrackPage: Equatable, Sendable {
    case library(LibraryBrowseRequest, LibraryCatalogPage)
    case playlist(PlaylistContentsRequest, PlaylistContentsPage)

    func confirm(using client: DaemonClient) async throws {
        let matches: Bool
        switch self {
        case .library(let request, let expected):
            matches = try await client.libraryCatalog(request) == expected
        case .playlist(let request, let expected):
            matches = try await client.playlistContents(request) == expected
        }
        guard matches else { throw LibraryCatalogError.selectionExpired }
    }
}

public struct CachedTrackChoice: Equatable, Identifiable, Sendable {
    public let id = UUID()
    public let uri: String
    public let title: String
    public let origin: String
    fileprivate let page: CachedTrackPage

    fileprivate init(uri: String, title: String, origin: String, page: CachedTrackPage) {
        self.uri = uri; self.title = title; self.origin = origin; self.page = page
    }
}

extension LibraryCatalogModel {
    public func trackChoice(_ selection: LibraryCatalogSelection) throws -> CachedTrackChoice {
        guard let item = resolve(selection), item.kind == "track", let page else {
            throw LibraryCatalogError.selectionExpired
        }
        var origin = album?.title ?? "Library tracks"
        if !request.query.isEmpty { origin += " · " + request.query }
        if let disc = item.discNumber, let track = item.trackNumber { origin += " · disc \(disc), track \(track)" }
        return CachedTrackChoice(uri: item.sourceUri, title: item.title, origin: origin, page: .library(request, page))
    }
}

extension PlaylistContentsModel {
    public func trackChoice(_ item: PlaylistTrack, from id: UUID) throws -> CachedTrackChoice {
        guard canChoose, let observed = observation, observed.id == id, let revision = observed.page.revision,
              observed.page.items.contains(where: { $0.sameOccurrence(as: item) }) else {
            throw LibraryCatalogError.selectionExpired
        }
        let request = try PlaylistContentsRequest(playlistUri: observed.request.playlistUri,
            query: observed.request.query, offset: observed.request.offset, expectedRevision: revision)
        return CachedTrackChoice(uri: item.sourceUri, title: item.title,
            origin: "\(observed.page.name) · position \(item.position)", page: .playlist(request, observed.page))
    }
}

public struct CachedTrackDraft: Equatable, Sendable {
    public static let limit = 10
    public private(set) var choices: [CachedTrackChoice] = []
    public init() {}

    public mutating func add(_ choice: CachedTrackChoice) throws {
        guard choices.count < Self.limit else { throw ContractError.invalid("Choose at most ten tracks.") }
        // Even a repeat of the same occurrence needs its own id for move/remove.
        choices.append(CachedTrackChoice(uri: choice.uri, title: choice.title, origin: choice.origin, page: choice.page))
    }

    public mutating func remove(_ id: UUID) { choices.removeAll { $0.id == id } }

    public mutating func move(_ id: UUID, by step: Int) {
        guard [-1, 1].contains(step), let index = choices.firstIndex(where: { $0.id == id }),
              choices.indices.contains(index + step) else { return }
        choices.swapAt(index, index + step)
    }
}

public struct CachedTrackSelection: Equatable, Sendable {
    public let choices: [CachedTrackChoice]
    public let zone: Zone
    public let action: SonosPlaylistAction
    /// Nil uses the selected group's queue-revision contract.
    public let target: String?
    private(set) var audience: SonosPlaylistAudience?
    private var queueTotals: [RoomID: UInt32] = [:]
    private(set) var queueRevision: String?
    var isBound: Bool { target != nil ? audience != nil : queueRevision != nil }
    var destinationSummary: String? { audience?.summary ?? target }
    var path: [String] {
        if target != nil { return ["sources", "control"] }
        return action == .play ? ["play", "tracks"] : ["queue", "tracks"]
    }

    public init(_ draft: CachedTrackDraft, in zone: Zone, action: SonosPlaylistAction, target: String? = nil) throws {
        guard (1...CachedTrackDraft.limit).contains(draft.choices.count) else {
            throw ContractError.invalid("Choose one to ten library tracks.")
        }
        let selector = target?.trimmingCharacters(in: .whitespacesAndNewlines)
        if let selector {
            guard SonosPlaylistAudience.validText(selector), selector.unicodeScalars.count <= 128 else {
                throw ContractError.invalid("Enter a room, a saved room set, or everywhere (up to 128 characters).")
            }
        }
        self.target = selector
        self.choices = draft.choices; self.zone = try zone.validated(); self.action = action
    }

    var title: String { "\(action.title) · \(choices.count) selected tracks" }

    var explanation: String {
        let effect: String = switch action {
        case .play: "Replaces this group's queue and starts the first selected track in normal order."
        case .next: "Inserts after the current queue entry, or appends when this group uses another source. Playback continues in its current state."
        case .append: "Adds these tracks to the end of the queue. Playback continues in its current state."
        }
        let order = choices.enumerated().map { index, choice in
            "\(index + 1). \(choice.title) · \(choice.origin)\n\(choice.uri)"
        }.joined(separator: "\n")
        guard let target else { return "\(effect)\n\n\(order)" }
        let effectAcross: String = switch action {
        case .play: "Replaces each destination queue and starts its first selected track. Groups start independently."
        case .next: "Inserts after each group's current queue entry, or appends when that group uses another source. Playback continues in its current state."
        case .append: "Appends the selection to each destination queue. Playback continues in its current state."
        }
        return "\(effectAcross)\nDestination: \(target)\n\n\(order)"
    }

    func confirmSources(using client: DaemonClient) async throws {
        var checked: [CachedTrackPage] = []
        for choice in choices where !checked.contains(choice.page) {
            try Task.checkCancellation()
            try await choice.page.confirm(using: client)
            checked.append(choice.page)
        }
    }

    func bound(to queue: SourceQueueReview) -> Self {
        var bound = self; bound.queueRevision = queue.revision; return bound
    }

    func bound(to targets: SonosPlaylistTargetObservation) -> Self {
        var bound = self; bound.audience = targets.audience
        bound.queueTotals = Dictionary(uniqueKeysWithValues: targets.destinations.map { ($0.zone.id, $0.queue.total) })
        return bound
    }

    func fields(in current: Zone) throws -> [String: JSONValue] {
        guard zone.sameGroup(as: current) else { throw ContractError.invalid("Choose the destination group again.") }
        let tracks = JSONValue.array(choices.map { .object(["source_uri": .string($0.uri), "title": .string($0.title)]) })
        if let target {
            var fields: [String: JSONValue] = ["zone": .string(target), "mode": .string(action.rawValue),
                "source": .object(["kind": .string("tracks"), "tracks": tracks])]
            if let audience { fields["expected_revision"] = .string(audience.revision) }
            return fields
        }
        var fields: [String: JSONValue] = ["zone": .string(zone.id.address), "tracks": tracks]
        if let queueRevision { fields["expected_revision"] = .string(queueRevision) }
        if action != .play { fields["next"] = .bool(action == .next) }
        return fields
    }

    func failure(_ data: Data) throws -> APIProblem? {
        guard action == .play, let audience else { return nil }
        struct Envelope: Decodable { let batch: SonosPlaylistPlaybackBatch? }
        guard let batch = try DaemonClient.decode(Envelope.self, from: data).batch else { return nil }
        let problem = try DaemonClient.decode(APIProblem.self, from: data)
        let summary = try playbackSummary(batch, audience: audience, changed: true)
        guard summary.partial else { throw ClientError.unreadable }
        return APIProblem(code: problem.code, detail: problem.detail + "\n" + summary.detail, hint: problem.hint)
    }

    private func playbackSummary(_ batch: SonosPlaylistPlaybackBatch, audience: SonosPlaylistAudience,
                                 changed: Bool) throws -> SonosPlaylistBatchSummary {
        let complete = batch.results.allSatisfy {
            $0.result.status == "succeeded" && $0.result.notes?.contains(where: { $0.code == "SKIPPED" }) != true
        }
        guard batch.complete == complete else { throw ClientError.unreadable }
        return try batch.summary(for: audience, changed: changed)
    }

    private func roomSetReceipt(_ data: Data, audience: SonosPlaylistAudience) throws -> CommandReceipt {
        if action == .play {
            struct Envelope: Decodable { let batch: SonosPlaylistPlaybackBatch? }
            let played = try DaemonClient.decode(Outcome.self, from: data)
            guard SonosPlaylistAudience.validText(played.done) else { throw ClientError.unreadable }
            let skipped = played.notes?.contains(where: { $0.code == "SKIPPED" }) == true
            guard let batch = try DaemonClient.decode(Envelope.self, from: data).batch else {
                guard audience.groups.count == 1 else { throw ClientError.unreadable }
                return CommandReceipt(title: played.done, detail: played.detail, partial: skipped)
            }
            let summary = try playbackSummary(batch, audience: audience, changed: played.changed)
            guard !batch.complete || !skipped else { throw ClientError.unreadable }
            return CommandReceipt(title: played.done, detail: ([summary.detail] + (played.notes ?? []).map(\.detail))
                .joined(separator: "\n"), partial: summary.partial)
        }
        struct Envelope: Decodable { let complete: Bool? }
        if try DaemonClient.decode(Envelope.self, from: data).complete != nil {
            let batch = try DaemonClient.decode(SonosPlaylistQueueBatch.self, from: data)
            guard batch.complete == batch.failed.isEmpty, !batch.undoable || !batch.added.isEmpty,
                  batch.added.allSatisfy({ withinQueue(first: $0.queue.first, room: $0.queue.zone, household: $0.household) })
            else { throw ClientError.unreadable }
            let changed = !batch.added.isEmpty || batch.failed.contains(where: { $0.error.code == "OUTCOME_UNCERTAIN" })
            let summary = try batch.summary(for: audience, count: UInt32(choices.count), changed: changed)
            return CommandReceipt(title: batch.done, detail: summary.detail, partial: summary.partial)
        }
        guard audience.groups.count == 1, let group = audience.groups.first else { throw ClientError.unreadable }
        let added = try DaemonClient.decode(SonosPlaylistQueueBatch.Added.Queue.self, from: data)
        guard added.zone == group.coordinatorRoom, SonosPlaylistAudience.validText(added.done),
              added.count == UInt32(choices.count), withinQueue(first: added.first, room: added.zone, household: group.household),
              UInt64(added.first) + UInt64(added.count) - 1 <= UInt64(UInt32.max) else { throw ClientError.unreadable }
        return CommandReceipt(title: added.done, detail: "\(added.zone) · \(group.household): Added \(added.count) tracks at queue position \(added.first).")
    }

    private func withinQueue(first: UInt32, room: String, household: String) -> Bool {
        guard let total = queueTotals[RoomID(household: household, room: room)] else { return false }
        return first > 0 && UInt64(first) <= UInt64(total) + 1
    }

    func receipt(_ data: Data, in current: Zone?) throws -> CommandReceipt {
        guard current?.sameGroup(as: zone) == true else { throw ClientError.unreadable }
        if target != nil {
            guard let audience else { throw ClientError.unreadable }
            return try roomSetReceipt(data, audience: audience)
        }
        if action == .play {
            let played = try DaemonClient.decode(Outcome.self, from: data)
            guard !played.done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw ClientError.unreadable }
            return CommandReceipt(title: played.done, detail: played.detail,
                partial: played.notes?.contains(where: { $0.code == "SKIPPED" }) == true)
        }
        struct Destination: Decodable { let zone: String }
        let added = try DaemonClient.decode(QueueAdded.self, from: data)
        let destination = try DaemonClient.decode(Destination.self, from: data)
        guard destination.zone.utf8.elementsEqual(zone.coordinatorRoom.utf8),
              !added.done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              added.first > 0, added.count == UInt32(choices.count),
              UInt64(added.first) + UInt64(added.count) - 1 <= UInt64(UInt32.max) else { throw ClientError.unreadable }
        return CommandReceipt(title: added.done, detail: (["Added \(added.count) tracks at queue position \(added.first)."]
            + (added.notes ?? []).map(\.detail)).joined(separator: "\n"))
    }
}
