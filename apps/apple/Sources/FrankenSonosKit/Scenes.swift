import Foundation

extension Scene {
    /// Validate the definition that will be displayed and reviewed. Keep its
    /// room references verbatim; only the daemon resolves scoped names/IDs.
    public func validated() throws -> Self {
        func named(_ value: String) -> Bool {
            !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && value.utf8.count <= 4_096
        }
        guard named(name), groups.count <= 256, volumes.count <= 1_024, mutes.count <= 1_024,
              volumes.allSatisfy({ named($0.key) && (0...100).contains($0.value) }),
              mutes.keys.allSatisfy(named),
              groups.reduce(0, { $0 + $1.members.count + 1 }) <= 1_024 else {
            throw ContractError.invalid("The saved scene is incomplete or exceeds the house limits. Refresh scenes.")
        }
        for group in groups {
            let rooms = [group.coordinator] + group.members
            guard rooms.allSatisfy(named), Set(rooms).count == rooms.count else {
                throw ContractError.invalid("A saved scene group has missing or repeated rooms.")
            }
            let source = group.source
            guard source.kind == "queue" || source.kind == "queue_backup" || source.queue == nil else {
                throw ContractError.invalid("A scene has a queue reference attached to another music source. Capture it again.")
            }
            guard source.kind == "dj" || source.direction == nil else {
                throw ContractError.invalid("A saved DJ direction is attached to another scene music source.")
            }
            guard ["sonos_playlist", "sonos_playlist_tracks"].contains(source.kind) || source.playlist == nil else {
                throw ContractError.invalid("A native playlist reference is attached to another scene music source.")
            }
            guard ["tracks", "sonos_playlist_tracks"].contains(source.kind) || source.tracks == nil else {
                throw ContractError.invalid("An ordered track selection is attached to another scene music source.")
            }
            guard source.kind == "line_in" || source.lineIn == nil else {
                throw ContractError.invalid("A physical input is attached to another scene music source.")
            }
            switch source.kind {
            case "keep": break
            case "tv_input":
                guard group.playing == nil, source.name == nil, source.uri == nil, source.mood == nil else {
                    throw ContractError.invalid("A saved TV scene must select the leading room’s input and follow the television’s playback.")
                }
            case "dj":
                _ = try source.direction?.validated(mood: source.mood)
            case "favorite":
                guard source.name.map(named) == true else { throw ContractError.invalid("The scene favorite has no name.") }
            case "line_in":
                try source.validateLineIn()
            case "uri":
                guard source.uri.map(named) == true else { throw ContractError.invalid("The scene source has no URI.") }
            case "tracks":
                try source.validateTracks()
            case "sonos_playlist_tracks":
                try source.validateNativeTracks()
            case "sonos_playlist":
                guard let playlist = source.playlist,
                      source.name?.utf8.elementsEqual(playlist.id.utf8) == true,
                      source.uri == nil, source.mood == nil else {
                    throw ContractError.invalid("The scene’s saved Sonos playlist identity is incomplete. Read the scene again.")
                }
                try playlist.validate()
            case "queue", "queue_backup":
                func identity(_ value: String) -> Bool {
                    named(value) && value.utf8.count <= 1_024 &&
                        !value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
                }
                guard let queue = source.queue, identity(queue.coordinator), queue.track > 0,
                      queue.household.map(identity) != false,
                      source.name == nil, source.uri == nil, source.mood == nil else {
                    throw ContractError.invalid("The scene's saved queue position is incomplete. Capture the house again.")
                }
                if source.kind == "queue_backup" {
                    guard let total = queue.total, (1...1_000).contains(total), queue.track <= total else {
                        throw ContractError.invalid("The scene's saved queue backup is incomplete or exceeds the 1,000-entry limit. Capture the house again.")
                    }
                } else if queue.total != nil {
                    throw ContractError.invalid("A queue bookmark cannot contain a backup entry count. Refresh scenes.")
                }
            default:
                throw ContractError.invalid("The scene uses an unsupported source: \(source.kind).")
            }
        }
        return self
    }
}

extension Scene.PlaylistReference {
    func validate() throws {
        // Match the daemon's Unicode whitespace and Cc control checks. The
        // trimmed title is only checked; its retained identity stays byte-exact.
        let trimmedTitle = title.unicodeScalars
            .drop(while: { $0.properties.isWhitespace })
            .reversed()
            .drop(while: { $0.properties.isWhitespace })
        let titleBytes = trimmedTitle.reduce(0) { $0 + $1.utf8.count }
        guard household.unicodeScalars.contains(where: { !$0.properties.isWhitespace }),
              household.utf8.count <= 1_024,
              !household.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }),
              id.hasPrefix("SQ:"), (4...1_024).contains(id.utf8.count),
              id.utf8.dropFirst(3).allSatisfy({ (48...57).contains($0) }),
              (1...1_023).contains(titleBytes),
              !trimmedTitle.contains(where: { $0.properties.generalCategory == .control }) else {
            throw ContractError.invalid("The scene needs its saved playlist’s household, native SQ: id and valid catalog title.")
        }
    }
}

extension DaemonClient {
    public func scenes() async throws -> [Scene] {
        let scenes = try await get([Scene].self, ["scenes"])
        guard scenes.count <= 256, Set(scenes.map { SceneName.key($0.name) }).count == scenes.count else {
            throw ContractError.invalid("The scene list is ambiguous or too large. Refresh scenes.")
        }
        return try scenes.map { try $0.validated() }
    }

    public func scene(named name: String) async throws -> Scene {
        let scene = try await get(Scene.self, ["scenes", name]).validated()
        guard scene.name.utf8.elementsEqual(name.utf8) else { throw ContractError.invalid("The daemon returned a different saved scene.") }
        return scene
    }

    /// Load an editable copy without reconstructing private renderer metadata.
    /// The saved revision, source references and physical rooms remain bound to
    /// this draft until a new edit is explicitly opened.
    public func editingDraft(for scene: Scene) async throws -> SceneDraft {
        _ = try scene.validated()
        let revision = try SceneMutationObservation.revisionForChange(scene)
        let current = try await self.scene(named: scene.name)
        guard current == scene,
              try SceneMutationObservation.revisionForChange(current).utf8.elementsEqual(revision.utf8) else {
            throw ContractError.invalid("The saved scene changed. Refresh scenes before editing it.")
        }
        let zones = try await self.zones()
        let references = Set(scene.groups.flatMap { [$0.coordinator] + $0.members }
            + Array(scene.volumes.keys) + Array(scene.mutes.keys))
        var rooms: [String: SonosPlaylistAudience.Room] = [:]
        for reference in references.sorted() {
            try Task.checkCancellation()
            let audience = try await sceneRoom(reference, zones: zones)
            rooms[reference] = audience.rooms[0]
        }
        try Task.checkCancellation()
        return try SceneDraft(editing: SceneEditingContext(original: current, rooms: rooms), zones: zones)
    }

    func sceneRoom(_ reference: String, zones: [Zone]) async throws -> SonosPlaylistAudience {
        let audience = try await get(SonosPlaylistAudience.self, ["rooms", "resolve"],
            query: [.init(name: "target", value: reference)])
        try Task.checkCancellation()
        guard audience.matched == "room", audience.rooms.count == 1,
              let room = audience.rooms.first,
              let zone = zones.first(where: { $0.household == room.household && $0.members.contains(room.room) }),
              try audience.zones(for: zone, target: reference, in: zones).count == 1 else {
            throw ContractError.invalid("A saved scene reference no longer identifies one exact room: \(reference). Refresh the house before editing.")
        }
        return audience
    }
}

/// A source reference belongs to one observed saved row. Public source fields
/// are only a preview; the daemon copies the complete source from this revision.
struct SceneEditingContext: Equatable, Sendable {
    let original: Scene
    let rooms: [String: SonosPlaylistAudience.Room]

    func room(_ reference: String) -> RoomID? {
        rooms[reference].map { RoomID(household: $0.household, room: $0.room) }
    }

    func reference(for room: RoomID, retaining original: String?) -> String {
        guard let original, self.room(original) == room else { return room.address }
        // Stored canonical references retain their scope. A legacy player ID
        // or generation label becomes the daemon's current qualified name;
        // the separate saved-source pointer always retains the exact old key.
        return original.utf8.elementsEqual(room.room.utf8) || original.utf8.elementsEqual(room.address.utf8)
            ? original : room.address
    }

    func settings<T>(_ values: [RoomID: T], preserving original: [String: T]) throws -> [String: T] {
        var result: [String: T] = [:]
        for (room, value) in values {
            let previous = original.keys.filter { self.room($0) == room }
            guard previous.count <= 1 else {
                throw ContractError.invalid("The saved scene has repeated settings for one physical room. Read it again before editing.")
            }
            let reference = reference(for: room, retaining: previous.first)
            guard result.updateValue(value, forKey: reference) == nil else {
                throw ContractError.invalid("Two scene rooms have the same saved reference. Refresh the house.")
            }
        }
        return result
    }
}

extension SceneDraft {
    init(editing context: SceneEditingContext, zones: [Zone]) throws {
        self.init()
        let scene = context.original
        name = scene.name; editing = context
        func room(_ reference: String) throws -> RoomID {
            guard let room = context.room(reference) else {
                throw ContractError.invalid("A saved scene room could not be resolved: \(reference).")
            }
            return room
        }
        groups = try scene.groups.map { saved in
            var draft = SceneGroupDraft()
            draft.coordinator = try room(saved.coordinator)
            draft.members = Set(try saved.members.map(room))
            guard draft.members.count == saved.members.count else {
                throw ContractError.invalid("A saved scene group names the same physical room more than once.")
            }
            draft.savedGroup = saved; draft.savedCoordinator = draft.coordinator
            draft.source = .saved
            draft.playback = saved.playing.map { $0 ? .playing : .paused } ?? .unchanged
            return draft
        }
        for (reference, value) in scene.volumes {
            guard volumes.updateValue(value, forKey: try room(reference)) == nil else {
                throw ContractError.invalid("The saved scene repeats a room volume. Read it again before editing.")
            }
        }
        for (reference, value) in scene.mutes {
            guard mutes.updateValue(value, forKey: try room(reference)) == nil else {
                throw ContractError.invalid("The saved scene repeats a room mute. Read it again before editing.")
            }
        }
        _ = try definition(zones: zones)
    }
}

extension SceneDefinition {
    var resolvedRoomAddresses: Set<String> {
        Set(roomAddresses.map { editing?.room($0)?.address ?? $0 })
    }

    func editingRooms(client: DaemonClient, zones: [Zone]) async throws -> [String: SonosPlaylistAudience] {
        guard let editing else { return [:] }
        var observations: [String: SonosPlaylistAudience] = [:]
        for reference in roomAddresses.sorted() {
            try Task.checkCancellation()
            let audience = try await client.sceneRoom(reference, zones: zones)
            let actual = audience.rooms[0]
            let expected = editing.rooms[reference] ?? editing.rooms.values.first(where: {
                RoomID(household: $0.household, room: $0.room).address.utf8.elementsEqual(reference.utf8)
            })
            if let expected {
                guard actual.player.utf8.elementsEqual(expected.player.utf8),
                      actual.household.utf8.elementsEqual(expected.household.utf8),
                      actual.room.utf8.elementsEqual(expected.room.utf8) else {
                    throw ContractError.invalid("A saved scene room now identifies a different speaker. Refresh the house and open the edit again.")
                }
            }
            observations[reference] = audience
        }
        return observations
    }
}

extension Scene.Source {
    func sameSavedSource(as other: Self) throws -> Bool {
        let encoder = JSONEncoder(); encoder.outputFormatting = [.sortedKeys]
        return try encoder.encode(self) == encoder.encode(other)
    }
}
