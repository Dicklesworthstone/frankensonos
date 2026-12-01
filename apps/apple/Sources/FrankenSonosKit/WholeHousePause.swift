import Foundation

/// A single collective pause. A prepared command retains the daemon's
/// physical room identities so a same-named replacement needs a new review.
public struct WholeHousePause: Equatable, Sendable {
    let audience: SonosPlaylistAudience?
    public init() { audience = nil }
    private init(audience: SonosPlaylistAudience) { self.audience = audience }

    public var groupsSummary: String { audience?.summary ?? "All households" }

    func reviewed(using client: DaemonClient, zones: [Zone]) async throws -> Self {
        let current = try await client.get(SonosPlaylistAudience.self, ["rooms", "resolve"],
            query: [URLQueryItem(name: "target", value: "everywhere")])
        let resolved = try current.zones(for: nil, target: "everywhere", in: zones)
        guard current.matched == "everywhere", resolved.count == zones.count,
              Set(current.rooms.map { RoomID(household: $0.household, room: $0.room) }) == Set(zones.flatMap(\.rooms)),
              audience?.matches(current) != false else {
            throw ContractError.invalid("The rooms for Pause everywhere changed. Review the current groups again.")
        }
        return Self(audience: current)
    }
}
