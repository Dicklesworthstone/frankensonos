import Foundation

extension Scene {
    /// Read-only saved identity. Only the physical player ID is authored; the
    /// daemon independently binds it to the destination's current household.
    public struct LineInReference: Codable, Equatable, Sendable {
        public let household: String
        public let player: String
        public let room: String
        public let name: String

        public init(source: LineInSource, household: String) throws {
            _ = try source.validated()
            self.household = household; self.player = source.player
            self.room = source.room; self.name = source.name
            try validate()
        }

        func validate() throws {
            func label(_ value: String, max: Int, empty: Bool = false) -> Bool {
                (empty || value.unicodeScalars.contains(where: { !$0.properties.isWhitespace }))
                    && value.utf8.count <= max
                    && !value.unicodeScalars.contains(where: { $0.properties.generalCategory == .control })
            }
            guard label(household, max: 1_024), LineInSource.validPlayer(player),
                  label(room, max: 4_096), label(name, max: 4_096, empty: true) else {
                throw ContractError.invalid("The scene’s physical input identity is incomplete. Refresh its inputs.")
            }
        }

        public static func == (left: Self, right: Self) -> Bool {
            zip([left.household, left.player, left.room, left.name],
                [right.household, right.player, right.room, right.name]).allSatisfy { pair in pair.0.utf8.elementsEqual(pair.1.utf8) }
        }

        public var summary: String { "Line-in: \(name.isEmpty ? "Line-in" : name) · \(room) · \(household) · \(player)" }
        public var recallNote: String {
            "Recall checks this physical input before changing speakers and retains the group’s queue. "
                + "Silent preparation selects the input without starting playback. Connect and start the external source yourself; cable and signal state are unknown."
        }
    }
}

extension Scene.Source {
    func validateLineIn() throws {
        guard kind == "line_in", let input = lineIn, name?.utf8.elementsEqual(input.player.utf8) == true,
              uri == nil, mood == nil, queue == nil, direction == nil, playlist == nil, tracks == nil else {
            throw ContractError.invalid("The scene’s line-in must name its exact physical input and household.")
        }
        try input.validate()
    }
}

extension DaemonClient {
    public func sceneLineInSources(coordinator: String) async throws -> LineInCatalog {
        try Task.checkCancellation()
        let catalog = try await get(LineInCatalog.self, ["line-in"],
            query: [.init(name: "zone", value: coordinator)], timeout: 120)
        try Task.checkCancellation()
        return try catalog.validated()
    }
}
