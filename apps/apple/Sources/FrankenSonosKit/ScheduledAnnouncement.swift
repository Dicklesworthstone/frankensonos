import Foundation

/// A future reminder uses explicit named rooms, independently of the current
/// playback selection. The daemon resolves their groups when each run starts.
public struct ScheduledAnnouncement: Equatable, Sendable {
    public enum Source: Equatable, Sendable {
        case speech(String, voice: String? = nil)
        case chime(Announcement.Chime)
    }

    public let rooms: [RoomID]
    public let recipe: SavedAnnouncement

    public init(source: Source, rooms: [RoomID], volume: Int? = nil) throws {
        guard !rooms.isEmpty, rooms.count <= Announcement.maximumRooms,
              Set(rooms).count == rooms.count,
              Set(rooms.map(\.address)).count == rooms.count,
              rooms.allSatisfy({ !$0.household.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
                  !$0.room.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) else {
            throw ContractError.invalid("Choose 1 to 256 distinct rooms and households for the reminder.")
        }
        self.rooms = rooms
        let addresses = rooms.map(\.address)
        switch source {
        case .speech(let raw, let rawVoice):
            let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.unicodeScalars.contains(where: { $0.value == 0 }) else {
                throw ContractError.invalid("The reminder message cannot contain a null character.")
            }
            let voice = rawVoice?.trimmingCharacters(in: .whitespacesAndNewlines)
            recipe = try SavedAnnouncement(text: text, voice: voice, rooms: addresses, volume: volume).validated()
        case .chime(let chime):
            recipe = try SavedAnnouncement(chime: chime.rawValue, rooms: addresses, volume: volume).validated()
        }
    }

    public var description: String {
        [recipe.summary, recipe.targetLabel,
         "Each run temporarily interrupts the selected rooms, then attempts to restore their music, groups and levels."]
            .joined(separator: "\n")
    }

    /// Creating a future routine checks named recipients, not today's group
    /// layout. A regroup may be harmless; a missing named room is not replaced
    /// by a room with the same name in a different household.
    public func validateTargets(_ zones: [Zone]) throws {
        let current = try Zone.validate(zones).flatMap { Array($0.rooms) }
        guard rooms.allSatisfy({ expected in
            current.contains { $0.household.utf8.elementsEqual(expected.household.utf8) &&
                $0.room.utf8.elementsEqual(expected.room.utf8) }
        }) else {
            throw ContractError.invalid("A reminder room is no longer in its household. Refresh rooms and review the recipients again.")
        }
    }
}

/// Local draft only. Recipients are never preselected or borrowed from the
/// playback sidebar, and refreshes retain the message and exact room choices.
public struct ScheduledAnnouncementForm: Equatable, Sendable {
    public enum Kind: String, CaseIterable, Sendable { case speech, chime }
    public var kind: Kind = .speech
    public var speech = ""
    public var voice = ""
    public var chime: Announcement.Chime = .bell
    public var selectedRooms: Set<RoomID> = []
    public var useDefaultVolume = true
    public var volume = 35

    public init() {}

    public func draft(zones: [Zone]) throws -> ScheduledAnnouncement {
        let source: ScheduledAnnouncement.Source
        switch kind {
        case .speech:
            let name = voice.trimmingCharacters(in: .whitespacesAndNewlines)
            source = .speech(speech, voice: name.isEmpty ? nil : name)
        case .chime: source = .chime(chime)
        }
        let announcement = try ScheduledAnnouncement(
            source: source,
            rooms: selectedRooms.sorted { $0.address < $1.address },
            volume: useDefaultVolume ? nil : volume
        )
        try announcement.validateTargets(zones)
        return announcement
    }
}
