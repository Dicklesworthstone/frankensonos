import Foundation

/// One explicit archive page. A cursor remains text all the way to the daemon;
/// recording positions can exceed the exact integer range of a JSON number.
public struct ListeningHistoryRequest: Equatable, Sendable {
    public let query: String
    public let room: RoomID?
    public let limit: Int
    public let before: String?

    public init(query: String = "", room: RoomID? = nil, limit: Int = 50, before: String? = nil) throws {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.unicodeScalars.count <= 200,
              !trimmed.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }),
              (1...500).contains(limit) else {
            throw ContractError.invalid("Search history with at most 200 characters and no control characters; choose 1–500 plays per page.")
        }
        // Archive pages have their own limit; room names retain the existing
        // household-qualified selector contract.
        _ = try ActivityQuery(historyRoom: room).validated()
        if let before, Self.cursor(before) == nil {
            throw ContractError.invalid("The listening-history continuation is invalid. Search from the newest plays again.")
        }
        self.query = trimmed; self.room = room; self.limit = limit; self.before = before
    }

    static func cursor(_ value: String) -> Int64? {
        guard !value.isEmpty, value.utf8.count <= 19,
              value.utf8.allSatisfy({ (48...57).contains($0) }),
              let number = Int64(value), number > 0, String(number) == value else { return nil }
        return number
    }

    public var queryItems: [URLQueryItem] {
        var items = [URLQueryItem(name: "limit", value: String(limit))]
        if !query.isEmpty { items.append(URLQueryItem(name: "query", value: query)) }
        if let room { items.append(URLQueryItem(name: "zone", value: room.address)) }
        if let before { items.append(URLQueryItem(name: "before", value: before)) }
        return items
    }

    func sameFilter(as other: Self) -> Bool {
        query.utf8.elementsEqual(other.query.utf8) && room == other.room && limit == other.limit
    }
}

/// Items remain occurrences, including exact duplicate wire values. Only the
/// page continuation exposes a recording ID; individual rows do not have one.
public struct ListeningHistoryPage: Decodable, Equatable, Sendable {
    public let items: [RecordedPlay]
    public let nextBefore: String?

    public func validated(for request: ListeningHistoryRequest) throws -> Self {
        guard items.count <= request.limit else {
            throw ContractError.invalid("The listening-history page exceeds the requested limit.")
        }
        for item in items { try item.validate() }
        if let nextBefore {
            guard items.count == request.limit, let cursor = ListeningHistoryRequest.cursor(nextBefore),
                  request.before.flatMap(ListeningHistoryRequest.cursor).map({ cursor < $0 }) ?? true else {
                throw ContractError.invalid("The listening-history continuation did not advance. Search from the newest plays again.")
            }
        }
        // Labels can be absent or name a requested member's coordinator.
        // They never establish the household or the playback destination.
        return self
    }
}

extension DaemonClient {
    public func listeningHistoryPage(_ request: ListeningHistoryRequest) async throws -> ListeningHistoryPage {
        try Task.checkCancellation()
        let page = try await get(ListeningHistoryPage.self, ["history", "page"], query: request.queryItems)
        try Task.checkCancellation()
        return try page.validated(for: request)
    }
}
