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
    private(set) var queueRevision: String?

    public init(_ draft: CachedTrackDraft, in zone: Zone, action: SonosPlaylistAction) throws {
        guard (1...CachedTrackDraft.limit).contains(draft.choices.count) else {
            throw ContractError.invalid("Choose one to ten library tracks.")
        }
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
        return "\(effect)\n\n\(order)"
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

    func fields(in current: Zone) throws -> [String: JSONValue] {
        guard zone.sameGroup(as: current) else { throw ContractError.invalid("Choose the destination group again.") }
        var fields: [String: JSONValue] = [
            "zone": .string(zone.id.address),
            "tracks": .array(choices.map { .object(["source_uri": .string($0.uri), "title": .string($0.title)]) })
        ]
        if let queueRevision { fields["expected_revision"] = .string(queueRevision) }
        if action != .play { fields["next"] = .bool(action == .next) }
        return fields
    }

    func receipt(_ data: Data, in current: Zone?) throws -> CommandReceipt {
        guard current?.sameGroup(as: zone) == true else { throw ClientError.unreadable }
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
