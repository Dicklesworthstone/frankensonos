import Foundation

public struct SpeakerDiscoveryReport: Decodable, Sendable {
    public struct Player: Decodable, Sendable {
        public let room: String
        public let household: String
        public let model: String
        public let ip: String
        public var label: String { room.isEmpty ? (model.isEmpty ? ip : model) : room }
    }

    public struct Unreachable: Decodable, Sendable {
        public let address: String
        public let reason: String

        public init(from decoder: any Decoder) throws {
            var pair = try decoder.unkeyedContainer()
            address = try pair.decode(String.self)
            reason = try pair.decode(String.self)
            guard pair.isAtEnd, !address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw ContractError.invalid("A device's discovery diagnostic is incomplete. Find speakers again.")
            }
        }
    }

    public let players: [Player]
    public let unreachable: [Unreachable]
    public let ssdpError: String?

    func validated() throws -> Self {
        guard players.allSatisfy({
            !$0.household.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
                !$0.label.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }), ssdpError?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty != true else {
            throw ContractError.invalid("The discovery report is incomplete. Find speakers again.")
        }
        return self
    }
}
