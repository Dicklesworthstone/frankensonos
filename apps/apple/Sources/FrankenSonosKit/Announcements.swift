import Foundation

/// An explicit, reviewed announcement across groups of one household. Never
/// omit recipients: the daemon interprets an empty room list as the whole house.
public struct Announcement: Equatable, Sendable {
    public enum Chime: String, CaseIterable, Sendable { case bell, beep, rise }
    public enum Source: Equatable, Sendable {
        case speech(String)
        case chime(Chime)
        case wav(AnnouncementWav)
    }
    public static let maximumRooms = 256
    public static let maximumSpeechScalars = 1_000
    public static let timeout: TimeInterval = 1_200
    public static let admissionTimeout: TimeInterval = 120
    public let source: Source
    public let rooms: [String]
    public let volume: Int
    /// The selected navigation group; it is not an implicit recipient list.
    public let group: Zone
    /// Complete original groups touched by the explicitly selected recipients.
    /// Unselected members matter because temporary grouping/restoration can affect them.
    public let affectedGroups: [Zone]
    /// Per-room physical identity proofs retained by the shared command review.
    /// Display names and group layout alone cannot detect replacement speakers.
    private(set) var audiences: [SonosPlaylistAudience]? = nil

    public init(source: Source, rooms: [String], volume: Int = 35, in group: Zone) throws {
        try self.init(source: source, rooms: rooms, volume: volume, in: group, among: [group])
    }

    public init(source: Source, rooms: [String], volume: Int = 35,
                in group: Zone, among topology: [Zone]) throws {
        _ = try group.validated()
        let available = try Self.householdGroups(in: group, among: topology)
        guard !rooms.isEmpty, rooms.count <= Self.maximumRooms,
              Set(rooms.map { Data($0.utf8) }).count == rooms.count,
              rooms.allSatisfy({ room in
                  available.contains { $0.members.contains { $0.utf8.elementsEqual(room.utf8) } }
              }) else {
            throw ContractError.invalid("Select distinct rooms from the observed household for the announcement.")
        }
        affectedGroups = available.filter { candidate in
            candidate.members.contains { member in rooms.contains { $0.utf8.elementsEqual(member.utf8) } }
        }
        guard (0...100).contains(volume) else {
            throw ContractError.invalid("Announcement volume must be between 0 and 100.")
        }
        switch source {
        case .speech(let raw):
            let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty, text.unicodeScalars.count <= Self.maximumSpeechScalars,
                  !text.unicodeScalars.contains(where: { $0.value == 0 }) else {
                throw ContractError.invalid("Enter speech of 1 to 1000 Unicode characters, without a null character.")
            }
            self.source = .speech(text)
        case .chime, .wav: self.source = source
        }
        self.rooms = rooms; self.volume = volume; self.group = group
    }

    public var title: String {
        switch source {
        case .speech: "Speak an announcement"
        case .chime(let chime): "Play the \(chime.rawValue) chime"
        case .wav: "Play an audio announcement"
        }
    }
    public var explanation: String {
        let clip: String
        switch source {
        case .speech(let text): clip = "Speak exactly:\n\(text)"
        case .chime(let chime): clip = "Chime: \(chime.rawValue)"
        case .wav(let wav): clip = "Upload exactly this WAV:\n\(wav.summary)\nThe reviewed bytes are retained; the file will not be reopened when you confirm."
        }
        let targets = rooms.map { RoomID(household: group.household, room: $0).address }.joined(separator: ", ")
        return "\(clip)\n\nOnly in: \(targets)\nRequested volume: \(volume) (house caps still apply).\n\nThe daemon temporarily interrupts these rooms and may regroup them, then attempts to restore the original music, groups and levels. All \(affectedGroups.count) affected groups are checked before sending, including their unselected members. Those members may also be affected during restoration. Speech is generated on the daemon with its configured voice. This is not undoable. Closing the remote does not recall a sent announcement."
    }

    /// Validate all touched groups, not just the group selected in the sidebar.
    /// The final client read is still not an atomic reservation on the daemon.
    public func validateTopology(_ current: [Zone]) throws {
        let available = try Self.householdGroups(in: group, among: current)
        guard affectedGroups.allSatisfy({ expected in
            available.contains { Self.sameGroup($0, expected) }
        }) else {
            throw ContractError.invalid("An announcement recipient's group changed. Choose the rooms and review again.")
        }
    }

    /// Read each explicit room's physical audience before review and again
    /// before dispatch. The retained revisions also fence the final server race.
    func reviewed(using client: DaemonClient, zones: [Zone]) async throws -> Self {
        try validateTopology(zones)
        var observed: [SonosPlaylistAudience] = []
        for room in rooms {
            try Task.checkCancellation()
            let target = RoomID(household: group.household, room: room).address
            let audience = try await client.get(SonosPlaylistAudience.self, ["rooms", "resolve"], query: [
                URLQueryItem(name: "target", value: target)
            ])
            try Task.checkCancellation()
            _ = try audience.zones(for: group, target: target, in: zones)
            guard audience.rooms.count == 1, let selected = audience.rooms.first,
                  selected.room.utf8.elementsEqual(room.utf8),
                  selected.household.utf8.elementsEqual(group.household.utf8) else {
                throw ContractError.invalid("An announcement target no longer identifies the selected physical room. Choose the rooms and review again.")
            }
            observed.append(audience)
        }
        guard Set(observed.map(\.target)).count == rooms.count else {
            throw ContractError.invalid("The announcement's room addresses are ambiguous. Choose distinct rooms and review again.")
        }
        var current = self
        current.audiences = observed
        if audiences != nil, !sameAudience(as: current) {
            throw ContractError.invalid("An announcement recipient's physical speakers changed. Choose the rooms and review again.")
        }
        return current
    }

    func sameAudience(as other: Self) -> Bool {
        guard let audiences, let current = other.audiences,
              audiences.count == rooms.count, current.count == audiences.count else { return false }
        return zip(audiences, current).allSatisfy { $0.matches($1) }
    }

    /// CommandReviewSession reads all these groups before review and again
    /// before confirmation. An unrelated household is never made a dependency.
    func affectedZones(in current: [Zone]) -> [Zone] {
        current.filter { candidate in
            Self.sameGroup(candidate, group) || affectedGroups.contains { Self.sameGroup(candidate, $0) }
        }
    }

    static func householdGroups(in group: Zone, among topology: [Zone]) throws -> [Zone] {
        let topology = try Zone.validate(topology)
        guard topology.contains(where: { Self.sameGroup($0, group) }) else {
            throw ContractError.invalid("The announcement's selected group is missing or changed. Refresh the house.")
        }
        return topology.filter { $0.household.utf8.elementsEqual(group.household.utf8) }
    }

    // Swift String equality folds canonically equivalent Unicode. A reviewed
    // network identity keeps its bytes; only member ordering/clock state may vary.
    static func sameGroup(_ left: Zone, _ right: Zone) -> Bool {
        left.household.utf8.elementsEqual(right.household.utf8) &&
        left.coordinatorRoom.utf8.elementsEqual(right.coordinatorRoom.utf8) &&
        Set(left.members.map { Data($0.utf8) }) == Set(right.members.map { Data($0.utf8) })
    }

    static func sameLayout(_ left: [Zone], _ right: [Zone]) -> Bool {
        left.count == right.count && left.allSatisfy { group in right.contains { sameGroup(group, $0) } }
    }

    /// Reused by NativeCommand's payload validation, including before review.
    func fields(in current: Zone) throws -> [String: JSONValue] {
        _ = try current.validated()
        guard Self.sameGroup(current, group) else {
            throw ContractError.invalid("The announcement's group changed. Select its rooms and review again.")
        }
        // Use the retained names and household, not a later UI selection.
        var body: [String: JSONValue] = [
            "rooms": .array(rooms.map { .string(RoomID(household: group.household, room: $0).address) }),
            "volume": .integer(Int64(volume)),
        ]
        if let audiences {
            body["expected_revisions"] = .object(Dictionary(uniqueKeysWithValues:
                audiences.map { ($0.target, .string($0.revision)) }))
        }
        switch source {
        case .speech(let text): body["text"] = .string(text)
        case .chime(let chime): body["chime"] = .string(chime.rawValue)
        case .wav(let wav): body["wav_base64"] = .string(wav.base64)
        }
        return body
    }
}

/// The public /announce reply is not an Outcome. It separately reports clip
/// completion, policy-limited levels, and failures to restore the original music.
public struct AnnouncementReport: Decodable, Equatable, Sendable {
    public let done: String
    public let clean: Bool
    public let households: [Household]
    public struct Household: Decodable, Equatable, Sendable {
        public enum Ending: String, Decodable, Sendable { case finished, deadline, neverStarted = "never_started", failed, cancelled }
        public let lead: String
        public let rooms: [String]
        public let levels: [Level]
        public let outcome: Ending
        public let error: String?
        public let notRestored: [String]?
    }
    public struct Level: Decodable, Equatable, Sendable {
        public let room: String
        public let volume: Int
    }

    public func validated(for announcement: Announcement) throws -> Self {
        func text(_ value: String) -> Bool {
            !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }
        func identities(_ names: [String]) -> Set<Data> { Set(names.map { Data($0.utf8) }) }
        let expected = identities(announcement.rooms)
        // This native command deliberately addresses only one household.
        guard text(done), households.count == 1, let household = households.first,
              text(household.lead), household.rooms.count == announcement.rooms.count,
              identities(household.rooms) == expected,
              household.levels.count <= announcement.rooms.count,
              identities(household.levels.map(\.room)).count == household.levels.count,
              household.levels.allSatisfy({ expected.contains(Data($0.room.utf8)) && (0...100).contains($0.volume) }),
              (household.notRestored ?? []).allSatisfy(text),
              household.error.map(text) ?? true,
              (household.outcome == .failed) == (household.error != nil) else {
            throw ContractError.invalid("The announcement reply did not confirm the reviewed rooms and outcome.")
        }
        if clean {
            guard household.outcome == .finished, (household.notRestored ?? []).isEmpty,
                  household.levels.count == announcement.rooms.count else {
                throw ContractError.invalid("The announcement reply contradicts its completion or restoration status.")
            }
        }
        return self
    }

    public var detail: String {
        var lines = [done]
        for household in households {
            let ending: String
            switch household.outcome {
            case .finished: ending = "Clip finished"
            case .deadline: ending = "Clip stopped at its deadline"
            case .neverStarted: ending = "Clip never started; the speakers could not fetch it"
            case .failed: ending = "Announcement failed"
            case .cancelled: ending = "Cancellation finished"
            }
            lines.append("\(household.rooms.joined(separator: ", ")): \(ending)")
            lines += household.levels.map { "\($0.room): announcement volume \($0.volume) after house policy" }
            if let error = household.error { lines.append("Failed: \(error)") }
            lines += (household.notRestored ?? []).map { "Not restored: \($0)" }
        }
        if !clean { lines.append("Check the affected rooms before another command. The announcement was not repeated.") }
        return lines.joined(separator: "\n")
    }
}
