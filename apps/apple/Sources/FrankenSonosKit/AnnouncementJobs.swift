import Foundation

/// A retained daemon observation. Admission, cancellation requests, and completed
/// restoration are separate states; none is inferred from a network failure.
public struct AnnouncementJob: Decodable, Equatable, Sendable, Identifiable {
    public enum Phase: String, Decodable, Sendable {
        case queued, preparing, playing, restoring, completed, cancelled, failed
        public var terminal: Bool { self == .completed || self == .cancelled || self == .failed }
    }
    public struct Progress: Decodable, Equatable, Sendable {
        public let household: String?
        public let lead: String
        public let rooms: [String]
        public let phase: String
    }
    public let id: String
    public let done: String
    public let kind: String
    public let rooms: [String]
    public let phase: Phase
    public let createdAt: Int64
    public let finishedAt: Int64?
    public let cancelRequested: Bool
    public let canCancel: Bool
    public let recovery: Bool?
    public let canAbandonRecovery: Bool?
    public let progress: [Progress]
    public let result: AnnouncementReport?
    public let error: APIProblem?

    public var isRecovery: Bool { recovery == true }
    public var canAbandon: Bool { canAbandonRecovery == true }
    public var stateLabel: String {
        if cancelRequested && !phase.terminal { return "Cancellation requested · restoration pending" }
        if isRecovery && !phase.terminal { return "Interrupted announcement · recovery pending" }
        switch phase {
        case .queued: return "Accepted · waiting to start"
        case .preparing: return "Preparing announcement"
        case .playing: return "Playing announcement"
        case .restoring: return "Restoring previous music"
        case .completed: return "Completed and restored"
        case .cancelled: return "Cancellation finished"
        case .failed: return "Needs attention"
        }
    }
    public var detail: String {
        var lines = [done]
        if let result { lines.append(result.detail) }
        if let error { lines.append(error.localizedDescription) }
        if !phase.terminal {
            lines.append(cancelRequested
                ? "Cancellation has been requested. Wait for the final playback and restoration receipt."
                : "Delivery and restoration continue in the daemon, even when this screen closes.")
        }
        return lines.joined(separator: "\n")
    }

    static func validateID(_ id: String) throws {
        guard id.utf8.count == 32, id.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
            throw ContractError.invalid("Use the exact announcement ID returned by the daemon.")
        }
    }

    public func validated() throws -> Self {
        try Self.validateID(id)
        guard announcementText(done), ["speech", "chime", "wav"].contains(kind),
              !rooms.isEmpty, rooms.count <= 512, rooms.allSatisfy({ announcementText($0, limit: 4096) }),
              Set(rooms.map { Data($0.utf8) }).count == rooms.count,
              phase.terminal == (finishedAt != nil), progress.count <= 512,
              !canCancel || (!phase.terminal && !isRecovery && !cancelRequested),
              !canAbandon || (isRecovery && phase == .restoring),
              !isRecovery || !cancelRequested else { throw ClientError.unreadable }
        for row in progress {
            guard row.household.map({ announcementText($0, limit: 4096) }) ?? true,
                  announcementText(row.lead, limit: 4096),
                  !row.rooms.isEmpty, row.rooms.count <= 512,
                  row.rooms.allSatisfy({ announcementText($0, limit: 4096) }),
                  Set(row.rooms.map { Data($0.utf8) }).count == row.rooms.count,
                  ["queued", "preparing", "playing", "restoring", "complete"].contains(row.phase) else {
                throw ClientError.unreadable
            }
        }
        if let result { _ = try result.validatedJobReport() }
        if let error {
            guard announcementText(error.code, limit: 128), announcementText(error.detail),
                  error.hint.map({ announcementText($0) }) ?? true else { throw ClientError.unreadable }
        }
        if phase == .completed {
            guard result?.clean == true, error == nil else { throw ClientError.unreadable }
        }
        if phase == .cancelled {
            guard let result, !result.households.isEmpty, error == nil,
                  result.households.allSatisfy({
                      ($0.outcome == .finished || $0.outcome == .cancelled) &&
                      $0.error == nil && ($0.notRestored ?? []).isEmpty
                  }), result.households.contains(where: { $0.outcome == .cancelled }) else {
                throw ClientError.unreadable
            }
        }
        return self
    }

    /// Job identity survives grouping changes and daemon recovery. Room names
    /// are compared byte-for-byte, including their original household suffix.
    func sameIdentity(as other: Self) -> Bool {
        id == other.id && kind == other.kind && createdAt == other.createdAt &&
        Set(rooms.map { Data($0.utf8) }) == Set(other.rooms.map { Data($0.utf8) })
    }

    func admitted(for announcement: Announcement) throws -> Self {
        _ = try validated()
        let expected = announcement.rooms.map { RoomID(household: announcement.group.household, room: $0).address }
        guard kind == announcement.jobKind, !isRecovery,
              Set(rooms.map { Data($0.utf8) }) == Set(expected.map { Data($0.utf8) }) else {
            throw ClientError.unreadable
        }
        return self
    }
}

func announcementText(_ value: String, limit: Int = 262_144) -> Bool {
    !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
    value.utf8.count <= limit && !value.unicodeScalars.contains(where: { $0.value == 0 })
}

extension Announcement {
    var jobKind: String {
        switch source { case .speech: "speech"; case .chime: "chime"; case .wav: "wav" }
    }
    var jobRooms: [String] { rooms.map { RoomID(household: group.household, room: $0).address } }
}

extension AnnouncementReport {
    /// Recovery can expose completed household receipts while other households
    /// are still pending, so an incomplete report may legitimately be empty.
    func validatedJobReport() throws -> Self {
        guard announcementText(done), households.count <= 512 else { throw ClientError.unreadable }
        for household in households {
            guard announcementText(household.lead), !household.rooms.isEmpty, household.rooms.count <= 512,
                  household.rooms.allSatisfy({ announcementText($0, limit: 4096) }),
                  Set(household.rooms.map { Data($0.utf8) }).count == household.rooms.count,
                  household.levels.count <= household.rooms.count,
                  Set(household.levels.map { Data($0.room.utf8) }).count == household.levels.count,
                  household.levels.allSatisfy({ level in
                      (0...100).contains(level.volume) &&
                      household.rooms.contains { $0.utf8.elementsEqual(level.room.utf8) }
                  }), (household.notRestored ?? []).count <= 4096,
                  (household.notRestored ?? []).allSatisfy({ announcementText($0) }),
                  household.error.map({ announcementText($0) }) ?? true,
                  (household.outcome == .failed) == (household.error != nil) else {
                throw ClientError.unreadable
            }
        }
        if clean {
            guard !households.isEmpty, households.allSatisfy({
                $0.outcome == .finished && ($0.notRestored ?? []).isEmpty && $0.levels.count == $0.rooms.count
            }) else { throw ClientError.unreadable }
        }
        return self
    }
}

public enum AnnouncementJobOperation: String, Sendable {
    case cancel, abandon
    public var title: String { self == .cancel ? "Cancel announcement" : "Keep current playback and stop recovery" }
    public var explanation: String {
        self == .cancel
            ? "Requests cancellation of this exact announcement. Waiting clips are withdrawn; an active clip stops only while the daemon still owns it. Restoration continues and must finish before cancellation is complete."
            : "Retires this interrupted announcement's remaining unclaimed recovery. No speaker command is sent. Previous music, grouping, position and levels will not be restored by this recovery. Inspect these rooms and confirm only if you want to manage their current state yourself."
    }
    func validate(_ job: AnnouncementJob) throws {
        _ = try job.validated()
        guard self == .cancel ? job.canCancel : job.canAbandon else {
            throw ContractError.invalid(self == .cancel
                ? "This announcement can no longer be cancelled. Read its current status."
                : "This recovery can no longer be abandoned. Read its current restoration receipt.")
        }
    }
}

public struct AnnouncementJobReview: Identifiable, Sendable {
    public let id: UUID
    public let job: AnnouncementJob
    public let operation: AnnouncementJobOperation
    public let observedAt: Date
}

extension DaemonClient {
    public func announcements() async throws -> [AnnouncementJob] {
        let rows = try await get([AnnouncementJob].self, ["announcements"])
        guard rows.count <= 64, Set(rows.map(\.id)).count == rows.count else { throw ClientError.unreadable }
        return try rows.map { try $0.validated() }
    }
    public func announcement(_ id: String) async throws -> AnnouncementJob {
        try AnnouncementJob.validateID(id)
        let job = try await get(AnnouncementJob.self, ["announcements", id]).validated()
        guard job.id == id else { throw ClientError.unreadable }
        return job
    }
}
