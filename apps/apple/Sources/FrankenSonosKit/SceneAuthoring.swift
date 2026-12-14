import Foundation

/// Scene names use the daemon's ASCII-only case equivalence. Unicode case
/// folding would accidentally replace a distinct stored name.
public enum SceneName {
    public static func key(_ value: String) -> [UInt8] {
        // String equality also folds Unicode normalization forms, whereas the
        // daemon compares UTF-8 after changing only ASCII A...Z.
        value.utf8.map { (65...90).contains($0) ? $0 + 32 : $0 }
    }

    public static func validated(_ value: String) throws -> String {
        let name = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard (1...64).contains(name.unicodeScalars.count) else {
            throw ContractError.invalid("Give the scene a name from 1 to 64 characters.")
        }
        return name
    }
}

public enum SceneSourceKind: String, CaseIterable, Hashable, Sendable {
    case keep, favorite, uri, dj
    case saved
    case nativeTracks = "sonos_playlist_tracks"
    case lineIn = "line_in"
    case tvInput = "tv_input"
}
public enum ScenePlayback: String, CaseIterable, Sendable { case unchanged, playing, paused }

public struct SceneGroupDraft: Equatable, Sendable, Identifiable {
    public var id = UUID()
    public var coordinator: RoomID?
    public var members: Set<RoomID> = []
    public var source: SceneSourceKind = .keep
    public var value = ""
    public var playback: ScenePlayback = .unchanged
    /// Retained browse evidence, never metadata supplied to a renderer.
    public var nativeSelection: SonosPlaylistTracksSelection?
    public var lineInSelection: Scene.LineInReference?
    public internal(set) var savedGroup: Scene.Group?
    public internal(set) var savedCoordinator: RoomID?
    public init() {}
}

/// Authored settings and revision-bound edits share one composer. Retained
/// sources are copied on the daemon, never reconstructed from a public DTO.
public struct SceneDraft: Equatable, Sendable {
    public var name = ""
    public var groups: [SceneGroupDraft] = []
    public var volumes: [RoomID: Int] = [:]
    public var mutes: [RoomID: Bool] = [:]
    var editing: SceneEditingContext?
    public var editingScene: Scene? { editing?.original }
    public init() {}

    public func definition(zones: [Zone]) throws -> SceneDefinition {
        _ = try SceneName.validated(name)
        if let original = editing?.original,
           !name.utf8.elementsEqual(original.name.utf8) {
            throw ContractError.invalid("A saved-scene edit keeps its original name so routines keep using it. Create a new scene for another name.")
        }
        var selections: [Int: SonosPlaylistTracksSelection] = [:]
        var retained: [Int: Scene.Group] = [:]
        let groups = try groups.enumerated().map { index, group -> Scene.Group in
            guard let coordinator = group.coordinator else {
                throw ContractError.invalid("Choose the room that leads each scene group.")
            }
            guard group.source == .keep || group.source == .tvInput || group.source == .saved || group.playback != .unchanged else {
                throw ContractError.invalid("Choose Play or Pause for every new music source.")
            }
            let value = group.value.trimmingCharacters(in: .whitespacesAndNewlines)
            let source: Scene.Source
            if group.source == .saved {
                guard let editing, let saved = group.savedGroup,
                      editing.original.groups.contains(saved),
                      coordinator == editing.room(saved.coordinator),
                      coordinator == group.savedCoordinator else {
                    throw ContractError.invalid("A retained source must stay on its original scene room. Choose a new source to move the group’s music.")
                }
                source = saved.source
                retained[index] = saved
            } else if group.source == .nativeTracks {
                guard let selection = group.nativeSelection else {
                    throw ContractError.invalid("Choose native tracks from a saved playlist before creating this scene.")
                }
                source = try selection.sceneSource()
                selections[index] = selection
            } else if group.source == .lineIn {
                guard let input = group.lineInSelection, input.player == value else {
                    throw ContractError.invalid("Choose a physical input from the leading room’s household.")
                }
                source = .init(kind: "line_in", name: input.player, uri: nil, mood: nil, lineIn: input)
            } else {
                source = Scene.Source(kind: group.source.rawValue,
                    name: group.source == .favorite ? value : nil,
                    uri: group.source == .uri ? value : nil,
                    mood: group.source == .dj && !value.isEmpty ? value : nil)
            }
            let old = group.savedGroup
            let leader = editing?.reference(for: coordinator, retaining: old?.coordinator) ?? coordinator.address
            var members: [String] = [], used = Set<RoomID>()
            if let editing, let old {
                for reference in old.members {
                    if let room = editing.room(reference), group.members.contains(room) {
                        members.append(editing.reference(for: room, retaining: reference)); used.insert(room)
                    }
                }
            }
            members += group.members.subtracting(used).map(\.address).sorted()
            let playing = group.playback == .unchanged ? retained[index]?.playing : group.playback == .playing
            return Scene.Group(coordinator: leader, members: members, source: source,
                playing: playing)
        }
        let volumes = try editing.map { try $0.settings(self.volumes, preserving: $0.original.volumes) }
            ?? Dictionary(uniqueKeysWithValues: self.volumes.map { ($0.key.address, $0.value) })
        let mutes = try editing.map { try $0.settings(self.mutes, preserving: $0.original.mutes) }
            ?? Dictionary(uniqueKeysWithValues: self.mutes.map { ($0.key.address, $0.value) })
        var definition = SceneDefinition(groups: groups, volumes: volumes, mutes: mutes,
            nativeSelections: selections, retainedSources: retained)
        definition.editing = editing
        return try definition.validated(zones: zones)
    }
}

/// The PUT body, without DTO-only name/saved fields. Empty bodies mean capture
/// to the daemon, so an empty custom definition is rejected before any I/O.
public struct SceneDefinition: Codable, Equatable, Sendable {
    public let groups: [Scene.Group]
    public let volumes: [String: Int]
    public let mutes: [String: Bool]
    /// Admission evidence is local to the reviewed request and is never decoded
    /// from a saved scene or sent as caller-authored playback metadata.
    var nativeSelections: [Int: SonosPlaylistTracksSelection] = [:]
    var retainedSources: [Int: Scene.Group] = [:]
    var editing: SceneEditingContext?
    enum CodingKeys: String, CodingKey { case groups, volumes, mutes }

    public init(groups: [Scene.Group] = [], volumes: [String: Int] = [:], mutes: [String: Bool] = [:],
                nativeSelections: [Int: SonosPlaylistTracksSelection] = [:],
                retainedSources: [Int: Scene.Group] = [:]) {
        self.groups = groups; self.volumes = volumes; self.mutes = mutes
        self.nativeSelections = nativeSelections
        self.retainedSources = retainedSources
    }

    public func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(requestGroups(), forKey: .groups)
        try fields.encode(volumes, forKey: .volumes)
        try fields.encode(mutes, forKey: .mutes)
    }

    func validated(zones: [Zone]) throws -> Self {
        guard !groups.isEmpty || !volumes.isEmpty || !mutes.isEmpty else {
            throw ContractError.invalid("Add at least one group, room level or mute setting. An empty custom scene cannot be saved.")
        }
        _ = try Zone.validate(zones)
        let inventory = zones.flatMap { $0.rooms }
        guard Set(inventory.map(\.address)).count == inventory.count else {
            throw ContractError.invalid("Some qualified room addresses are ambiguous. Refresh the house before authoring a scene.")
        }
        let rooms = Dictionary(uniqueKeysWithValues: inventory.map { ($0.address, $0) })
        guard !rooms.isEmpty else { throw ContractError.invalid("Connect to the house before saving a scene.") }
        func room(_ address: String) throws -> RoomID {
            guard let room = editing?.room(address) ?? rooms[address], inventory.contains(room) else {
                throw ContractError.invalid("A scene room is no longer available: \(address). Choose its current room and household.")
            }
            return room
        }
        var used = Set<RoomID>()
        guard nativeSelections.keys.allSatisfy({ groups.indices.contains($0) && groups[$0].source.kind == "sonos_playlist_tracks" }) else {
            throw ContractError.invalid("The selected native scene sources no longer match this definition.")
        }
        guard retainedSources.keys.allSatisfy({ groups.indices.contains($0) && nativeSelections[$0] == nil }),
              retainedSources.isEmpty || editing != nil,
              Set(retainedSources.values.map { Data($0.coordinator.utf8) }).count == retainedSources.count else {
            throw ContractError.invalid("The retained sources no longer belong to the original saved-scene edit.")
        }
        let checked = try groups.enumerated().map { index, group -> Scene.Group in
            let retained = retainedSources[index]
            guard retained != nil || (group.source.kind != "queue" && group.source.kind != "queue_backup" && group.source.queue == nil) else {
                throw ContractError.invalid("Capture the current house to save a queue position or backup. Captured queues cannot be authored.")
            }
            guard retained != nil || (group.source.kind != "sonos_playlist" &&
                  (group.source.kind == "sonos_playlist_tracks" || group.source.playlist == nil)) else {
                throw ContractError.invalid("Use the web remote or CLI to author a saved Sonos playlist source. Pinned playlist references cannot be copied into a custom native definition.")
            }
            guard retained != nil || (group.source.kind != "tracks" &&
                  (group.source.kind == "sonos_playlist_tracks" || group.source.tracks == nil)) else {
                throw ContractError.invalid("Use the web remote or CLI to author an ordered track scene. The native custom composer cannot copy or edit its saved selection.")
            }
            guard group.source.kind == "dj" || group.source.direction == nil else {
                throw ContractError.invalid("A saved DJ direction belongs only to a DJ source.")
            }
            guard group.source.kind == "line_in" || group.source.lineIn == nil else {
                throw ContractError.invalid("A physical input belongs only to a line-in source.")
            }
            let coordinator = try room(group.coordinator)
            for address in [group.coordinator] + group.members {
                let member = try room(address)
                guard member.household == coordinator.household else {
                    throw ContractError.invalid("Rooms in different households cannot share a scene group.")
                }
                guard used.insert(member).inserted else {
                    throw ContractError.invalid("Each room can belong to only one scene group: \(address).")
                }
            }
            let source: Scene.Source
            if let retained {
                guard let editing, editing.original.groups.contains(retained),
                      coordinator == editing.room(retained.coordinator),
                      try group.source.sameSavedSource(as: retained.source),
                      group.source.kind != "tv_input" || group.playing == nil else {
                    throw ContractError.invalid("The retained source changed or moved away from its original room. Open the saved-scene edit again.")
                }
                return .init(coordinator: group.coordinator, members: group.members,
                             source: group.source, playing: group.playing)
            }
            switch group.source.kind {
            case "sonos_playlist_tracks":
                guard let selection = nativeSelections[index],
                      PlaylistContentsRequest.exact(selection.zone.household, coordinator.household),
                      zones.contains(where: { selection.zone.sameGroup(as: $0) }),
                      try selection.sceneSource() == group.source else {
                    throw ContractError.invalid("Choose the native selection again from its original household. Its saved display cannot be copied into an authored scene.")
                }
                source = group.source
            case "line_in":
                try group.source.validateLineIn()
                guard let input = group.source.lineIn, input.household.utf8.elementsEqual(coordinator.household.utf8) else {
                    throw ContractError.invalid("A line-in scene must retain the input’s original household. Choose an input there.")
                }
                source = group.source
            case "tv_input":
                guard group.playing != false, group.source.name == nil, group.source.uri == nil, group.source.mood == nil else {
                    throw ContractError.invalid("A TV scene selects the leading room’s input. Playback follows the television.")
                }
                return .init(coordinator: group.coordinator, members: group.members, source: group.source, playing: nil)
            case "keep": source = .init(kind: "keep", name: nil, uri: nil, mood: nil)
            case "favorite":
                let name = (group.source.name ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                guard !name.isEmpty, name.utf8.count <= 4_096 else {
                    throw ContractError.invalid("Choose a playable favorite for each favorite source.")
                }
                source = .init(kind: "favorite", name: name, uri: nil, mood: nil)
            case "uri": source = .init(kind: "uri", name: nil, uri: try Self.sourceURI(group.source.uri ?? ""), mood: nil)
            case "dj":
                let mood = (group.source.mood ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                guard mood.utf8.count <= 128 else { throw ContractError.invalid("Choose a shorter DJ mood name.") }
                let name = mood.isEmpty ? nil : mood
                let direction = try group.source.direction?.validated(mood: name)
                source = .init(kind: "dj", name: nil, uri: nil, mood: name, direction: direction)
            default: throw ContractError.invalid("Choose a supported scene music source.")
            }
            return .init(coordinator: group.coordinator, members: group.members, source: source,
                         playing: group.playing ?? (source.kind == "keep" ? nil : true))
        }
        for (address, value) in volumes {
            _ = try room(address)
            guard (0...100).contains(value) else { throw ContractError.invalid("Room levels must be from 0 to 100.") }
        }
        for address in mutes.keys { _ = try room(address) }
        var definition = Self(groups: checked, volumes: volumes, mutes: mutes,
                              nativeSelections: nativeSelections, retainedSources: retainedSources)
        definition.editing = editing
        _ = try definition.scene(named: "Draft").validated()
        return definition
    }

    func scene(named name: String, saved: Int64 = 0) -> Scene {
        Scene(name: name, saved: saved, groups: groups, volumes: volumes, mutes: mutes)
    }

    var roomAddresses: Set<String> {
        Set(groups.flatMap { [$0.coordinator] + $0.members } + Array(volumes.keys) + Array(mutes.keys))
    }

    /// Matches the daemon's normalization without following a pasted URL.
    static func sourceURI(_ raw: String) throws -> String {
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty, value.utf8.count <= 2_048,
              !value.unicodeScalars.contains(where: { CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0) }),
              let colon = value.firstIndex(of: ":") else {
            throw ContractError.invalid("Paste one complete music URI or Spotify link, without spaces.")
        }
        let scheme = String(value[..<colon]), rest = String(value[value.index(after: colon)...])
        guard let first = scheme.utf8.first, (65...90).contains(first) || (97...122).contains(first), !rest.isEmpty,
              scheme.utf8.allSatisfy({ (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0) || [43, 45, 46].contains($0) }) else {
            throw ContractError.invalid("Paste a complete music URI including its scheme.")
        }
        func lowerASCII(_ value: String) -> String { String(decoding: SceneName.key(value), as: UTF8.self) }
        func spotify(_ kind: String, _ id: String) throws -> String {
            let kind = lowerASCII(kind)
            guard SpotifyCatalogKind(rawValue: kind) != nil, id.utf8.count == 22,
                  id.utf8.allSatisfy({ (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0) }) else {
                throw ContractError.invalid("Choose a Spotify track, album, artist, playlist, show or episode with its complete 22-character ID.")
            }
            return "spotify:\(kind):\(id)"
        }
        if lowerASCII(scheme) == "spotify" {
            let parts = rest.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
            if parts.count == 2 { return try spotify(parts[0], parts[1]) }
            if parts.count == 4, lowerASCII(parts[0]) == "user", lowerASCII(parts[2]) == "playlist" {
                return try spotify("playlist", parts[3])
            }
            throw ContractError.invalid("Paste a complete Spotify track, album, artist, playlist, show or episode link.")
        }
        if ["http", "https"].contains(lowerASCII(scheme)), rest.hasPrefix("//") {
            let pieces = String(rest.dropFirst(2)).split(separator: "/", maxSplits: 1, omittingEmptySubsequences: false)
            let host = lowerASCII(pieces.first.map(String.init) ?? "")
            if host == "spotify.link" || host.hasSuffix(".spotify.link") {
                throw ContractError.invalid("Open the Spotify short link, then paste the full open.spotify.com address.")
            }
            if ["open.spotify.com", "play.spotify.com"].contains(host) {
                let path = pieces.count == 2 ? String(pieces[1]) : ""
                var parts = path.prefix { $0 != "?" && $0 != "#" }.split(separator: "/").map(String.init)
                if parts.first?.hasPrefix("intl-") == true { parts.removeFirst() }
                if parts.first == "embed" { parts.removeFirst() }
                if parts.count == 2 { return try spotify(parts[0], parts[1]) }
                if parts.count == 4, parts[0] == "user", parts[2] == "playlist" { return try spotify("playlist", parts[3]) }
                throw ContractError.invalid("Paste a full Spotify track, album, artist, playlist, show or episode link.")
            }
        }
        return value
    }
}

public enum SceneMutation: Equatable, Sendable {
    case capture(name: String, replacing: Scene?)
    case save(name: String, definition: SceneDefinition, replacing: Scene?)
    case delete(Scene)

    public var name: String {
        switch self {
        case .capture(let name, _), .save(let name, _, _): name.trimmingCharacters(in: .whitespacesAndNewlines)
        case .delete(let scene): scene.name
        }
    }
    public var previous: Scene? {
        switch self { case .capture(_, let previous), .save(_, _, let previous): previous; case .delete(let scene): scene }
    }
    public var title: String {
        switch self {
        case .capture: previous == nil ? "Capture \(name)" : "Replace \(name) with this house"
        case .save: previous == nil ? "Save \(name)" : "Replace \(name) with this definition"
        case .delete: "Delete \(name)"
        }
    }
    public var isCapture: Bool { if case .capture = self { true } else { false } }
    public var isDelete: Bool { if case .delete = self { true } else { false } }
}

public struct SceneMutationReview: Identifiable, Sendable {
    public let id = UUID()
    public let command: SceneMutation
    public let observedAt = Date()
    public var name: String { command.name }
    public var previous: Scene? { command.previous }
    public var preview: Scene? { observation.preview }
    public var groups: [Zone] { observation.groups }
    let observation: SceneMutationObservation
}

public struct SceneMutationReceipt: Sendable {
    public let saved: Scene?
    public let deleted: String?
    public let title: String
    public let detail: String
}

public struct RemoteSceneMutationResult: Identifiable, Sendable {
    public let id = UUID()
    public let command: SceneMutation
    public let receipt: SceneMutationReceipt?
    public let title: String
    public let detail: String
    public let kind: RemoteResult.Kind
}

public struct SceneSourceChoices: Sendable {
    public let groupID: UUID
    public let coordinator: RoomID
    public let source: SceneSourceKind
    public let favorites: [Favorite]
    public let moods: [MoodCatalog.Mood]
    public let lineIn: LineInCatalog?

    public init(groupID: UUID, coordinator: RoomID, source: SceneSourceKind, favorites: [Favorite],
                moods: [MoodCatalog.Mood], lineIn: LineInCatalog? = nil) {
        self.groupID = groupID; self.coordinator = coordinator; self.source = source
        self.favorites = favorites; self.moods = moods; self.lineIn = lineIn
    }

    public var usableFavorites: [Favorite] {
        let counts = Dictionary(favorites.map { (SceneName.key($0.title), 1) }, uniquingKeysWith: +)
        return favorites.filter { $0.playable && counts[SceneName.key($0.title)] == 1 }
    }

    public func matches(_ group: SceneGroupDraft) -> Bool {
        group.id == groupID && group.coordinator == coordinator && group.source == source
    }
}

struct SceneMutationObservation: Sendable {
    let expectedRevision: String
    let groups: [Zone]
    let definition: SceneDefinition?
    let preview: Scene?
    let favorites: [String: Favorite]
    let moods: [String: MoodCatalog.Mood]
    let editingRooms: [String: SonosPlaylistAudience]

    static func read(_ command: SceneMutation, client: DaemonClient) async throws -> Self {
        let name = try SceneName.validated(command.name)
        let expectedRevision = try command.previous.map { try revisionForChange($0) } ?? "absent"
        if let previous = command.previous {
            _ = try previous.validated()
            guard SceneName.key(previous.name) == SceneName.key(name) else {
                throw ContractError.invalid("The replacement name no longer refers to the reviewed scene.")
            }
        }
        if case .save(_, let definition, _) = command,
           definition.groups.isEmpty && definition.volumes.isEmpty && definition.mutes.isEmpty {
            throw ContractError.invalid("Add at least one group, room level or mute setting before saving a custom scene.")
        }
        if case .save(_, let definition, _) = command, let editing = definition.editing {
            guard editing.original == command.previous,
                  editing.original.name.utf8.elementsEqual(name.utf8),
                  try revisionForChange(editing.original).utf8.elementsEqual(expectedRevision.utf8) else {
                throw ContractError.invalid("This edit belongs to a different saved scene or revision. Open the saved scene again.")
            }
        }
        let matches = try await client.scenes().filter { SceneName.key($0.name) == SceneName.key(name) }
        let currentRevision = try matches.first.map { try revisionForChange($0) } ?? "absent"
        guard matches.count <= 1, matches.first == command.previous,
              currentRevision.utf8.elementsEqual(expectedRevision.utf8) else {
            throw ContractError.invalid("A scene with this name was added, changed or removed. Refresh scenes and review the replacement again.")
        }
        if let previous = command.previous {
            let current = try await client.scene(named: previous.name)
            guard current == previous,
                  try revisionForChange(current).utf8.elementsEqual(expectedRevision.utf8) else {
                throw ContractError.invalid("The saved scene changed. Refresh scenes before replacing or deleting it.")
            }
        }
        if command.isDelete {
            return Self(expectedRevision: expectedRevision, groups: [], definition: nil, preview: nil,
                        favorites: [:], moods: [:], editingRooms: [:])
        }
        let zones = try await client.zones()
        guard !zones.isEmpty else { throw ContractError.invalid("Connect to the house before saving a scene.") }
        if command.isCapture {
            return Self(expectedRevision: expectedRevision, groups: zones, definition: nil, preview: nil,
                        favorites: [:], moods: [:], editingRooms: [:])
        }
        guard case .save(_, let requested, _) = command else { throw ClientError.unreadable }
        let checked = try requested.validated(zones: zones)
        let editingRooms = try await checked.editingRooms(client: client, zones: zones)
        try await checked.validateNativeSelections(client: client, zones: zones)
        var wireGroups: [Scene.Group] = [], previewGroups: [Scene.Group] = []
        var favorites: [String: Favorite] = [:], moods: [String: MoodCatalog.Mood] = [:]
        for (index, group) in checked.groups.enumerated() {
            var wire = group.source, preview = group.source
            if checked.retainedSources[index] != nil {
                // The exact saved row supplies this source, even if its old
                // favorite or catalog entry is no longer browsable.
            } else if group.source.kind == "favorite", let key = group.source.name {
                let values = try await client.sceneFavorites(coordinator: group.coordinator)
                let ids = values.filter { $0.id == key }
                let matches = ids.isEmpty ? values.filter { SceneName.key($0.title) == SceneName.key(key) } : ids
                guard matches.count == 1, let favorite = matches.first, favorite.playable,
                      values.filter({ SceneName.key($0.title) == SceneName.key(favorite.title) }).count == 1 else {
                    throw ContractError.invalid("Choose a playable favorite with a unique title in \(group.coordinator)'s household.")
                }
                favorites[group.coordinator] = favorite
                preview = .init(kind: "favorite", name: favorite.title, uri: nil, mood: nil)
            } else if group.source.kind == "line_in" {
                guard let input = group.source.lineIn else { throw ClientError.unreadable }
                let catalog = try await client.sceneLineInSources(coordinator: group.coordinator)
                let matches = catalog.sources.filter { $0.player.utf8.elementsEqual(input.player.utf8) }
                guard matches.count == 1, let selected = matches.first,
                      try Scene.LineInReference(source: selected, household: input.household) == input else {
                    throw ContractError.invalid("The physical input changed or became unavailable. Refresh inputs and select it again.")
                }
            } else if group.source.kind == "dj", let name = group.source.mood {
                let values = try await client.sceneMoods(coordinator: group.coordinator)
                let matches = values.filter { SceneName.key($0.name) == SceneName.key(name) }
                guard matches.count == 1, let mood = matches.first else {
                    throw ContractError.invalid("This DJ mood is no longer available. Choose a listed mood or the automatic program.")
                }
                moods[group.coordinator] = mood
                wire = .init(kind: "dj", name: nil, uri: nil, mood: mood.name, direction: group.source.direction); preview = wire
            }
            wireGroups.append(.init(coordinator: group.coordinator, members: group.members, source: wire, playing: group.playing))
            previewGroups.append(.init(coordinator: group.coordinator, members: group.members, source: preview, playing: group.playing))
        }
        try Task.checkCancellation()
        let relevant = zones.filter { !$0.rooms.map(\.address).allSatisfy { !checked.resolvedRoomAddresses.contains($0) } }
        var definition = SceneDefinition(groups: wireGroups, volumes: checked.volumes, mutes: checked.mutes,
            nativeSelections: checked.nativeSelections, retainedSources: checked.retainedSources)
        definition.editing = checked.editing
        return Self(expectedRevision: expectedRevision, groups: relevant,
            definition: definition,
            preview: Scene(name: name, saved: 0, groups: previewGroups, volumes: checked.volumes, mutes: checked.mutes),
            favorites: favorites, moods: moods, editingRooms: editingRooms)
    }

    static func revisionForChange(_ scene: Scene) throws -> String {
        guard let revision = scene.revision, revision != "absent",
              revision.utf8.count <= 4_096,
              revision.unicodeScalars.contains(where: { !$0.properties.isWhitespace }),
              !revision.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
            throw ContractError.invalid("The daemon did not provide a valid saved scene revision. Refresh scenes or update the daemon before replacing or deleting this scene.")
        }
        return revision
    }

    func validate(_ current: Self) throws {
        guard expectedRevision.utf8.elementsEqual(current.expectedRevision.utf8),
              groups.count == current.groups.count,
              groups.allSatisfy({ old in current.groups.contains { old.sameGroup(as: $0) } }),
              definition == current.definition, preview == current.preview,
              favorites == current.favorites, moods == current.moods,
              editingRooms.count == current.editingRooms.count,
              editingRooms.allSatisfy({ key, room in current.editingRooms[key].map { room.matches($0) } == true }) else {
            throw ContractError.invalid("The reviewed rooms or selected music changed. Review the scene again; nothing was sent.")
        }
    }
}

extension SceneMutationReview {
    func receipt(_ data: Data) throws -> SceneMutationReceipt {
        if command.isDelete {
            struct Deleted: Decodable { let deleted: String; let done: String }
            let actual = try DaemonClient.decode(Deleted.self, from: data)
            guard let previous, actual.deleted.utf8.elementsEqual(previous.name.utf8),
                  !actual.done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw ClientError.unreadable }
            return SceneMutationReceipt(saved: nil, deleted: actual.deleted, title: "Deleted \(actual.deleted)",
                detail: "The saved definition was removed. Current playback was not changed. Schedules using this scene name need a replacement scene or a different action.")
        }
        let actual = try DaemonClient.decode(Scene.self, from: data).validated()
        _ = try SceneMutationObservation.revisionForChange(actual)
        guard actual.name.utf8.elementsEqual(name.utf8) else { throw ClientError.unreadable }
        if let preview {
            let retained = observation.definition?.retainedSources ?? [:]
            let authored = actual.groups.enumerated().map { index, group in
                Scene.Group(coordinator: group.coordinator, members: group.members,
                    source: group.source.kind == "favorite" && retained[index] == nil
                        ? .init(kind: "favorite", name: group.source.name, uri: nil, mood: group.source.mood) : group.source,
                    playing: group.playing)
            }
            guard authored == preview.groups, actual.volumes == preview.volumes, actual.mutes == preview.mutes else { throw ClientError.unreadable }
            for (index, saved) in retained {
                guard actual.groups.indices.contains(index),
                      try actual.groups[index].source.sameSavedSource(as: saved.source) else { throw ClientError.unreadable }
            }
        }
        return SceneMutationReceipt(saved: actual, deleted: nil, title: "Saved \(actual.name)",
            detail: "\(actual.groups.count) group(s), \(actual.volumes.count) room level(s), \(actual.mutes.count) mute setting(s) saved. Saving does not change playback. Apply this scene separately or use it in a schedule.")
    }
}

extension DaemonClient {
    public func sceneFavorites(coordinator: String) async throws -> [Favorite] {
        let values = try await get([Favorite].self, ["favorites"], query: [.init(name: "zone", value: coordinator)])
        guard values.count <= 4_096, Set(values.map(\.id)).count == values.count,
              values.allSatisfy({ !$0.id.isEmpty && !$0.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) else {
            throw ContractError.invalid("The favorite list is incomplete. Refresh the source choices.")
        }
        return values
    }

    public func sceneMoods(coordinator: String) async throws -> [MoodCatalog.Mood] {
        let values = try await get(MoodCatalog.self, ["dj", "moods"], query: [.init(name: "zone", value: coordinator)]).moods
        guard values.count <= 256, Set(values.map { SceneName.key($0.name) }).count == values.count,
              values.allSatisfy({ !$0.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.name.utf8.count <= 128 }) else {
            throw ContractError.invalid("The DJ mood list is incomplete. Refresh the source choices.")
        }
        return values
    }
}
