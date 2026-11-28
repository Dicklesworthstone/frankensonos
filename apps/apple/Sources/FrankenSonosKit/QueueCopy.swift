import Foundation

/// A repeated occurrence receives a fresh local id; its native queue position
/// stays unchanged. Copy order never rearranges the source queue.
public struct QueueCopyChoice: Equatable, Identifiable, Sendable {
    public let id: UUID
    public let item: QueueItem
    fileprivate init(_ item: QueueItem) { id = UUID(); self.item = item }
}

/// An ordered native selection across ordinary queue pages and search results.
/// It is separate from the consecutive block editor, which has different rules.
public struct QueueCopyDraft: Equatable, Sendable {
    public static let maximumCount = 10
    public private(set) var id = UUID()
    public private(set) var zone: Zone?
    public private(set) var revision: String?
    public private(set) var total: UInt32 = 0
    public private(set) var choices: [QueueCopyChoice] = []
    public private(set) var target = ""
    public var isEmpty: Bool { choices.isEmpty }

    public init() {}
    public mutating func clear() { self = Self() }
    public mutating func setDestination(_ value: String) { target = value }

    public static func canSelect(_ item: QueueItem) -> Bool {
        QueueMove.hasIdentity(item)
            && [Optional(item.title), item.creator, item.album].allSatisfy { ($0?.utf8.count ?? 0) <= 16_384 }
            && item.uri?.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains) != true
    }

    static func sameOccurrence(_ left: QueueItem, _ right: QueueItem) -> Bool {
        left.position == right.position
            && PlaylistContentsRequest.exact(left.uri, right.uri)
            && PlaylistContentsRequest.exact(left.title, right.title)
            && PlaylistContentsRequest.exact(left.creator, right.creator)
            && PlaylistContentsRequest.exact(left.album, right.album)
    }

    private mutating func observe(_ items: [QueueItem], in zone: Zone, revision: String, total: UInt32) throws {
        _ = try zone.validated()
        guard QueueMove.validRevision(revision) else {
            throw ContractError.invalid("Refresh the source queue before choosing tracks to copy.")
        }
        if self.zone?.sameGroup(as: zone) != true || self.total != total
            || !PlaylistContentsRequest.exact(self.revision, revision) { clear() }
        for choice in choices {
            if let item = items.first(where: { $0.position == choice.item.position }),
               !Self.sameOccurrence(choice.item, item) {
                clear()
                throw ContractError.invalid("A selected queue occurrence changed. Choose the tracks again.")
            }
        }
        self.zone = zone; self.revision = revision; self.total = total
    }

    public mutating func observe(_ page: QueuePage, in zone: Zone, offset: UInt32) throws {
        do {
            _ = try page.validated(offset: offset)
            guard let revision = page.revision else {
                throw ContractError.invalid("Read the queue revision before choosing tracks to copy.")
            }
            try observe(page.items, in: zone, revision: revision, total: page.total)
        } catch { clear(); throw error }
    }

    public mutating func append(_ item: QueueItem, from page: QueuePage, in zone: Zone, offset: UInt32) throws {
        try observe(page, in: zone, offset: offset)
        guard page.items.contains(where: { Self.sameOccurrence($0, item) }) else {
            throw ContractError.invalid("Choose an occurrence from the current queue page.")
        }
        try append(item)
    }

    /// The search model issues this value only from a current observed result.
    public mutating func append(_ selection: QueueSearchSelection) throws {
        try observe([selection.item], in: selection.zone, revision: selection.revision, total: selection.total)
        try append(selection.item)
    }

    private mutating func append(_ item: QueueItem) throws {
        guard Self.canSelect(item), item.position <= total, choices.count < Self.maximumCount else {
            throw ContractError.invalid("Choose at most ten readable queue occurrences for one copy.")
        }
        choices.append(QueueCopyChoice(item)); id = UUID()
    }

    public mutating func repeatChoice(_ choiceID: UUID) throws {
        guard let choice = choices.first(where: { $0.id == choiceID }) else {
            throw ContractError.invalid("This selected occurrence is no longer current.")
        }
        try append(choice.item)
    }

    public mutating func remove(_ choiceID: UUID) throws {
        guard let index = choices.firstIndex(where: { $0.id == choiceID }) else {
            throw ContractError.invalid("This selected occurrence is no longer current.")
        }
        choices.remove(at: index); id = UUID()
    }

    public mutating func move(_ choiceID: UUID, by step: Int) throws {
        guard [-1, 1].contains(step), let index = choices.firstIndex(where: { $0.id == choiceID }),
              choices.indices.contains(index + step) else {
            throw ContractError.invalid("Move a selected occurrence one place within the copy order.")
        }
        choices.swapAt(index, index + step); id = UUID()
    }
}

/// Source proof and destination proof remain independent. The daemon obtains
/// native playback metadata from the source; the app submits only positions.
public struct QueueCopySelection: Equatable, Sendable {
    public let zone: Zone
    public let revision: String
    public let total: UInt32
    public let choices: [QueueCopyChoice]
    public let action: SonosPlaylistAction
    public let target: String
    private(set) var audience: SonosPlaylistAudience?
    private(set) var sourceAudience: SonosPlaylistAudience?
    public private(set) var expectedQueueRevision: String?

    public init(_ draft: QueueCopyDraft, action: SonosPlaylistAction) throws {
        guard let zone = draft.zone, let revision = draft.revision, QueueMove.validRevision(revision),
              (1...QueueCopyDraft.maximumCount).contains(draft.choices.count),
              draft.choices.allSatisfy({ QueueCopyDraft.canSelect($0.item) && $0.item.position <= draft.total }) else {
            throw ContractError.invalid("Choose one to ten current native queue occurrences before reviewing a copy.")
        }
        let value = draft.target.trimmingCharacters(in: .whitespacesAndNewlines)
        let target = value.isEmpty ? zone.id.address : value
        guard SonosPlaylistAudience.validText(target) else {
            throw ContractError.invalid("Choose a destination room, saved alias, or every group in the source household.")
        }
        self.zone = try zone.validated(); self.revision = revision; total = draft.total
        choices = draft.choices; self.action = action; self.target = target
    }

    public var positions: [UInt32] { choices.map(\.item.position) }
    public var title: String { "\(action.title): \(choices.count) copied queue \(choices.count == 1 ? "entry" : "entries")" }
    public var destinationSummary: String { audience?.summary ?? target }
    public var explanation: String {
        let order = choices.enumerated().map { index, choice in
            "\(index + 1). \(choice.item.title.isEmpty ? "Untitled entry" : choice.item.title) · source position \(choice.item.position)"
        }.joined(separator: "\n")
        let effect = action == .play
            ? "Replaces each destination queue and plays the first copied entry with shuffle and repeat off. Playback caps apply."
            : action == .next
                ? "Inserts the selection after each destination's current queue entry, or appends when another source is selected. Playback is not started or resumed."
                : "Appends the selection to each destination queue without starting or resuming playback."
        return "Source queue: \(zone.title) · \(zone.household)\nDestinations: \(destinationSummary)\n\(order)\n\n\(effect) Repeated positions are intentional repeats. The source queue and playback stay unchanged unless its group is included; an included source is copied last. Native metadata comes from the speakers. Source occurrences, physical groups and destination observations are checked again before one command is sent. Undo depends on the daemon retaining and verifying a bounded backup or inserted ranges; inspect the result and Activity."
    }

    func bound(to targets: SonosPlaylistTargetObservation, source: SonosPlaylistAudience) throws -> Self {
        var value = self; value.audience = targets.audience; value.sourceAudience = source
        value.expectedQueueRevision = targets.destinations.count == 1 ? targets.destinations.first?.queue.revision : nil
        return value
    }

    func fields(in current: Zone) throws -> [String: JSONValue] {
        _ = try current.validated()
        guard zone.sameGroup(as: current) else {
            throw ContractError.invalid("The original queue group changed. Choose its tracks again.")
        }
        var fields: [String: JSONValue] = [
            "zone": .string(zone.id.address), "target": .string(target),
            "positions": .array(positions.map { .integer(Int64($0)) }),
            "expected_revision": .string(revision), "mode": .string(action.rawValue)
        ]
        if let audience { fields["expected_target_revision"] = .string(audience.revision) }
        if let expectedQueueRevision { fields["expected_queue_revision"] = .string(expectedQueueRevision) }
        return fields
    }

    func readSourceAudience(_ client: DaemonClient, zones: [Zone]) async throws -> SonosPlaylistAudience {
        try Task.checkCancellation()
        let value = try await client.get(SonosPlaylistAudience.self, ["rooms", "resolve"],
            query: [URLQueryItem(name: "target", value: zone.id.address)])
        try Task.checkCancellation()
        let groups = try value.zones(for: zone, target: zone.id.address, in: zones)
        guard groups.count == 1, groups[0].sameGroup(as: zone),
              sourceAudience.map({ $0.matches(value) }) != false else {
            throw ContractError.invalid("The original source group's physical membership changed. Choose its queue tracks again.")
        }
        return value
    }

    func validate(using read: (UInt32) async throws -> QueuePage) async throws {
        var seen = Set<UInt32>()
        for choice in choices where seen.insert(choice.item.position).inserted {
            try Task.checkCancellation()
            let page = try await read(choice.item.position).validated(offset: choice.item.position - 1, limit: 1)
            try Task.checkCancellation()
            guard page.total == total, PlaylistContentsRequest.exact(page.revision, revision),
                  let current = page.items.first, QueueCopyDraft.sameOccurrence(current, choice.item) else {
                throw ContractError.invalid("A selected source queue occurrence changed. Choose the tracks again; nothing was sent.")
            }
        }
    }

    func failure(_ data: Data) throws -> APIProblem? {
        guard action == .play else { return nil }
        struct Failure: Decodable {
            let code: String
            let detail: String
            let hint: String?
            let batch: SonosPlaylistPlaybackBatch?
        }
        let report = try DaemonClient.decode(Failure.self, from: data)
        guard let batch = report.batch else { return nil }
        guard let audience, !batch.complete, SonosPlaylistAudience.validText(report.code),
              !report.detail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              batch.results.contains(where: {
                  $0.result.status != "succeeded" || $0.result.notes?.contains(where: { $0.code == "SKIPPED" }) == true
              }) else { throw ClientError.unreadable }
        let summary = try batch.summary(for: audience, changed: true)
        return APIProblem(code: report.code, detail: report.detail + "\n" + summary.detail, hint: report.hint)
    }

    func receipt(_ data: Data, in current: Zone?) throws -> CommandReceipt {
        guard let current, let audience else { throw ClientError.unreadable }
        _ = try fields(in: current)
        struct Receipt: Decodable {
            let done: String
            let sourceZone: String
            let zone: String
            let positions: [UInt32]
            let titles: [String]
            let mode: String
            let changed: Bool
            let notes: [Note]
            let first: UInt32?
            let count: UInt32?
            let playingQueue: Bool?
            let batch: SonosPlaylistPlaybackBatch?
            let queueBatch: SonosPlaylistQueueBatch?
        }
        let report = try DaemonClient.decode(Receipt.self, from: data)
        guard !report.done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              PlaylistContentsRequest.exact(report.sourceZone, zone.id.address),
              report.positions == positions, report.mode == action.rawValue,
              report.titles.count == choices.count,
              zip(report.titles, choices).allSatisfy({ PlaylistContentsRequest.exact($0.0, $0.1.item.title) }),
              report.notes.allSatisfy({ SonosPlaylistAudience.validText($0.code)
                  && !$0.detail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) else {
            throw ClientError.unreadable
        }
        let detail: String
        var partial = report.notes.contains(where: { $0.code == "SKIPPED" })
        if action == .play {
            guard report.queueBatch == nil, report.first == nil, report.count == nil, report.playingQueue == nil,
                  PlaylistContentsRequest.exact(report.zone,
                    audience.groups.count == 1 ? audience.groups[0].coordinatorRoom : target) else {
                throw ClientError.unreadable
            }
            if let batch = report.batch {
                let summary = try batch.summary(for: audience, changed: report.changed)
                detail = summary.detail; partial = partial || summary.partial
            } else {
                guard audience.groups.count == 1 else { throw ClientError.unreadable }
                detail = report.changed ? "Played \(choices.count) copied queue occurrences in the supplied order."
                    : "No playback change was reported for the copied queue occurrences."
            }
        } else {
            guard report.batch == nil, let batch = report.queueBatch else { throw ClientError.unreadable }
            let summary = try batch.summary(for: audience, count: UInt32(choices.count), changed: report.changed)
            if let single = batch.single {
                guard PlaylistContentsRequest.exact(report.zone, single.zone), report.first == single.first,
                      report.count == single.count, report.playingQueue == single.playingQueue else { throw ClientError.unreadable }
            } else {
                guard PlaylistContentsRequest.exact(report.zone, target), report.first == nil,
                      report.count == nil, report.playingQueue == nil else { throw ClientError.unreadable }
            }
            detail = summary.detail; partial = partial || summary.partial
        }
        return CommandReceipt(title: report.done,
            detail: ([detail] + report.notes.map(\.detail)).joined(separator: "\n"), partial: partial)
    }
}

extension DaemonClient {
    /// One occurrence per read keeps source proof bounded independently of page
    /// size, queue search coverage, and the number of intentional repeats.
    func queueCopyPage(_ zone: Zone, position: UInt32) async throws -> QueuePage {
        guard position > 0 else { throw ClientError.unreadable }
        struct Page: Decodable {
            let zone: String
            let total: UInt32
            let revision: String
            let playing: UInt32?
            let items: [QueueItem]
        }
        let page = try await get(Page.self, ["zones", zone.id.address, "queue"], query: [
            URLQueryItem(name: "offset", value: String(position - 1)), URLQueryItem(name: "limit", value: "1")
        ])
        guard PlaylistContentsRequest.exact(page.zone, zone.coordinatorRoom) else { throw ClientError.unreadable }
        return try QueuePage(total: page.total, items: page.items, playing: page.playing, revision: page.revision)
            .validated(offset: position - 1, limit: 1)
    }
}
