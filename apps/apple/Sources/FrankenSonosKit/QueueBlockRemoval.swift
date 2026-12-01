import Foundation

/// A removal of the exact contiguous occurrences selected across queue pages.
public struct QueueBlockRemoval: Equatable, Sendable {
    let zone: Zone
    let items: [QueueItem]
    let total: UInt32
    let revision: String
    private let range: ClosedRange<UInt32>
    private let selectedPlaying: UInt32?

    public init(_ selection: QueueSelection) throws {
        guard let zone = selection.zone, let revision = selection.revision,
              let first = selection.items.first, let last = selection.items.last,
              selection.isContiguous, selection.items.count <= QueueMove.maximumCount,
              last.position <= selection.total, selection.items.allSatisfy(QueueMove.hasIdentity) else {
            throw ContractError.invalid("Select one consecutive block of known queue entries before removing it.")
        }
        let range = first.position...last.position
        self.zone = zone; self.revision = revision; items = selection.items; total = selection.total
        self.range = range
        selectedPlaying = selection.playing.flatMap { range.contains($0) ? $0 : nil }
    }

    var title: String { items.count == 1 ? "Remove queue entry" : "Remove \(items.count) queue entries" }
    var explanation: String {
        let titles = items.map { "\($0.position). \($0.title)" }.joined(separator: "\n")
        let effect = selectedPlaying.map { "The current queue entry at position \($0) is included. Playback may advance or stop." }
            ?? "If playback moves into the selection, the review must be repeated."
        return "Remove positions \(range.lowerBound)–\(range.upperBound) from the \(total)-entry queue in \(zone.title) · \(zone.household).\n\n\(titles)\n\n\(effect) The receipt reports whether Undo is available."
    }

    func fields(in target: Zone) throws -> [String: JSONValue] {
        guard zone.sameGroup(as: target) else {
            throw ContractError.invalid("The group for this queue selection changed. Select its entries again.")
        }
        return ["zone": .string(zone.id.address), "position": .integer(Int64(range.lowerBound)),
                "expected_revision": .string(revision), "expected_uris": .array(items.map { .string($0.uri!) })]
    }

    func validate(read: @Sendable (UInt32) async throws -> QueuePage) async throws {
        try await QueuePage.confirmOccurrences(items, read: read) { page in
            guard page.revision.map({ $0.utf8.elementsEqual(revision.utf8) }) == true, page.total == total,
                  page.playing.map({ $0 > 0 && $0 <= total }) != false else {
                throw ContractError.invalid("The selected queue changed. Refresh it and review the removal again.")
            }
            let current = page.playing.flatMap { range.contains($0) ? $0 : nil }
            guard current == selectedPlaying else {
                throw ContractError.invalid("The current entry in the selected block changed. Review the playback impact again.")
            }
        }
    }

    func receipt(_ data: Data, in target: Zone?) throws -> CommandReceipt {
        struct Removed: Decodable {
            let done: String
            let zone: String
            let position: UInt32
            let count: UInt32
            let remaining: UInt32
            let recovered: Bool
            let undoable: Bool
        }
        let result = try DaemonClient.decode(Removed.self, from: data)
        guard target?.sameGroup(as: zone) == true, result.zone.utf8.elementsEqual(zone.coordinatorRoom.utf8),
              !result.done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              result.position == range.lowerBound, result.count == UInt32(items.count),
              result.remaining == total - result.count else { throw ClientError.unreadable }
        let recovery = result.recovered ? " The speaker confirmed the removal on readback." : ""
        let undo = result.undoable ? " Undo is available while the queue and playback still match this edit." : " This removal cannot be undone."
        return CommandReceipt(title: result.done, detail: "\(result.count) removed. \(result.remaining) queue entries remain." + recovery + undo)
    }
}
