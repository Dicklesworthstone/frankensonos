import Foundation

public struct AnnouncementSubmission: Identifiable, Sendable {
    public enum Kind: Sendable { case sending, accepted, uncertain, notSent }
    public let id: UUID
    public let sourceKind: String
    public let rooms: [String]
    public let kind: Kind
    public let job: AnnouncementJob?
    public let detail: String
}

public struct AnnouncementJobResult: Identifiable, Sendable {
    public let id = UUID()
    public let original: AnnouncementJob
    public let operation: AnnouncementJobOperation
    public let observation: AnnouncementJob?
    public let kind: RemoteResult.Kind
    public let detail: String
}

/// Connection-owned receipts survive closing the panel and changing rooms.
/// One bounded read lane observes jobs; all writes share CommandReviewSession.
/// A read never acknowledges an earlier uncertain write or resubmits it.
@MainActor public final class AnnouncementJobsModel {
    public enum Phase: Sendable { case idle, preparing, confirming }
    public struct Timing: Sendable {
        public var poll: Duration = .seconds(2)
        public var retry: Duration = .seconds(5)
        public init(poll: Duration = .seconds(2), retry: Duration = .seconds(5)) {
            self.poll = poll; self.retry = retry
        }
    }

    public var onChange: (@MainActor () -> Void)?
    public var canBegin: @MainActor () -> Bool = { true }
    public var awaitBarrier: @MainActor () async -> Void = {}
    public private(set) var active = false
    public private(set) var isOpen = false
    public private(set) var jobs: [AnnouncementJob] = []
    public private(set) var observedAt: Date?
    public private(set) var explicitObservationAt: Date?
    public private(set) var stale = true
    public private(set) var loading = false
    public private(set) var problem: String?
    public private(set) var phase: Phase = .idle
    public private(set) var review: AnnouncementJobReview?
    public private(set) var result: AnnouncementJobResult?
    public private(set) var submission: AnnouncementSubmission?
    public private(set) var needsRefresh = false

    private let client: DaemonClient
    private let commands: CommandReviewSession
    private let timing: Timing
    private var task: Task<Void, Never>?
    private var cancellation: Task<Void, Never>?
    private var reader: Task<Void, Never>?
    private var timer: Task<Void, Never>?
    private var generation: UInt64 = 0
    private var readGeneration: UInt64 = 0
    private var pendingRead = false
    private var explicitRead = false
    private var watched = Set<String>()
    private var failures = 0
    private var stopped = false

    public init(client: DaemonClient, commands: CommandReviewSession, timing: Timing = .init()) {
        self.client = client; self.commands = commands; self.timing = timing
    }
    public var isEngaged: Bool { task != nil || cancellation != nil || review != nil || phase != .idle }
    public var canStart: Bool { active && !stopped && !needsRefresh && !isEngaged }
    public var canManage: Bool { canStart && isOpen && !stale && observedAt != nil && canBegin() }
    public var canRefresh: Bool { active && !stopped && !isEngaged }
    public var hasReceipt: Bool { submission != nil || result != nil }
    private var shouldObserve: Bool { active && !stopped && (isOpen || !watched.isEmpty) }
    private func publish() { onChange?() }

    public func resume() {
        guard !stopped else { return }
        active = true; failures = 0
        if shouldObserve { requestRead(explicit: false) }
        publish()
    }
    public func suspend() {
        active = false; isOpen = false; retireReads(); cancelReview(); publish()
    }
    public func stop() { suspend(); stopped = true }
    public func open() {
        guard active && !stopped && !isEngaged && canBegin() else { return }
        isOpen = true; refresh(); publish()
    }
    public func close() {
        isOpen = false
        retireReads()
        // Closing a submitted cancellation does not recall it. Keep its eventual
        // receipt; lifecycle suspension may stop waiting but preserves uncertainty.
        if phase != .confirming { cancelReview() }
        if shouldObserve { requestRead(explicit: false) }
        publish()
    }

    /// Only an explicit successful observation releases the announcement-only
    /// uncertainty barrier. Earlier receipts remain uncertain even afterward.
    public func refresh() {
        guard canRefresh else { return }
        failures = 0; requestRead(explicit: true)
    }
    private func requestRead(explicit: Bool) {
        guard active && !stopped else { return }
        timer?.cancel(); timer = nil
        pendingRead = true; explicitRead = explicitRead || explicit
        startRead()
    }
    private func retireReads() {
        readGeneration &+= 1; pendingRead = false; explicitRead = false
        timer?.cancel(); timer = nil; reader?.cancel(); stale = true
    }
    private func startRead() {
        guard active && !stopped && pendingRead && reader == nil && !isEngaged else { return }
        let token = readGeneration, explicit = explicitRead, client = client
        pendingRead = false; explicitRead = false; loading = true
        reader = Task { [weak self] in
            do {
                try Task.checkCancellation()
                let rows = try await client.announcements()
                try Task.checkCancellation()
                if let self, self.active && !self.stopped && self.readGeneration == token {
                    try self.accept(rows)
                    self.observedAt = Date(); self.stale = false; self.problem = nil; self.failures = 0
                    if explicit {
                        self.explicitObservationAt = self.observedAt
                        self.needsRefresh = false
                    }
                }
            } catch {
                if let self, self.active && !self.stopped && self.readGeneration == token && !Task.isCancelled {
                    self.problem = error.localizedDescription
                    self.stale = true; self.failures += 1
                    if self.failures >= 3 {
                        self.problem = "Automatic job observation paused after three failed reads. Refresh to try again.\n" + error.localizedDescription
                    }
                }
            }
            guard let self else { return }
            self.reader = nil; self.loading = false; self.publish()
            if self.pendingRead { self.startRead() } else { self.scheduleRead() }
        }
        publish()
    }
    private func accept(_ rows: [AnnouncementJob]) throws {
        var known = Dictionary(uniqueKeysWithValues: jobs.map { ($0.id, $0) })
        if let job = submission?.job { known[job.id] = job }
        if let job = result?.observation ?? result?.original { known[job.id] = job }
        for row in rows {
            if let before = known[row.id], !before.sameIdentity(as: row) { throw ClientError.unreadable }
        }
        jobs = rows
        watched = watched.filter { id in rows.contains { $0.id == id && !$0.phase.terminal } }
        if let before = submission, let original = before.job,
           let current = rows.first(where: { $0.id == original.id }) {
            submission = AnnouncementSubmission(id: before.id, sourceKind: before.sourceKind, rooms: before.rooms,
                kind: before.kind, job: current, detail: before.detail)
        }
    }
    private func scheduleRead() {
        guard shouldObserve && reader == nil && timer == nil && !isEngaged && failures < 3,
              !watched.isEmpty || jobs.contains(where: { !$0.phase.terminal }) else { return }
        let delay = failures == 0 ? timing.poll : timing.retry * failures
        timer = Task { [weak self] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard let self else { return }
            self.timer = nil
            if self.shouldObserve { self.requestRead(explicit: false) }
        }
    }

    func starting(_ announcement: Announcement) {
        retireReads()
        submission = AnnouncementSubmission(id: UUID(), sourceKind: announcement.jobKind, rooms: announcement.jobRooms,
            kind: .sending, job: nil, detail: "Waiting for admission. Closing this screen does not withdraw a submitted request.")
        publish()
    }
    func admitted(_ job: AnnouncementJob, for announcement: Announcement) {
        retireReads()
        submission = AnnouncementSubmission(id: submission?.id ?? UUID(), sourceKind: announcement.jobKind,
            rooms: announcement.jobRooms, kind: .accepted, job: job,
            detail: "The daemon accepted this job. Its final receipt reports playback and restoration separately.")
        needsRefresh = false
        remember(job)
        if shouldObserve { requestRead(explicit: false) }
        publish()
    }
    func admissionFailed(_ error: any Error, for announcement: Announcement) {
        retireReads()
        let uncertain: Bool
        if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
        submission = AnnouncementSubmission(id: submission?.id ?? UUID(), sourceKind: announcement.jobKind,
            rooms: announcement.jobRooms, kind: uncertain ? .uncertain : .notSent, job: nil,
            detail: uncertain
                ? "The request may have been accepted for these original rooms. It was not repeated. Inspect the job list before starting another announcement. Similar rooms or times do not identify the earlier request.\n" + error.localizedDescription
                : error.localizedDescription)
        needsRefresh = uncertain
        publish()
    }
    private func remember(_ job: AnnouncementJob) {
        jobs.removeAll { $0.id == job.id }; jobs.insert(job, at: 0)
        if jobs.count > 64 { jobs = Array(jobs.prefix(64)) }
        if job.phase.terminal { watched.remove(job.id) } else { watched.insert(job.id) }
    }

    public func prepare(_ operation: AnnouncementJobOperation, job: AnnouncementJob) {
        guard canManage, jobs.contains(where: { $0.sameIdentity(as: job) }) else { return }
        retireReads(); generation &+= 1
        let token = generation, commands = commands, awaitBarrier = awaitBarrier
        phase = .preparing; problem = nil
        task = Task { [weak self] in
            await awaitBarrier()
            do {
                try Task.checkCancellation()
                let reviewed = try await commands.prepare(operation, for: job)
                if let self, self.active && self.generation == token && !Task.isCancelled { self.review = reviewed }
            } catch {
                if let self, self.active && self.generation == token && !Task.isCancelled { self.problem = error.localizedDescription }
            }
            self?.finished()
        }
        publish()
    }
    public func confirm(_ id: UUID, confirmAbandon: Bool = false) {
        guard active && !stopped && task == nil && cancellation == nil, !needsRefresh,
              let reviewed = review, reviewed.id == id else { return }
        guard reviewed.operation != .abandon || confirmAbandon else {
            problem = "Confirm that you want to keep current playback and stop pending recovery."; publish(); return
        }
        review = nil; phase = .confirming; problem = nil; retireReads()
        let commands = commands
        task = Task { [weak self] in
            do {
                let current = try await commands.execute(reviewed, confirmAbandon: confirmAbandon)
                self?.result = AnnouncementJobResult(original: reviewed.job, operation: reviewed.operation,
                    observation: current, kind: .confirmed, detail: current.detail)
                self?.remember(current)
            } catch {
                let uncertain: Bool
                if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
                self?.needsRefresh = uncertain
                self?.result = AnnouncementJobResult(original: reviewed.job, operation: reviewed.operation, observation: nil,
                    kind: uncertain ? .uncertain : .notSent, detail: error.localizedDescription)
            }
            // An acknowledgement remains attached to this exact job even after
            // panel closure, room changes, suspension or cancelled waiting.
            self?.finished()
            if self?.shouldObserve == true { self?.requestRead(explicit: false) }
        }
        publish()
    }
    public func cancelReview() {
        guard isEngaged else { return }
        generation &+= 1
        let token = generation, running = task, previous = cancellation, commands = commands
        review = nil; running?.cancel()
        cancellation = Task { [weak self] in
            await previous?.value; await commands.cancel(); await running?.value
            guard let self, self.generation == token else { return }
            self.cancellation = nil
            if self.task == nil { self.phase = .idle }
            self.publish()
            if self.pendingRead { self.startRead() } else { self.scheduleRead() }
        }
        publish()
    }
    private func finished() {
        task = nil; phase = .idle; publish()
        if pendingRead { startRead() } else { scheduleRead() }
    }
    deinit { task?.cancel(); reader?.cancel(); timer?.cancel() }
}
