import Foundation

public struct RemoteResult: Identifiable, Sendable {
    public enum Kind: String, Sendable { case confirmed, partial, uncertain, notSent }
    public let id = UUID()
    public let target: RoomID
    /// A scene is house-wide; `target` only identifies the initiating selection.
    public let scene: String?
    public let destination: String?
    public let title: String
    public let detail: String
    public let kind: Kind

    public init(target: RoomID, scene: String?, title: String, detail: String, kind: Kind,
                destination: String? = nil) {
        self.target = target; self.scene = scene; self.title = title
        self.detail = detail; self.kind = kind; self.destination = destination
    }
}

/// The native screen's state, independent of SwiftUI so its real command and
/// lifecycle paths run in package tests. Selection is a household-qualified
/// room anchor; it follows a coordinator change without retargeting a review.
@MainActor public final class RemoteModel {
    public enum Panel: String, CaseIterable, Sendable { case queue, favorites, sonosPlaylists, lineIn, dj, library, scenes, sleep, schedules }
    public enum ActionPhase: String, Sendable { case idle, preparing, confirming }

    /// A single UI adapter may observe state changes on the main actor. No
    /// UI framework or platform-specific observation runtime enters the kit.
    public var onChange: (@MainActor () -> Void)?

    public private(set) var house: LiveHouseView? { willSet { onChange?() } }
    public private(set) var selectedRoom: RoomID? { willSet { onChange?() } }
    public private(set) var active = false { willSet { onChange?() } }
    public private(set) var findingSpeakers = false { willSet { onChange?() } }
    public private(set) var discoveryReport: SpeakerDiscoveryReport? { willSet { onChange?() } }
    public private(set) var discoveryProblem: String? { willSet { onChange?() } }
    private var discoveryTask: Task<Void, Never>?
    public private(set) var panel: Panel = .queue { willSet { onChange?() } }
    public private(set) var queue: QueuePage? { willSet { onChange?() } }
    public private(set) var queueOffset: UInt32 = 0 { willSet { onChange?() } }
    public private(set) var queueCopy = QueueCopyDraft() { willSet { onChange?() } }
    public private(set) var favorites: [Favorite] = [] { willSet { onChange?() } }
    public private(set) var sonosPlaylists: [SonosPlaylist] = [] { willSet { onChange?() } }
    public private(set) var sonosPlaylistContents: SonosPlaylistContents? { willSet { onChange?() } }
    public private(set) var sonosPlaylistRequest: SonosPlaylistContentsRequest? { willSet { onChange?() } }
    private var expectedSonosMatch: SonosPlaylistItem?
    public private(set) var sonosPlaylistTracks = SonosPlaylistTracksDraft() { willSet { onChange?() } }
    public private(set) var lineInCatalog: LineInCatalog? { willSet { onChange?() } }
    public private(set) var dj: DJStatus? { willSet { onChange?() } }
    public private(set) var moods: [MoodCatalog.Mood] = [] { willSet { onChange?() } }
    public private(set) var hits: [LibraryHit] = [] { willSet { onChange?() } }
    public private(set) var scenes: [Scene] = [] { willSet { onChange?() } }
    public private(set) var scenesObservedAt: Date? { willSet { onChange?() } }
    public private(set) var sceneDraft = SceneDraft() { willSet { onChange?() } }
    public private(set) var sceneDraftReplacing: Scene? { willSet { onChange?() } }
    public private(set) var sceneComposerOpen = false { willSet { onChange?() } }
    public private(set) var sceneCaptureName = "" { willSet { onChange?() } }
    public private(set) var sceneDraftProblem: String? { willSet { onChange?() } }
    public private(set) var sceneMutationReview: SceneMutationReview? { willSet { onChange?() } }
    public private(set) var sceneMutationResult: RemoteSceneMutationResult? { willSet { onChange?() } }
    public private(set) var sceneSourceChoices: SceneSourceChoices? { willSet { onChange?() } }
    public private(set) var sceneChoicesLoading = false { willSet { onChange?() } }
    public private(set) var sceneChoicesProblem: String? { willSet { onChange?() } }
    private var sceneMutationAction = false
    private var sceneChoicesTask: Task<Void, Never>?
    private var sceneChoicesEpoch: UInt64 = 0
    private var sceneChoicesPending: UUID?
    private var sceneChoicesSelection: SceneGroupDraft?
    public private(set) var sleepTimer: SleepTimer? { willSet { onChange?() } }
    /// Nil means unread/failed, not a successful report of no timer.
    public private(set) var sleepObservedAt: Date? { willSet { onChange?() } }
    public private(set) var query = "" { willSet { onChange?() } }
    public private(set) var panelLoading = false { willSet { onChange?() } }
    public private(set) var panelProblem: String? { willSet { onChange?() } }
    public private(set) var review: CommandReview? { willSet { onChange?() } }
    public private(set) var result: RemoteResult? { willSet { onChange?() } }
    public private(set) var actionPhase: ActionPhase = .idle { willSet { onChange?() } }

    public private(set) var schedules: [SavedSchedule] = [] { willSet { onChange?() } }
    public private(set) var schedulesObservedAt: Date? { willSet { onChange?() } }
    public private(set) var scheduleScenes: [Scene] = [] { willSet { onChange?() } }
    public private(set) var scheduleScenesProblem: String? { willSet { onChange?() } }
    public private(set) var scheduleForm = ScheduleForm() { willSet { onChange?() } }
    public private(set) var scheduleFormProblem: String? { willSet { onChange?() } }
    public private(set) var scheduleReview: ScheduleReview? { willSet { onChange?() } }
    public private(set) var scheduleResult: RemoteScheduleResult? { willSet { onChange?() } }
    private var scheduleAction = false
    public private(set) var undoReview: UndoReview? { willSet { onChange?() } }
    public private(set) var undoResult: RemoteUndoResult? { willSet { onChange?() } }
    private var undoAction = false

    public let preferences: DJPreferencesWorkflow
    public let playlistManagement: SonosPlaylistManagementWorkflow
    public let favoriteManagement: FavoriteManagementWorkflow
    public let announcements: AnnouncementJobsModel

    private let client: DaemonClient
    private let live: LiveHouse
    private let commands: CommandReviewSession
    private var observer: Task<Void, Never>?
    private var lifecycle: Task<Void, Never>?
    private var actionTask: Task<Void, Never>?
    private var preparingCommand: NativeCommand?
    private var overviewReviewZone: Zone?
    private var cancellation: Task<Void, Never>?
    private var panelTask: Task<Void, Never>?
    private var epoch: UInt64 = 0
    private var panelEpoch: UInt64 = 0
    private var panelPending = false
    private var catalogPanelPending = false
    private var catalogScenePending: UUID?
    private var stopped = false
    private var choseInitialRoom = false
    private var timelineFrozenAt: Date?

    public var selectedZone: Zone? {
        guard let selectedRoom else { return nil }
        return house?.snapshot?.zones.first { $0.rooms.contains(selectedRoom) }
    }
    public var selectedState: ZoneState? {
        guard let zone = selectedZone else { return nil }
        return house?.snapshot?.states[zone.id]
    }
    /// The selected coordinator can remain current while another room is offline.
    public var selectedPlaybackIsFresh: Bool {
        guard active, let zone = selectedZone else { return false }
        return house?.isFresh(for: zone.id) == true
    }
    public var selectedTimeline: PlaybackTimeline? {
        guard let zone = selectedZone, let state = selectedState,
              let observedAt = house?.snapshot?.stateObservedAt[zone.id] else { return nil }
        return PlaybackTimeline(track: state.track, isPlaying: state.isPlaying && !state.hasPlaybackError, observedAt: observedAt,
                                isFresh: selectedPlaybackIsFresh,
                                allowsSeeking: ["playing", "paused"].contains(state.transportState),
                                frozenAt: timelineFrozenAt)
    }
    public var artworkURL: URL? {
        guard let zone = selectedZone else { return nil }
        return client.artworkURL(in: zone, track: selectedState?.track)
    }
    public var canPrepare: Bool { canSchedule && selectedZone != nil }
    public var canSchedule: Bool { active && !stopped && !preferences.isEngaged && !playlistManagement.isEngaged && !favoriteManagement.isEngaged && !announcements.isEngaged && actionPhase == .idle && review == nil && scheduleReview == nil && undoReview == nil && sceneMutationReview == nil }
    public var canManageSchedules: Bool { canSchedule && panel == .schedules && schedulesObservedAt != nil && !panelLoading }
    public var canManageScenes: Bool { canSchedule && panel == .scenes && scenesObservedAt != nil && !panelLoading }
    public var undoInProgress: Bool { undoAction }

    public init(client: DaemonClient) {
        self.client = client
        live = LiveHouse(client: client)
        commands = CommandReviewSession(client: client)
        preferences = DJPreferencesWorkflow(client: client, commands: commands)
        playlistManagement = SonosPlaylistManagementWorkflow(client: client, commands: commands)
        favoriteManagement = FavoriteManagementWorkflow(client: client, commands: commands)
        announcements = AnnouncementJobsModel(client: client, commands: commands)
        announcements.canBegin = { [weak self] in self?.canSchedule == true }
        announcements.awaitBarrier = { [weak self] in
            let barrier = self?.cancellation
            await barrier?.value
        }
        announcements.onChange = { [weak self] in self?.onChange?() }
        preferences.canBegin = { [weak self] in self?.canSchedule == true }
        preferences.awaitBarrier = { [weak self] in
            let barrier = self?.cancellation
            await barrier?.value
        }
        preferences.onChange = { [weak self] in self?.onChange?() }
        playlistManagement.canBegin = { [weak self] in self?.canSchedule == true }
        playlistManagement.awaitBarrier = { [weak self] in
            let barrier = self?.cancellation
            await barrier?.value
        }
        playlistManagement.onChange = { [weak self] in self?.onChange?() }
        playlistManagement.didChangeCatalog = { [weak self] in
            guard let self else { return }
            if self.panel == .sonosPlaylists {
                // A rename/removal invalidates an open contents title/revision.
                self.invalidatePanel(); self.refreshPanel()
            }
        }
        favoriteManagement.canBegin = { [weak self] in self?.canSchedule == true }
        favoriteManagement.awaitBarrier = { [weak self] in
            let barrier = self?.cancellation
            await barrier?.value
        }
        favoriteManagement.onChange = { [weak self] in self?.onChange?() }
        favoriteManagement.didChangeCatalog = { [weak self] in
            guard let self else { return }
            if self.panel == .favorites || self.panel == .library {
                self.invalidatePanel(); self.refreshPanel()
            }
        }
    }

    public func resume() {
        guard !active && !stopped else { return }
        active = true
        playlistManagement.resume()
        favoriteManagement.resume()
        announcements.resume()
        if observer == nil {
            let stream = live.updates
            observer = Task { [weak self] in
                for await view in stream {
                    guard !Task.isCancelled else { break }
                    self?.receive(view)
                }
            }
        }
        let previous = lifecycle, live = live
        lifecycle = Task { await previous?.value; await live.resume() }
        refreshPanel()
    }

    public func suspend() {
        guard !stopped else { return }
        discoveryTask?.cancel()
        if timelineFrozenAt == nil { timelineFrozenAt = Date() }
        active = false
        preferences.suspend()
        playlistManagement.suspend()
        favoriteManagement.suspend()
        announcements.suspend()
        cancelReview()
        invalidatePanel()
        invalidateSceneChoices()
        let previous = lifecycle, live = live
        lifecycle = Task { await previous?.value; await live.suspend() }
    }

    public func stop() {
        guard !stopped else { return }
        suspend(); stopped = true
        preferences.stop()
        playlistManagement.stop()
        favoriteManagement.stop()
        announcements.stop()
        observer?.cancel(); observer = nil
        let previous = lifecycle, live = live
        lifecycle = Task { await previous?.value; await live.stop() }
    }

    public func playbackOverview() async throws -> PlaybackOverview {
        try await client.playbackOverview()
    }

    /// A stale overview row must not open a different, same-named group.
    public func selectPlaybackGroup(_ group: PlaybackOverview.Group) -> Bool {
        guard canSchedule, let current = house?.snapshot?.zones.first(where: { $0.sameGroup(as: group.zone) }) else {
            return false
        }
        select(current.id)
        return true
    }

    public func select(_ room: RoomID) {
        guard house?.snapshot?.zones.contains(where: { $0.rooms.contains(room) }) == true else { return }
        guard selectedRoom != room else { return }
        playlistManagement.close()
        favoriteManagement.close()
        cancelReview()
        selectedRoom = room; choseInitialRoom = true
        timelineFrozenAt = selectedPlaybackIsFresh ? nil : Date()
        queueOffset = 0
        invalidatePanel(); refreshPanel()
    }

    public func show(_ panel: Panel) {
        guard self.panel != panel else { return }
        if self.panel == .queue { closeQueueCopy() }
        playlistManagement.close()
        favoriteManagement.close()
        if self.panel == .schedules || self.panel == .scenes { cancelReview() }
        if self.panel == .scenes { invalidateSceneChoices() }
        if self.panel == .dj { preferences.suspend() }
        self.panel = panel
        invalidatePanel(); refreshPanel()
    }

    public func refresh() {
        guard active else { return }
        let live = live
        Task { await live.refresh() }
        refreshPanel()
    }

    public func findSpeakers() {
        guard canSchedule, discoveryTask == nil else { return }
        findingSpeakers = true; discoveryReport = nil; discoveryProblem = nil
        let client = client
        discoveryTask = Task { [weak self] in
            defer { self?.discoveryTask = nil; self?.findingSpeakers = false }
            do {
                let report = try await client.findSpeakers()
                try Task.checkCancellation()
                guard let self, self.active else { return }
                self.discoveryReport = report
                self.refresh()
            } catch {
                guard let self, self.active, !Task.isCancelled else { return }
                if let problem = error as? APIProblem {
                    self.discoveryProblem = "\(problem.code) · \(problem.localizedDescription)"
                } else { self.discoveryProblem = error.localizedDescription }
            }
        }
    }

    public func dismissDiscovery() {
        guard !findingSpeakers else { return }
        discoveryReport = nil; discoveryProblem = nil
    }

    public func search(_ text: String) {
        guard active else { return }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.utf8.count <= 512 else { panelProblem = "Keep the search under 512 bytes."; return }
        panel = .library; query = trimmed
        invalidatePanel(); refreshPanel()
    }

    public func readQueueRange(from first: UInt32, through last: UInt32, in zone: Zone,
                               visible page: QueuePage, offset: UInt32) async throws -> QueueSelection {
        let epoch = panelEpoch
        func current() -> Bool {
            active && canPrepare && panel == .queue && !panelLoading && house?.isConnected == true &&
                epoch == panelEpoch && queue == page && queueOffset == offset && selectedZone?.sameGroup(as: zone) == true
        }
        let count = try QueueSelection.rangeCount(from: first, through: last, total: page.total)
        guard current() else { throw ContractError.invalid("Open the current queue before selecting a range.") }
        try Task.checkCancellation()
        let range = try await client.queue(zone, offset: first - 1, limit: count)
        try Task.checkCancellation()
        guard current() else { throw ContractError.invalid("The displayed queue changed. Choose the range again.") }
        return try QueueSelection(range: range, from: first, through: last, in: zone, visible: page, offset: offset)
    }

    public func queuePage(offset: UInt32) {
        guard active else { return }
        panel = .queue; queueOffset = offset
        invalidatePanel(preservingQueueCopy: true); refreshPanel()
    }

    public func addQueueCopy(_ item: QueueItem, from page: QueuePage, in expectedZone: Zone) {
        guard canPrepare && panel == .queue && !panelLoading && house?.isConnected == true,
              queue == page, let zone = selectedZone, expectedZone.sameGroup(as: zone) else { return }
        do {
            try queueCopy.append(item, from: page, in: zone, offset: queueOffset)
            panelProblem = nil
        } catch { panelProblem = error.localizedDescription }
    }

    public func addQueueCopy(_ selected: QueueSearchSelection) {
        guard canPrepare && panel == .queue && !panelLoading && house?.isConnected == true,
              selectedZone?.sameGroup(as: selected.zone) == true else { return }
        do { try queueCopy.append(selected); panelProblem = nil }
        catch { panelProblem = error.localizedDescription }
    }

    public func changeQueueCopy(_ choice: UUID, selection: UUID, move: Int? = nil, repeatEntry: Bool = false) {
        guard canPrepare && panel == .queue && !panelLoading, queueCopy.id == selection else { return }
        do {
            if let move { try queueCopy.move(choice, by: move) }
            else if repeatEntry { try queueCopy.repeatChoice(choice) }
            else { try queueCopy.remove(choice) }
            panelProblem = nil
        } catch { panelProblem = error.localizedDescription }
    }

    public func changeQueueCopyDestination(_ value: String, selection: UUID) {
        guard canPrepare && panel == .queue && !panelLoading, queueCopy.id == selection else { return }
        queueCopy.setDestination(value); panelProblem = nil
    }

    public func closeQueueCopy() {
        queueCopy.clear()
        if actionPhase != .confirming, let command = review?.command ?? preparingCommand,
           case .queueSelection = command { cancelReview() }
    }

    public func prepareQueueCopy(_ action: SonosPlaylistAction, selection: UUID, in expectedZone: Zone) {
        guard canPrepare && panel == .queue && !panelLoading && panelProblem == nil,
              house?.isConnected == true, queueCopy.id == selection,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              queueCopy.zone?.sameGroup(as: zone) == true else { return }
        do { prepare(.queueSelection(try QueueCopySelection(queueCopy, action: action)), in: zone) }
        catch { panelProblem = error.localizedDescription }
    }

    /// Browse a native saved queue without selecting it for playback. Navigation
    /// uses the existing single panel-read lane and its cancellation fences.
    public func openSonosPlaylist(_ playlist: SonosPlaylist, in expectedZone: Zone) {
        guard active && !stopped && panel == .sonosPlaylists && !panelLoading,
              sonosPlaylists.contains(where: { $0.sameSelection(as: playlist) }),
              let zone = selectedZone, expectedZone.sameGroup(as: zone) else { return }
        do {
            let request = try SonosPlaylistContentsRequest(playlist: playlist, in: zone)
            invalidatePanel(); sonosPlaylistRequest = request; refreshPanel()
        } catch { panelProblem = error.localizedDescription }
    }

    public func sonosPlaylistPage(offset: UInt32) {
        guard active && !stopped && panel == .sonosPlaylists && !panelLoading,
              let before = sonosPlaylistRequest, let page = sonosPlaylistContents,
              offset == 0 || offset == page.nextOffset,
              let zone = selectedZone, before.zone.sameGroup(as: zone) else { return }
        do {
            let request = try SonosPlaylistContentsRequest(playlist: page.playlist, in: zone,
                offset: offset, expectedRevision: page.revision)
            invalidatePanel(preservingSonosTracks: true); sonosPlaylistRequest = request; refreshPanel()
        } catch { panelProblem = error.localizedDescription }
    }

    public func findSonosPlaylistTracks(_ query: String, offset: UInt32, page: SonosPlaylistContents,
                                        request: SonosPlaylistContentsRequest) async throws -> SonosPlaylistSearchPage {
        guard active && !stopped && panel == .sonosPlaylists && !panelLoading,
              sonosPlaylistContents == page, sonosPlaylistRequest == request else { throw CancellationError() }
        let epoch = panelEpoch
        let result = try await client.searchSonosPlaylist(page, from: request, query: query, offset: offset)
        guard active && !stopped && panelEpoch == epoch, sonosPlaylistContents == page,
              sonosPlaylistRequest == request else { throw CancellationError() }
        return result
    }

    public func openSonosPlaylistMatch(_ item: SonosPlaylistItem, in result: SonosPlaylistSearchPage,
                                       from request: SonosPlaylistContentsRequest) {
        guard active && !stopped && panel == .sonosPlaylists && !panelLoading,
              sonosPlaylistRequest == request, let page = sonosPlaylistContents,
              result.playlist.sameSelection(as: page.playlist), result.revision.utf8.elementsEqual(page.revision.utf8),
              result.total == page.total, result.zone.utf8.elementsEqual(page.zone.utf8), item.position > 0,
              result.items.contains(where: { SonosPlaylistTracksDraft.sameOccurrence(item, $0) }),
              let zone = selectedZone, request.zone.sameGroup(as: zone) else { return }
        do {
            let destination = try SonosPlaylistContentsRequest(playlist: page.playlist, in: zone,
                offset: item.position - 1, expectedRevision: page.revision)
            invalidatePanel(preservingSonosTracks: true)
            expectedSonosMatch = item; sonosPlaylistRequest = destination; refreshPanel()
        } catch { panelProblem = error.localizedDescription }
    }

    public func closeSonosPlaylist() {
        guard active && !stopped && panel == .sonosPlaylists else { return }
        invalidatePanel(); refreshPanel()
    }

    public func refreshSonosPlaylists() {
        guard active && !stopped && panel == .sonosPlaylists else { return }
        let request = sonosPlaylistRequest.flatMap { try? SonosPlaylistContentsRequest(playlist: $0.playlist, in: $0.zone) }
        invalidatePanel(); sonosPlaylistRequest = request; refreshPanel()
    }

    public func prepareSonosPlaylist(_ playlist: SonosPlaylist, in expectedZone: Zone, action: SonosPlaylistAction) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              sonosPlaylists.contains(where: { $0.sameSelection(as: playlist) })
                || sonosPlaylistContents?.playlist.sameSelection(as: playlist) == true else { return }
        do { prepare(.sonosPlaylist(try SonosPlaylistSelection(playlist, in: zone, action: action)), in: zone) }
        catch { panelProblem = error.localizedDescription }
    }

    public func addSonosPlaylistTrack(_ item: SonosPlaylistItem, from page: SonosPlaylistContents,
                                     request: SonosPlaylistContentsRequest, in expectedZone: Zone) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              sonosPlaylistRequest == request, sonosPlaylistContents == page else { return }
        do { try sonosPlaylistTracks.append(item, from: page, request: request) }
        catch { panelProblem = error.localizedDescription }
    }

    public func changeSonosPlaylistTrack(_ choice: UUID, selection: UUID, move: Int? = nil, repeatEntry: Bool = false) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              sonosPlaylistTracks.id == selection else { return }
        do {
            if let move { try sonosPlaylistTracks.move(choice, by: move) }
            else if repeatEntry { try sonosPlaylistTracks.repeatChoice(choice) }
            else { try sonosPlaylistTracks.remove(choice) }
        } catch { panelProblem = error.localizedDescription }
    }

    public func clearSonosPlaylistTracks(_ selection: UUID) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading,
              sonosPlaylistTracks.id == selection else { return }
        sonosPlaylistTracks.clear()
    }

    public func changeSonosPlaylistDestination(_ value: String, selection: UUID) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading,
              sonosPlaylistRequest != nil && sonosPlaylistContents != nil,
              sonosPlaylistTracks.id == selection else { return }
        sonosPlaylistTracks.setDestination(value); panelProblem = nil
    }

    public func prepareSonosPlaylistTracks(_ action: SonosPlaylistAction, selection: UUID, in expectedZone: Zone) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              let request = sonosPlaylistRequest, let page = sonosPlaylistContents,
              sonosPlaylistTracks.isCurrent(selection, page: page, request: request) else { return }
        do {
            let target = sonosPlaylistTracks.target.trimmingCharacters(in: .whitespacesAndNewlines)
            prepare(.sonosPlaylistTracks(try SonosPlaylistTracksSelection(sonosPlaylistTracks,
                action: action, target: target.isEmpty ? nil : target)), in: zone)
        }
        catch { panelProblem = error.localizedDescription }
    }

    /// Import native occurrence evidence into the ordinary scene composer.
    /// Resolving a room set creates explicit groups; it never sends playback.
    public func beginNativeTrackScene(selection: UUID, in expectedZone: Zone) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              let request = sonosPlaylistRequest, let page = sonosPlaylistContents,
              sonosPlaylistTracks.isCurrent(selection, page: page, request: request) else { return }
        do {
            let target = sonosPlaylistTracks.target.trimmingCharacters(in: .whitespacesAndNewlines)
            let source = try SonosPlaylistTracksSelection(sonosPlaylistTracks,
                action: .play, target: target.isEmpty ? nil : target)
            actionPhase = .preparing
            let token = epoch, client = client, barrier = cancellation
            actionTask = Task { [weak self] in
                defer { self?.actionFinished() }
                do {
                    await barrier?.value
                    try Task.checkCancellation()
                    let destinations = try await client.nativeSceneDestinations(source)
                    let draft = try SceneDraft(nativeSelection: source, destinations: destinations)
                    guard let self, self.active, self.epoch == token, !Task.isCancelled,
                          self.sonosPlaylistTracks.id == selection,
                          self.selectedZone?.sameGroup(as: zone) == true else { return }
                    self.sceneDraft = draft; self.sceneDraftReplacing = nil
                    self.sceneComposerOpen = true; self.sceneDraftProblem = nil
                    self.invalidateSceneChoices()
                    self.show(.scenes)
                } catch {
                    if let self, self.epoch == token && !Task.isCancelled {
                        self.panelProblem = error.localizedDescription
                    }
                }
            }
        } catch { panelProblem = error.localizedDescription }
    }

    public func openPlaylistSave() {
        guard canPrepare && panel == .queue && !panelLoading, let zone = selectedZone else { return }
        playlistManagement.openSave(in: zone)
    }

    @discardableResult public func openPlaylistCreate(_ tracks: CachedTrackDraft, in expectedZone: Zone) -> Bool {
        guard canPrepare && panel == .library, let zone = selectedZone,
              Announcement.sameGroup(expectedZone, zone) else { return false }
        return playlistManagement.openCreate(tracks, in: zone)
    }

    public func openPlaylistManagement(_ playlist: SonosPlaylist, in expectedZone: Zone, removing: Bool) {
        guard canPrepare && panel == .sonosPlaylists && !panelLoading && panelProblem == nil,
              let zone = selectedZone, Announcement.sameGroup(expectedZone, zone),
              sonosPlaylists.contains(where: { $0.sameSelection(as: playlist) })
                || sonosPlaylistContents?.playlist.sameSelection(as: playlist) == true else { return }
        if removing { playlistManagement.openRemove(playlist, in: zone) }
        else { playlistManagement.openRename(playlist, in: zone) }
    }

    public func openFavoriteSave(in expectedZone: Zone) {
        guard canPrepare && panel == .favorites && !panelLoading,
              let zone = selectedZone, expectedZone.sameGroup(as: zone) else { return }
        favoriteManagement.openSave(in: zone)
    }

    public func openFavoriteManagement(_ favorite: Favorite, in expectedZone: Zone, removing: Bool) {
        guard canPrepare && panel == .favorites && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              favorites.contains(where: { $0.sameSelection(as: favorite) }) else { return }
        if removing { favoriteManagement.openRemove(favorite, in: zone) }
        else { favoriteManagement.openRename(favorite, in: zone) }
    }

    public func prepareLineIn(_ source: LineInSource, in expectedZone: Zone) {
        guard canPrepare && panel == .lineIn && !panelLoading && panelProblem == nil,
              let zone = selectedZone, expectedZone.sameGroup(as: zone),
              lineInCatalog?.sources.contains(where: { $0.sameSelection(as: source) }) == true else { return }
        do { prepare(.lineIn(try LineInSelection(source, in: zone)), in: zone) }
        catch { panelProblem = error.localizedDescription }
    }

    /// Every visible command enters this path; changing a slider does not send
    /// anything. A new review is based on fresh reads, not the cached display.
    public func prepare(_ command: NativeCommand, in expectedZone: Zone? = nil) {
        if case .announceJob = command, !announcements.canStart { return }
        guard canPrepare, let zone = selectedZone, expectedZone.map({ $0.sameGroup(as: zone) }) != false else { return }
        prepare(command, in: zone, overview: nil)
    }

    /// Overview actions belong to their own group, independently of which
    /// room the listener has open or which other room reads are still pending.
    public func preparePlayback(_ group: PlaybackOverview.Group) {
        guard canSchedule, let command = group.transportCommand else { return }
        overviewReviewZone = group.zone
        prepare(command, in: group.zone, overview: group)
    }

    private func prepare(_ command: NativeCommand, in zone: Zone, overview: PlaybackOverview.Group?) {
        let target = RoomID(household: zone.household, room: command.room ?? zone.coordinatorRoom)
        actionPhase = .preparing; preparingCommand = command
        let token = epoch, barrier = cancellation, commands = commands
        actionTask = Task { [weak self] in
            defer { self?.actionFinished() }
            await barrier?.value
            do {
                try Task.checkCancellation()
                let review = try await commands.prepare(command, in: zone, overview: overview)
                guard let self, self.epoch == token && self.active && !Task.isCancelled else { return }
                self.review = review
            } catch {
                if let self, self.epoch == token && !Task.isCancelled {
                    self.result = RemoteResult(target: target, scene: command.savedScene?.name, title: "Nothing sent", detail: error.localizedDescription, kind: .notSent,
                                               destination: command.destinationSummary)
                }
            }
        }
    }

    public func confirm(_ id: UUID) {
        guard active, actionPhase == .idle, let reviewed = review, reviewed.id == id else { return }
        overviewReviewZone = nil
        review = nil; actionPhase = .confirming
        if case .sonosPlaylistTracks = reviewed.command { sonosPlaylistTracks.clear() }
        if case .queueSelection = reviewed.command { queueCopy.clear() }
        if case .announceJob(let announcement) = reviewed.command { announcements.starting(announcement) }
        let target = RoomID(household: reviewed.zone.household, room: reviewed.command.room ?? reviewed.zone.coordinatorRoom)
        let commands = commands
        actionTask = Task { [weak self] in
            do {
                let receipt = try await commands.execute(reviewed)
                if case .announceJob(let announcement) = reviewed.command, let job = receipt.announcementJob {
                    self?.announcements.admitted(job, for: announcement)
                }
                self?.result = RemoteResult(target: target, scene: reviewed.command.savedScene?.name, title: receipt.title, detail: receipt.detail,
                                            kind: receipt.partial ? .partial : .confirmed,
                                            destination: reviewed.command.destinationSummary)
            } catch {
                let uncertain: Bool
                if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
                if case .announceJob(let announcement) = reviewed.command {
                    self?.announcements.admissionFailed(error, for: announcement)
                }
                self?.result = RemoteResult(target: target, scene: reviewed.command.savedScene?.name,
                                            title: uncertain ? "Outcome uncertain — not repeated" : "Nothing sent",
                                            detail: error.localizedDescription, kind: uncertain ? .uncertain : .notSent,
                                            destination: reviewed.command.destinationSummary)
            }
            // A late acknowledgement stays attributed to its original room,
            // even after selection or lifecycle changes. Refresh is not an ACK.
            self?.actionFinished()
            self?.refresh()
        }
    }

    public func cancelReview() {
        preferences.cancel()
        playlistManagement.cancel()
        favoriteManagement.cancel()
        announcements.cancelReview()
        epoch &+= 1; review = nil; preparingCommand = nil; overviewReviewZone = nil
        scheduleReview = nil; undoReview = nil; sceneMutationReview = nil
        actionTask?.cancel()
        let previous = cancellation, commands = commands
        cancellation = Task { await previous?.value; await commands.cancel() }
        // The busy slot stays occupied until the cancelled I/O drains.
    }

    public func dismissResult() { result = nil }

    private func actionFinished() {
        if review == nil { overviewReviewZone = nil }
        actionTask = nil; preparingCommand = nil; scheduleAction = false; undoAction = false; sceneMutationAction = false; actionPhase = .idle
    }

    private func receive(_ value: LiveHouseView) {
        guard !stopped else { return }
        let oldZone = selectedZone
        let previous = house
        house = value
        if value.isConnected != previous?.isConnected || value.panelRevision != (previous?.panelRevision ?? 0) {
            closeQueueCopy()
        }
        if !choseInitialRoom, let first = value.snapshot?.zones.first {
            choseInitialRoom = true; selectedRoom = first.id
        }
        let newZone = selectedZone
        if let expected = overviewReviewZone, let snapshot = value.snapshot,
           !snapshot.zones.contains(where: { $0.sameGroup(as: expected) }) { cancelReview() }
        if actionPhase != .confirming, let review,
           review.playlistDestinations.contains(where: { destination in
               value.snapshot?.zones.contains(where: { $0.sameGroup(as: destination.zone) }) != true
           }) { cancelReview() }
        observeCatalogs(value.catalogs, since: previous?.catalogs ?? .init())
        let layoutChanged = oldZone.map { old in newZone.map { !old.sameGroup(as: $0) } ?? true } ?? (newZone != nil)
        if selectedPlaybackIsFresh { timelineFrozenAt = nil }
        else if layoutChanged || timelineFrozenAt == nil { timelineFrozenAt = Date() }
        if layoutChanged {
            // A grouping command can emit its topology event before its HTTP
            // acknowledgement. Do not cancel that very write on its own event.
            // Explicit selection changes and suspension still cancel requests.
            if playlistManagement.phase != .confirming { playlistManagement.cancel() }
            if favoriteManagement.phase != .confirming { favoriteManagement.cancel() }
            if overviewReviewZone == nil && !preferences.isEngaged && !playlistManagement.isEngaged && !favoriteManagement.isEngaged && !announcements.isEngaged && actionPhase != .confirming && !scheduleAction && scheduleReview == nil && !undoAction && undoReview == nil && !sceneMutationAction && sceneMutationReview == nil { cancelReview() }
            queueOffset = 0
            invalidatePanel(); refreshPanel()
        } else if active && value.panelRevision != (previous?.panelRevision ?? 0) {
            // Store changes and reconnect/reset need a panel read even without
            // a selected room. Preserve drafts, reviews and attributed results.
            refreshPanel()
        } else if active, let zone = newZone,
                  value.hasNewPlaybackObservation(for: zone.id, since: previous) {
            if panel == .queue || panel == .dj || panel == .sleep { refreshPanel() }
        }
        if active && value.catalogReadRevision != (previous?.catalogReadRevision ?? 0) {
            if catalogPanelPending { refreshPanel() }
            if let group = catalogScenePending {
                catalogScenePending = nil; loadSceneChoices(for: group)
            }
        }
    }

    private func observeCatalogs(_ current: NativeCatalogRevisions, since previous: NativeCatalogRevisions) {
        guard active else { return }
        playlistManagement.observeCatalogs(current, since: previous)
        favoriteManagement.observeCatalogs(current, since: previous)
        if let zone = selectedZone {
            let favoritesChanged = current.favoritesChanged(in: zone.household, since: previous)
            let playlistsChanged = current.playlistsChanged(in: zone.household, since: previous)
            if actionPhase != .confirming, let command = review?.command ?? preparingCommand {
                let obsolete: Bool
                switch command {
                case .playFavorite, .queueFavorite: obsolete = favoritesChanged
                case .sonosPlaylist, .sonosPlaylistTracks: obsolete = playlistsChanged
                default: obsolete = false
                }
                if obsolete { cancelReview() }
            }
            if favoritesChanged && (panel == .favorites || panel == .library) ||
               playlistsChanged && panel == .sonosPlaylists {
                // Retire the old read immediately; only the coalesced deadline
                // starts a replacement. Closed and unrelated panels stay lazy.
                invalidatePanel(); catalogPanelPending = true
            }
        }
        if let group = sceneChoicesSelection, group.source == .favorite,
           let household = group.coordinator?.household,
           current.favoritesChanged(in: household, since: previous) {
            invalidateSceneChoices()
            if sceneComposerOpen && panel == .scenes { catalogScenePending = group.id }
        }
    }

    private func invalidatePanel(preservingSonosTracks: Bool = false, preservingQueueCopy: Bool = false) {
        if !preservingSonosTracks { sonosPlaylistTracks.clear() }
        if !preservingQueueCopy { queueCopy.clear() }
        panelEpoch &+= 1
        panelTask?.cancel(); panelPending = false; catalogPanelPending = false
        queue = nil; favorites = []; dj = nil; moods = []; hits = []; scenes = []; scenesObservedAt = nil; sleepTimer = nil; sleepObservedAt = nil
        sonosPlaylists = []; sonosPlaylistContents = nil; sonosPlaylistRequest = nil; expectedSonosMatch = nil
        lineInCatalog = nil
        schedules = []; schedulesObservedAt = nil; scheduleScenes = []; scheduleScenesProblem = nil
        panelProblem = nil
        // Keep a cancelled request's slot until it drains, including a
        // transport that ignores cancellation. Never publish its stale data.
        if panelTask == nil { panelLoading = false }
    }

    public func refreshPanel() {
        guard active else { return }
        guard !stopped && (panel == .schedules || panel == .scenes || selectedZone != nil) else { return }
        catalogPanelPending = false; panelPending = true
        startPanelRead()
    }

    private func startPanelRead() {
        guard active && !stopped && panelPending && panelTask == nil,
              panel == .schedules || panel == .scenes || selectedZone != nil else { return }
        let zone = selectedZone
        panelPending = false; panelLoading = true; panelProblem = nil
        let token = panelEpoch, panel = panel, offset = queueOffset, query = query, client = client
        let sonosRequest = sonosPlaylistRequest, expectedMatch = expectedSonosMatch
        panelTask = Task { [weak self] in
            do {
                let answer: PanelAnswer
                if panel == .schedules {
                    let values = try await client.schedules()
                    do {
                        answer = .schedules(values, try await client.scenes(), nil)
                    } catch {
                        try Task.checkCancellation()
                        answer = .schedules(values, [], "Scene catalog unavailable: " + error.localizedDescription)
                    }
                } else if panel == .scenes {
                    answer = .scenes(try await client.scenes())
                } else if let zone {
                    switch panel {
                    case .schedules: throw ContractError.invalid("The schedule read was not selected.")
                    case .queue: answer = .queue(try await client.queue(zone, offset: offset))
                    case .favorites: answer = .favorites(try await client.favorites(zone))
                    case .lineIn: answer = .lineIn(try await client.lineInSources(zone))
                    case .sonosPlaylists:
                        if let sonosRequest {
                            guard sonosRequest.zone.sameGroup(as: zone) else { throw ContractError.invalid("The saved playlist’s group changed.") }
                            answer = .sonosContents(try await client.sonosPlaylistContents(sonosRequest))
                        } else { answer = .sonosPlaylists(try await client.sonosPlaylists(zone)) }
                    case .scenes: answer = .scenes(try await client.scenes())
                    case .sleep: answer = .sleep(try await client.sleepTimer(zone))
                    case .dj:
                        let status = try await client.dj(zone)
                        do {
                            let moods = try await client.get(MoodCatalog.self, ["dj", "moods"], query: [URLQueryItem(name: "zone", value: zone.id.address)])
                            answer = .dj(status, moods.moods, nil)
                        } catch {
                            try Task.checkCancellation()
                            answer = .dj(status, [], "Mood catalog unavailable: " + error.localizedDescription)
                        }
                    case .library: answer = .library(query.isEmpty ? [] : try await client.search(query, in: zone))
                    }
                } else { throw ContractError.invalid("Select a room for this panel.") }
                try Task.checkCancellation()
                if let self, self.active && self.panelEpoch == token {
                    switch answer {
                    case .schedules(let values, let scenes, let problem):
                        self.schedules = values; self.schedulesObservedAt = Date()
                        self.scheduleScenes = scenes; self.scheduleScenesProblem = problem
                    case .queue(let value):
                        self.queue = value
                        if !self.queueCopy.isEmpty, let zone {
                            do {
                                try self.queueCopy.observe(value, in: zone, offset: offset)
                                if self.queueCopy.isEmpty {
                                    self.closeQueueCopy()
                                    self.panelProblem = "The source queue changed. Choose the tracks to copy again."
                                }
                            } catch {
                                self.closeQueueCopy(); self.panelProblem = error.localizedDescription
                            }
                        }
                    case .favorites(let value): self.favorites = value
                    case .sonosPlaylists(let value): self.sonosPlaylists = value
                    case .sonosContents(let value):
                        guard let sonosRequest else { throw ContractError.invalid("The saved playlist read has no source observation.") }
                        if let expectedMatch {
                            guard let first = value.items.first, SonosPlaylistTracksDraft.sameOccurrence(first, expectedMatch) else {
                                throw ContractError.invalid("The saved playlist entry changed. Read the playlist and search again.")
                            }
                        }
                        try self.sonosPlaylistTracks.observe(value, request: sonosRequest)
                        self.sonosPlaylistContents = value
                    case .lineIn(let value): self.lineInCatalog = value
                    case .scenes(let value): self.scenes = value; self.scenesObservedAt = Date()
                    case .sleep(let value): self.sleepTimer = value; self.sleepObservedAt = Date()
                    case .dj(let value, let moods, let problem): self.dj = value; self.moods = moods; self.panelProblem = problem
                    case .library(let value): self.hits = value
                    }
                }
            } catch {
                if let self, self.active && self.panelEpoch == token && !Task.isCancelled {
                    self.queue = nil; self.favorites = []; self.dj = nil; self.moods = []; self.hits = []; self.scenes = []; self.scenesObservedAt = nil; self.sleepTimer = nil; self.sleepObservedAt = nil
                    self.sonosPlaylists = []; self.sonosPlaylistContents = nil; self.sonosPlaylistTracks.clear()
                    self.closeQueueCopy()
                    self.lineInCatalog = nil
                    self.schedules = []; self.schedulesObservedAt = nil
                    self.scheduleScenes = []; self.scheduleScenesProblem = nil
                    self.panelProblem = error.localizedDescription
                }
            }
            self?.panelTask = nil; self?.panelLoading = false
            self?.startPanelRead()
        }
    }

    /// Edits only the unsent form. Selection and refresh never rewrite it.
    public func updateScheduleForm(_ value: ScheduleForm) {
        guard active && !stopped && !preferences.isEngaged && !playlistManagement.isEngaged && !favoriteManagement.isEngaged && !announcements.isEngaged && actionPhase == .idle && review == nil && undoReview == nil && sceneMutationReview == nil else { return }
        if scheduleReview != nil { cancelReview() }
        scheduleForm = value; scheduleFormProblem = nil
    }

    public func prepareScheduleDraft() {
        guard canManageSchedules else { return }
        do {
            let draft = try scheduleForm.draft(zones: house?.snapshot?.zones ?? [], scenes: scheduleScenes)
            scheduleFormProblem = nil
            prepareSchedule(.add(draft))
        } catch { scheduleFormProblem = error.localizedDescription }
    }

    public func prepareSchedule(_ command: ScheduleCommand) {
        guard canManageSchedules else { return }
        if case .change(let expected, _) = command {
            guard schedules.contains(where: { expected.sameDefinition(as: $0) }) else {
                scheduleFormProblem = "This schedule is not in the current list. Refresh schedules."
                return
            }
        }
        actionPhase = .preparing; scheduleAction = true
        let token = epoch, barrier = cancellation, commands = commands
        actionTask = Task { [weak self] in
            defer { self?.actionFinished() }
            await barrier?.value
            do {
                try Task.checkCancellation()
                let observed = try await commands.prepare(command)
                guard let self, self.active && self.epoch == token && !Task.isCancelled else { return }
                self.scheduleReview = observed
            } catch {
                if let self, self.epoch == token && !Task.isCancelled {
                    self.scheduleResult = RemoteScheduleResult(command: command, receipt: nil, title: "Nothing sent",
                        detail: error.localizedDescription, kind: .notSent)
                }
            }
        }
    }

    public func confirmSchedule(_ id: UUID) {
        guard active, actionPhase == .idle, let reviewed = scheduleReview, reviewed.id == id else { return }
        scheduleReview = nil; actionPhase = .confirming; scheduleAction = true
        let commands = commands
        actionTask = Task { [weak self] in
            do {
                let receipt = try await commands.execute(reviewed)
                self?.scheduleResult = RemoteScheduleResult(command: reviewed.command, receipt: receipt,
                    title: receipt.title, detail: receipt.detail, kind: .confirmed)
            } catch {
                let uncertain: Bool
                if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
                self?.scheduleResult = RemoteScheduleResult(command: reviewed.command, receipt: nil,
                    title: uncertain ? "Schedule outcome uncertain — not repeated" : "Nothing sent",
                    detail: error.localizedDescription, kind: uncertain ? .uncertain : .notSent)
            }
            self?.actionFinished()
            self?.refreshPanel()
        }
    }

    public func dismissScheduleResult() { scheduleResult = nil }

    public func updateSceneCaptureName(_ value: String) {
        guard canSchedule else { return }
        sceneCaptureName = value; sceneDraftProblem = nil
    }

    /// Starts explicit new authoring, never an editable copy of a captured DTO.
    public func beginSceneDraft(replacing scene: Scene? = nil) {
        guard canManageScenes else { return }
        var draft = SceneDraft(); draft.name = scene?.name ?? ""
        sceneDraft = draft; sceneDraftReplacing = scene
        sceneComposerOpen = true; sceneDraftProblem = nil
        invalidateSceneChoices()
    }

    public func editSceneDraft(_ scene: Scene) {
        guard canManageScenes else { return }
        guard scenes.contains(scene) else {
            sceneDraftProblem = "This saved scene is no longer in the current list. Refresh scenes."
            return
        }
        actionPhase = .preparing; sceneMutationAction = true
        let token = epoch, client = client, barrier = cancellation
        actionTask = Task { [weak self] in
            defer { self?.actionFinished() }
            do {
                await barrier?.value
                try Task.checkCancellation()
                let draft = try await client.editingDraft(for: scene)
                guard let self, self.active && self.epoch == token && !Task.isCancelled else { return }
                self.sceneDraft = draft; self.sceneDraftReplacing = scene
                self.sceneComposerOpen = true; self.sceneDraftProblem = nil
                self.invalidateSceneChoices()
            } catch {
                if let self, self.epoch == token && !Task.isCancelled {
                    self.sceneDraftProblem = error.localizedDescription
                }
            }
        }
    }

    public func openSceneDraft() {
        guard canSchedule else { return }
        sceneComposerOpen = true
    }

    public func closeSceneDraft() {
        guard canSchedule else { return }
        sceneComposerOpen = false; invalidateSceneChoices()
    }

    public func updateSceneDraft(_ value: SceneDraft) {
        guard canSchedule else { return }
        sceneDraft = value; sceneDraftProblem = nil
        if let selected = sceneChoicesSelection,
           !value.groups.contains(where: { $0.id == selected.id && $0.coordinator == selected.coordinator && $0.source == selected.source }) {
            invalidateSceneChoices()
        }
    }

    public func prepareSceneCapture(replacing scene: Scene? = nil) {
        guard canManageScenes else { return }
        do {
            let name = try SceneName.validated(sceneCaptureName)
            let previous = try scene ?? sceneReplacement(named: name)
            sceneDraftProblem = nil
            prepareSceneMutation(.capture(name: name, replacing: previous))
        } catch { sceneDraftProblem = error.localizedDescription }
    }

    public func prepareSceneDraft() {
        guard canManageScenes else { return }
        do {
            let name = try SceneName.validated(sceneDraft.name)
            let definition = try sceneDraft.definition(zones: house?.snapshot?.zones ?? [])
            let previous = if let original = sceneDraftReplacing, SceneName.key(original.name) == SceneName.key(name) {
                original
            } else { try sceneReplacement(named: name) }
            sceneDraftProblem = nil
            prepareSceneMutation(.save(name: name, definition: definition, replacing: previous))
        } catch { sceneDraftProblem = error.localizedDescription }
    }

    public func prepareSceneDelete(_ scene: Scene) {
        guard canManageScenes else { return }
        guard scenes.contains(scene) else {
            sceneDraftProblem = "This saved scene is no longer in the current list. Refresh scenes."
            return
        }
        prepareSceneMutation(.delete(scene))
    }

    private func sceneReplacement(named name: String) throws -> Scene? {
        let matches = scenes.filter { SceneName.key($0.name) == SceneName.key(name) }
        guard matches.count <= 1 else { throw ContractError.invalid("This scene name is ambiguous. Refresh scenes.") }
        return matches.first
    }

    private func prepareSceneMutation(_ command: SceneMutation) {
        guard canManageScenes else { return }
        actionPhase = .preparing; sceneMutationAction = true
        let token = epoch, barrier = cancellation, commands = commands
        actionTask = Task { [weak self] in
            defer { self?.actionFinished() }
            await barrier?.value
            do {
                try Task.checkCancellation()
                let review = try await commands.prepare(command)
                guard let self, self.active && self.epoch == token && !Task.isCancelled else { return }
                self.sceneMutationReview = review
            } catch {
                if let self, self.epoch == token && !Task.isCancelled {
                    self.sceneMutationResult = RemoteSceneMutationResult(command: command, receipt: nil,
                        title: "Nothing sent", detail: error.localizedDescription, kind: .notSent)
                }
            }
        }
    }

    public func confirmSceneMutation(_ id: UUID) {
        guard active, actionPhase == .idle, let reviewed = sceneMutationReview, reviewed.id == id else { return }
        sceneMutationReview = nil; actionPhase = .confirming; sceneMutationAction = true
        let commands = commands
        actionTask = Task { [weak self] in
            do {
                let receipt = try await commands.execute(reviewed)
                self?.sceneMutationResult = RemoteSceneMutationResult(command: reviewed.command, receipt: receipt,
                    title: receipt.title, detail: receipt.detail, kind: .confirmed)
                if case .save = reviewed.command { self?.sceneComposerOpen = false }
            } catch {
                let uncertain: Bool
                if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
                self?.sceneMutationResult = RemoteSceneMutationResult(command: reviewed.command, receipt: nil,
                    title: uncertain ? "Scene outcome uncertain — not repeated" :
                        ((error as? APIProblem)?.code == "CONFIG_CHANGED" ? "Scene changed — review again" : "Nothing sent"),
                    detail: error.localizedDescription, kind: uncertain ? .uncertain : .notSent)
            }
            // A late result stays with the original stored scene, even after
            // suspension, switching panels, or choosing another listening room.
            self?.actionFinished()
            self?.refreshPanel()
        }
    }

    public func cancelSceneMutationReview() {
        guard sceneMutationReview != nil || sceneMutationAction else { return }
        cancelReview()
    }

    public func dismissSceneMutationResult() { sceneMutationResult = nil }

    /// Read choices for the visible group only. A late reply can never supply
    /// favorites or moods for a different household or a changed source kind.
    public func loadSceneChoices(for id: UUID) {
        guard active && !stopped && panel == .scenes,
              let group = sceneDraft.groups.first(where: { $0.id == id }), group.coordinator != nil,
              group.source == .favorite || group.source == .dj || group.source == .lineIn else {
            invalidateSceneChoices(); return
        }
        invalidateSceneChoices()
        sceneChoicesSelection = group; sceneChoicesPending = id
        startSceneChoicesRead()
    }

    private func invalidateSceneChoices() {
        sceneChoicesEpoch &+= 1; sceneChoicesTask?.cancel(); sceneChoicesPending = nil; catalogScenePending = nil
        sceneChoicesSelection = nil; sceneSourceChoices = nil; sceneChoicesProblem = nil
        if sceneChoicesTask == nil { sceneChoicesLoading = false }
    }

    private func startSceneChoicesRead() {
        guard active && !stopped && panel == .scenes, sceneChoicesTask == nil,
              let id = sceneChoicesPending,
              let group = sceneDraft.groups.first(where: { $0.id == id }), let coordinator = group.coordinator else { return }
        sceneChoicesPending = nil; sceneChoicesLoading = true
        let token = sceneChoicesEpoch, client = client
        sceneChoicesTask = Task { [weak self] in
            do {
                let favorites = group.source == .favorite ? try await client.sceneFavorites(coordinator: coordinator.address) : []
                let moods = group.source == .dj ? try await client.sceneMoods(coordinator: coordinator.address) : []
                let inputs = group.source == .lineIn ? try await client.sceneLineInSources(coordinator: coordinator.address) : nil
                try Task.checkCancellation()
                if let self, self.active && self.sceneChoicesEpoch == token,
                   self.sceneDraft.groups.contains(where: { $0.id == id && $0.coordinator == coordinator && $0.source == group.source }) {
                    self.sceneSourceChoices = SceneSourceChoices(groupID: id, coordinator: coordinator, source: group.source,
                                                                favorites: favorites, moods: moods, lineIn: inputs)
                }
            } catch {
                if let self, self.active && self.sceneChoicesEpoch == token && !Task.isCancelled {
                    self.sceneChoicesProblem = error.localizedDescription
                }
            }
            self?.sceneChoicesTask = nil; self?.sceneChoicesLoading = false
            self?.startSceneChoicesRead()
        }
    }

    /// Ask the daemon for this caller's current recovery candidate. Activity
    /// filters and the selected room never choose or narrow the restore target.
    public func prepareUndo() {
        guard canSchedule else { return }
        actionPhase = .preparing; undoAction = true
        undoResult = nil
        let token = epoch, barrier = cancellation, commands = commands
        actionTask = Task { [weak self] in
            defer { self?.actionFinished() }
            await barrier?.value
            do {
                try Task.checkCancellation()
                let observed = try await commands.prepareUndo()
                guard let self, self.active && self.epoch == token && !Task.isCancelled else { return }
                self.undoReview = observed
            } catch {
                if let self, self.epoch == token && !Task.isCancelled {
                    self.undoResult = RemoteUndoResult(action: nil, receipt: nil, title: "Nothing sent",
                        detail: error.localizedDescription, kind: .notSent)
                }
            }
        }
    }

    public func confirmUndo(_ id: UUID) {
        guard active, actionPhase == .idle, let reviewed = undoReview, reviewed.id == id else { return }
        undoReview = nil; actionPhase = .confirming; undoAction = true
        let commands = commands
        actionTask = Task { [weak self] in
            do {
                let receipt = try await commands.execute(reviewed)
                self?.undoResult = RemoteUndoResult(action: reviewed.action, receipt: receipt,
                    title: receipt.failures.isEmpty ? "Undo completed" : "Undo partially completed",
                    detail: receipt.summary, kind: receipt.failures.isEmpty ? .confirmed : .partial)
            } catch {
                let uncertain: Bool
                if case ClientError.uncertain = error { uncertain = true } else { uncertain = false }
                self?.undoResult = RemoteUndoResult(action: reviewed.action, receipt: nil,
                    title: uncertain ? "Undo outcome uncertain — not repeated" : "Nothing sent",
                    detail: error.localizedDescription, kind: uncertain ? .uncertain : .notSent)
            }
            // Keep a late receipt on its original action after a room switch,
            // dismissal or suspension. A later refresh is never its substitute.
            self?.actionFinished()
            self?.refresh()
        }
    }

    public func cancelUndo() {
        guard undoReview != nil || undoAction else { return }
        cancelReview()
    }

    public func dismissUndoResult() { undoResult = nil }

    deinit { observer?.cancel(); panelTask?.cancel(); sceneChoicesTask?.cancel(); actionTask?.cancel() }
}

private enum PanelAnswer: Sendable {
    case schedules([SavedSchedule], [Scene], String?)
    case sonosPlaylists([SonosPlaylist]), sonosContents(SonosPlaylistContents)
    case lineIn(LineInCatalog)
    case queue(QueuePage), favorites([Favorite]), dj(DJStatus, [MoodCatalog.Mood], String?), library([LibraryHit]), scenes([Scene]), sleep(SleepTimer?)
}
