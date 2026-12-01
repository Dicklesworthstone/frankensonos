import Foundation

/// One independent playback observation per coordinator across all households.
public struct PlaybackOverview: Decodable, Sendable {
    public struct Group: Decodable, Sendable, Identifiable {
        public let zone: Zone
        public let transportStatus: String?
        public let track: Track?
        public let transportError: String?
        public let trackError: String?
        public var id: RoomID { zone.id }

        // The aggregate read contains no room or group levels. Use the same
        // track, transport and renderer checks as the detailed player.
        var playback: ZoneState {
            ZoneState(zone: zone, transportState: zone.transportState, volume: nil, mute: nil,
                      groupVolume: nil, track: track, shuffle: nil, repeat: nil,
                      transportStatus: transportStatus, trackError: trackError)
        }
        public var playbackLabel: String { transportError == nil ? playback.playbackLabel : "Transport unavailable" }

        var transportCommand: NativeCommand? {
            guard transportError == nil, trackError == nil, !playback.hasPlaybackError else { return nil }
            switch zone.transportState {
            case "playing": return .pause
            case "paused": return .resume
            case "stopped" where track != nil: return .resume
            default: return nil
            }
        }
        public var transportTitle: String? { transportCommand?.title }
    }

    public let groups: [Group]

    func validated() throws -> Self {
        _ = try Zone.validate(groups.map(\.zone))
        for group in groups {
            _ = try group.playback.validated(for: group.zone)
            if let problem = group.transportError {
                guard !problem.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                      problem.utf8.count <= 65_536, group.zone.transportState == "unknown",
                      group.transportStatus == nil else {
                    throw ContractError.invalid("A group's transport observation is contradictory. Refresh playback.")
                }
            }
        }
        return self
    }
}

extension DaemonClient {
    public func playbackOverview() async throws -> PlaybackOverview {
        try await get(PlaybackOverview.self, ["now-playing"], timeout: 45).validated()
    }

    /// Resolve the displayed coordinator to a single physical group. Its
    /// revision also covers members with reused names or a replaced speaker.
    func playbackAudience(in zone: Zone) async throws -> SonosPlaylistAudience {
        let target = zone.id.address
        let audience = try await get(SonosPlaylistAudience.self, ["rooms", "resolve"],
                                     query: [URLQueryItem(name: "target", value: target)])
        let groups = try audience.zones(for: nil, target: target, in: [zone])
        guard audience.matched == "room", groups.count == 1, audience.rooms.count == 1,
              let room = audience.rooms.first, room.room == zone.coordinatorRoom,
              room.household == zone.household, room.player == room.coordinator else {
            throw ContractError.invalid("This room no longer identifies the displayed group. Refresh playback.")
        }
        return audience
    }
}
