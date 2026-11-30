import Foundation

/// Read-only activity session. Archive searches and continuation pages are
/// explicit; cancelled reads retain their slots until the transport drains.
@MainActor public final class ActivityModel {
    public struct Entry: Identifiable, Sendable {
        public let id = UUID()
        public let play: RecordedPlay
    }
    public enum Replay: String, CaseIterable, Sendable { case play, queueNext, queueLast }
    public var onChange: (@MainActor () -> Void)?
    public private(set) var active = false { willSet { onChange?() } }
    public private(set) var loading = false { willSet { onChange?() } }
    public private(set) var query = ActivityQuery() { willSet { onChange?() } }
    public private(set) var actions: [LoggedAction] = [] { willSet { onChange?() } }
    public private(set) var history: [Entry] = [] { willSet { onChange?() } }
    public private(set) var actionsObservedAt: Date? { willSet { onChange?() } }
    public private(set) var historyObservedAt: Date? { willSet { onChange?() } }
    public private(set) var actionsProblem: String? { willSet { onChange?() } }
    public private(set) var historyProblem: String? { willSet { onChange?() } }
    public private(set) var filterProblem: String? { willSet { onChange?() } }
    public private(set) var actionsStale = true { willSet { onChange?() } }
    public private(set) var historyStale = true { willSet { onChange?() } }
    public private(set) var historySearch = "" { willSet { onChange?() } }
    public private(set) var historyLimit = 50 { willSet { onChange?() } }
    /// The filters and cursor of the displayed observation, even after a
    /// failed search with a different draft. Never relabel old results.
    public private(set) var historyRequest: ListeningHistoryRequest? { willSet { onChange?() } }
    public private(set) var historyNextBefore: String? { willSet { onChange?() } }
    public private(set) var historyPage = 0 { willSet { onChange?() } }
    private let client: DaemonClient
    private var task: Task<Void, Never>?
    private var actionsGeneration: UInt64 = 0
    private var historyGeneration: UInt64 = 0
    private var pendingActions = false
    private var pendingHistory: HistoryRead?
    private var failedHistory: HistoryRead?
    private var groups: [Zone]?
    private var stopped = false

    private struct HistoryRead: Sendable {
        let request: ListeningHistoryRequest
        let page: Int
    }

    public init(client: DaemonClient) { self.client = client }
    public var canSearchHistory: Bool {
        active && !stopped && !loading && (try? historyDraft()) != nil
    }
    public var canReadOlderHistory: Bool {
        canSearchHistory && !historyStale && historyProblem == nil && historyNextBefore != nil
    }
    public var canReadNewestHistory: Bool {
        canSearchHistory && historyRequest?.before != nil
    }
    public var canRetryHistory: Bool {
        canSearchHistory && failedHistory != nil
    }

    public func resume() {
        guard !active && !stopped else { return }
        active = true; refresh()
    }
    public func suspend() {
        active = false; actionsGeneration &+= 1; invalidateHistory()
        pendingActions = false; actionsStale = true; task?.cancel()
    }
    public func stop() { suspend(); stopped = true }

    /// Applies the legacy combined filters. Archive text remains a separate
    /// draft, and its page size is independent of the action-log limit.
    public func apply(_ requested: ActivityQuery) {
        guard !stopped else { return }
        do { _ = try requested.validated() }
        catch { filterProblem = error.localizedDescription; return }
        filterProblem = nil
        guard query != requested else { refresh(); return }
        actionsGeneration &+= 1; invalidateHistory(); task?.cancel(); query = requested
        actions = []; actionsObservedAt = nil; actionsProblem = nil; actionsStale = true
        if active { refresh() }
    }

    public func refresh() {
        guard active && !stopped else { return }
        actionsGeneration &+= 1; pendingActions = true; actionsStale = true
        requestNewestHistory()
        start()
    }

    /// Draft edits retire selection and continuation authority immediately.
    /// Editing does not contact the daemon or discard the previous observation.
    public func editHistorySearch(_ text: String) {
        guard !stopped, !historySearch.utf8.elementsEqual(text.utf8) else { return }
        invalidateHistory(); historySearch = text; historyProblem = nil
    }

    public func selectHistoryRoom(_ room: RoomID?) {
        guard !stopped, query.historyRoom != room else { return }
        invalidateHistory()
        var next = query; next.historyRoom = room; query = next
        historyProblem = nil
        if active { searchHistory() }
    }

    public func selectHistoryLimit(_ limit: Int) {
        guard !stopped, historyLimit != limit else { return }
        invalidateHistory(); historyLimit = limit; historyProblem = nil
        if active { searchHistory() }
    }

    /// House updates can retire a scoped cursor, but never broaden a selected
    /// group to the whole archive. Unscoped reads require no online speakers.
    public func observeGroups(_ current: [Zone]) {
        guard !stopped else { return }
        let previous = groups.flatMap { historyGroup(in: $0) }
        let next = (try? Zone.validate(current)) ?? []
        groups = next
        guard query.historyRoom != nil else { return }
        let selected = historyGroup(in: next)
        let changed = previous.map { old in selected.map { !old.sameGroup(as: $0) } ?? true }
            ?? (selected != nil && (historyRequest != nil || loading))
        if changed {
            invalidateHistory()
            historyProblem = "The selected current group changed. Search again before browsing older plays or replaying a source."
        }
    }

    public func searchHistory() {
        guard active && !stopped else { return }
        requestNewestHistory(); start()
    }

    public func olderHistory() {
        guard canReadOlderHistory, let observed = historyRequest, let before = historyNextBefore else { return }
        do {
            let request = try ListeningHistoryRequest(query: observed.query, room: observed.room,
                                                      limit: observed.limit, before: before)
            queueHistory(HistoryRead(request: request, page: historyPage + 1)); start()
        } catch { historyProblem = error.localizedDescription; historyStale = true }
    }

    public func newestHistory() { searchHistory() }

    /// Retry only the failed read, preserving its exact cursor and filter.
    /// This is never a replay of a speaker mutation.
    public func retryHistory() {
        guard canRetryHistory, let failedHistory, let draft = try? historyDraft(),
              failedHistory.request.sameFilter(as: draft) else { return }
        queueHistory(failedHistory); start()
    }

    private func historyGroup(in zones: [Zone]) -> Zone? {
        guard let room = query.historyRoom else { return nil }
        let matches = zones.filter { $0.household == room.household && $0.members.contains(room.room) }
        return matches.count == 1 ? matches[0] : nil
    }

    private func historyDraft() throws -> ListeningHistoryRequest {
        try ListeningHistoryRequest(query: historySearch, room: query.historyRoom, limit: historyLimit)
    }

    private func requestNewestHistory() {
        invalidateHistory()
        do {
            let request = try historyDraft()
            if query.historyRoom != nil, let groups, historyGroup(in: groups) == nil {
                throw ContractError.invalid("The selected history group is not currently listed. Keep that filter for a later search, or explicitly choose All recorded groups.")
            }
            queueHistory(HistoryRead(request: request, page: 1))
        } catch { historyProblem = error.localizedDescription }
    }

    private func invalidateHistory() {
        historyGeneration &+= 1; historyStale = true
        pendingHistory = nil; failedHistory = nil
    }

    private func queueHistory(_ read: HistoryRead) {
        invalidateHistory(); historyProblem = nil; pendingHistory = read
    }

    /// Only a fresh displayed occurrence can become a command. Historical
    /// room labels never choose the destination; ordinary command review does.
    public func replayCommand(_ id: UUID, as mode: Replay) throws -> NativeCommand {
        guard active && !loading && pendingHistory == nil && !historyStale && historyProblem == nil,
              let entry = history.first(where: { $0.id == id }), let source = entry.play.replaySource else {
            throw ContractError.invalid("Search history again and choose a current, portable source before reviewing playback.")
        }
        switch mode {
        case .play: return .playSource(source)
        case .queueNext: return .queueAdd(source, next: true)
        case .queueLast: return .queueAdd(source, next: false)
        }
    }

    private func start() {
        guard active && !stopped && (pendingActions || pendingHistory != nil) && task == nil else { return }
        let readActions = pendingActions, readHistory = pendingHistory
        pendingActions = false; pendingHistory = nil; loading = true
        let actionsToken = actionsGeneration, historyToken = historyGeneration
        let client = client, query = query
        task = Task { [weak self] in
            await withTaskGroup(of: ActivityReply.self) { group in
                if readActions {
                    group.addTask {
                        do { try Task.checkCancellation(); return .actions(try await client.recentActions(query), nil) }
                        catch { return .actions(nil, error.localizedDescription) }
                    }
                }
                if let readHistory {
                    group.addTask {
                        do { return .history(try await client.listeningHistoryPage(readHistory.request), nil) }
                        catch { return .history(nil, error.localizedDescription) }
                    }
                }
                for await reply in group {
                    guard let self, self.active && !self.stopped && !Task.isCancelled else { continue }
                    switch reply {
                    case .actions(let rows, let problem):
                        guard self.actionsGeneration == actionsToken else { continue }
                        self.actionsProblem = problem; self.actionsStale = problem != nil
                        if let rows { self.actions = rows; self.actionsObservedAt = Date() }
                    case .history(let page, let problem):
                        guard self.historyGeneration == historyToken, let readHistory else { continue }
                        self.historyProblem = problem; self.historyStale = problem != nil
                        if let page {
                            self.history = page.items.map { Entry(play: $0) }
                            self.historyRequest = readHistory.request
                            self.historyNextBefore = page.nextBefore
                            self.historyPage = readHistory.page
                            self.historyObservedAt = Date()
                            self.failedHistory = nil
                        } else { self.failedHistory = readHistory }
                    }
                }
            }
            // Even an abort-ignoring transport holds its slot until both reads
            // drain; reopening and edits never stack old batches.
            self?.task = nil; self?.loading = false
            self?.start()
        }
    }
    deinit { task?.cancel() }
}

private enum ActivityReply: Sendable {
    case actions([LoggedAction]?, String?)
    case history(ListeningHistoryPage?, String?)
}
