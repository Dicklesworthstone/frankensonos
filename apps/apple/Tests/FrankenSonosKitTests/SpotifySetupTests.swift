import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private let testRedirect = "http://127.0.0.1:8099/auth/spotify/callback"
private let spotifyFixtureState = "SYNTHETIC-state"
private let testCode = "SYNTHETIC-code"
private let testClientID = "0123456789abcdef0123456789abcdef"
private func jsonReply(_ object: Any, status: Int = 200) throws -> HTTPReply {
    HTTPReply(data: try JSONSerialization.data(withJSONObject: object), status: status)
}
private let progressKinds = ["library_intake", "genre_enrichment", "followed_artists", "artist_sampling", "recent_listening"]
private func progressObject(_ kind: String) -> [String: Any] {
    var value: [String: Any] = ["running": false, "retry_at": 1_790_000_900, "not_before": 1_790_003_600]
    let fields: [String: Any]
    switch kind {
    case "library_intake":
        fields = ["pending": true, "phase": "verifying", "pages": 20, "tracks": 950, "verified_pages": 4]
    case "genre_enrichment":
        fields = ["pending": 12, "completed": 50, "requires_refresh": false]
    case "followed_artists":
        fields = ["pending": true, "phase": "ready", "pages": 20, "artists": 1_000, "verified_pages": 20,
                  "limited": false, "requires_refresh": false]
    case "artist_sampling":
        fields = ["pending": 70, "completed": 50, "attempted": 50, "limited": false, "requires_refresh": false]
    case "recent_listening":
        fields = ["checked_at": 1_790_000_000, "received": 50, "accepted": 47, "skipped": 2,
                  "more_available": true, "missing_scope": false, "requires_refresh": false]
    default: preconditionFailure("Unknown progress fixture")
    }
    value.merge(fields) { _, new in new }
    return value
}
private func syncReply(_ fields: [String: Any]) throws -> HTTPReply {
    var value: [String: Any] = ["done": "Observed library progress", "running": false]
    value.merge(fields) { _, new in new }
    return try jsonReply(value)
}
private func consentObject(redirect: String = testRedirect) -> [String: String] {
    var c = URLComponents(string: "https://accounts.spotify.com/authorize")!
    c.queryItems = [URLQueryItem(name: "client_id", value: "SYNTHETIC"), URLQueryItem(name: "response_type", value: "code"),
                   URLQueryItem(name: "redirect_uri", value: redirect), URLQueryItem(name: "state", value: spotifyFixtureState),
                   URLQueryItem(name: "scope", value: "user-library-read user-top-read"),
                   URLQueryItem(name: "code_challenge_method", value: "S256"),
                   URLQueryItem(name: "code_challenge", value: String(repeating: "A", count: 43))]
    c.percentEncodedQuery = c.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
    return ["url": c.string!, "redirect_uri": redirect]
}
private func consent(_ object: [String: String] = consentObject()) throws -> SpotifyConsent {
    try DaemonClient.decode(SpotifyConsent.self, from: jsonReply(object).data)
}
private func callback(code: String = testCode) -> String {
    var c = URLComponents(string: testRedirect)!
    c.queryItems = [URLQueryItem(name: "code", value: code), URLQueryItem(name: "state", value: spotifyFixtureState)]
    return c.string!
}

private actor SpotifyStub: DaemonTransport {
    var configured = true
    var signedIn = false, pending = false, running = false
    var imported = false, partial = false
    var redirect = testRedirect
    var requests: [URLRequest] = []
    var syncReadTimes: [ContinuousClock.Instant] = []
    var overrides: [String: HTTPReply] = [:]
    var losePosts = false
    var blocked = false
    var inFlight = 0, maximumInFlight = 0
    private var gatePath: String?
    private var matchesBeforeHold = 0
    private var gate: CheckedContinuation<Void, Never>?

    func setAuth(signed: Bool, pending: Bool) { signedIn = signed; self.pending = pending }
    func setConfigured(_ value: Bool) { configured = value }
    func setRunning(_ running: Bool) { self.running = running }
    func finish(partial: Bool = false) { running = false; imported = true; self.partial = partial }
    func setRedirect(_ value: String) { redirect = value }
    func override(_ key: String, _ reply: HTTPReply?) { overrides[key] = reply }
    func loseWrites() { losePosts = true }
    func hold(_ path: String, afterMatches: Int = 0) {
        gatePath = path; matchesBeforeHold = afterMatches; blocked = false
    }
    func release() { let saved = gate; gate = nil; blocked = false; saved?.resume() }
    func writes() -> [URLRequest] { requests.filter { $0.httpMethod == "POST" } }
    func count(_ path: String) -> Int { requests.filter { $0.url?.path == path }.count }
    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request); inFlight += 1; maximumInFlight = max(maximumInFlight, inFlight)
        defer { inFlight -= 1 }
        let key = (request.httpMethod ?? "GET") + " " + request.url!.path
        if key == "GET /dj/sync" { syncReadTimes.append(.now) }
        let reply: HTTPReply
        if let overridden = overrides[key] { reply = overridden }
        else {
            switch key {
            case "GET /auth/spotify": reply = try auth()
            case "GET /dj/sync": reply = try sync()
            case "POST /auth/spotify/configure": configured = true; reply = try auth()
            case "POST /auth/spotify/begin": pending = true; reply = try jsonReply(consentObject(redirect: redirect))
            case "POST /auth/spotify/complete": signedIn = true; pending = false; reply = try auth()
            case "POST /dj/sync": running = true; reply = try sync()
            default: throw ContractError.invalid("Unexpected route")
            }
        }
        if gatePath == key {
            if matchesBeforeHold > 0 {
                matchesBeforeHold -= 1
            } else {
                gatePath = nil; blocked = true
                // Deliberately ignore cancellation until the test releases I/O.
                await withCheckedContinuation { gate = $0 }
            }
        }
        if request.httpMethod == "POST" && losePosts {
            throw NSError(domain: "Synthetic callback echo", code: 1,
                          userInfo: [NSLocalizedDescriptionKey: callback()])
        }
        return reply
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.finish() }
    }
    private func auth() throws -> HTTPReply {
        try jsonReply(["configured": configured, "signed_in": signedIn, "pending": pending, "redirect_uri": redirect])
    }
    private func sync() throws -> HTTPReply {
        var object: [String: Any] = ["done": running ? "Reading library" : "Idle library", "running": running]
        if imported {
            var last: [String: Any] = ["at": 1_790_000_000, "tracks": 100, "candidates": 90, "classical": 10, "retired": 3]
            if partial { last["genre_artists_pending"] = 4; last["notes"] = ["Artist lookup rate limited"] }
            object["last"] = last
        }
        return try jsonReply(object)
    }
}
private func client(_ stub: SpotifyStub) throws -> DaemonClient {
    DaemonClient(endpoint: try DaemonEndpoint("https://daemon.example.test"), transport: stub)
}
private func gate(_ stub: SpotifyStub) async throws {
    let until = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await stub.blocked) {
        guard ContinuousClock.now < until else { throw ContractError.invalid("Gate not reached") }
        try await Task.sleep(for: .milliseconds(2))
    }
}
@MainActor private func eventually(_ check: () -> Bool) async throws {
    let until = ContinuousClock.now.advanced(by: .seconds(3))
    while !check() {
        guard ContinuousClock.now < until else { throw ContractError.invalid("Model did not settle") }
        try await Task.sleep(for: .milliseconds(2))
    }
}
@MainActor private func ready(_ stub: SpotifyStub, poll: Duration = .milliseconds(80),
                              pendingPoll: Duration = .milliseconds(320)) async throws -> SpotifySetupModel {
    let model = try SpotifySetupModel(client: client(stub),
        timing: .init(poll: poll, pendingPoll: pendingPoll, maximumRetry: .milliseconds(320)))
    model.resume()
    try await eventually { model.activity == .idle && model.observedAt != nil }
    return model
}

@Test func spotifyConsentAcceptsOnlyTheExistingReadOnlyPKCEFlow() throws {
    let c = try consent()
    #expect(try c.authorizationURL().host == "accounts.spotify.com")
    #expect(!String(describing: c).contains(spotifyFixtureState))
    #expect(!String(reflecting: c).contains(spotifyFixtureState))
    var object = consentObject()
    object["url"] = object["url"]!.replacingOccurrences(of: "%20", with: "+")
    #expect(try consent(object).authorizationURL().host == "accounts.spotify.com")
}

@Test func spotifyConsentRejectsUnsafeOriginsGrantsAndDuplicatedFields() throws {
    let base = consentObject()
    var variants = [String]()
    for (from, to) in [("https://accounts.spotify.com", "https://accounts.spotify.com.evil.test"),
                       ("https://accounts.spotify.com", "http://accounts.spotify.com"),
                       ("https://accounts.spotify.com", "https://user@accounts.spotify.com"),
                       ("/authorize?", "/api/token?"), ("response_type=code", "response_type=token"),
                       ("code_challenge_method=S256", "code_challenge_method=plain"),
                       ("user-library-read", "user-modify-playback-state"), ("SYNTHETIC", "") ] {
        variants.append(base["url"]!.replacingOccurrences(of: from, with: to))
    }
    variants += [base["url"]! + "&state=other", base["url"]! + "#token=secret", base["url"]! + "&scope=user-library-read", base["url"]! + "&secret=%XX"]
    for url in variants { #expect(throws: (any Error).self) { try consent(["url": url, "redirect_uri": testRedirect]).authorizationURL() } }
}

@Test func spotifyCallbackBindsStateOriginAndExactPathWithoutVisitingIt() throws {
    let c = try consent()
    #expect(try c.callback(callback()) == callback())
    let malformed = ["?code=x&state=" + spotifyFixtureState, callback().replacingOccurrences(of: spotifyFixtureState, with: "other"),
                     callback().replacingOccurrences(of: "127.0.0.1", with: "evil.test"),
                     callback().replacingOccurrences(of: "/callback", with: "/different"),
                     callback() + "&code=extra", callback() + "#access_token=secret", callback() + "&error=denied",
                     callback().replacingOccurrences(of: testCode, with: "%ZZ"), callback() + "&token=secret"]
    for input in malformed {
        #expect(throws: SpotifySetupError.invalidCallback) { try c.callback(input) }
    }
}

@Test func spotifyCallbackPreservesPercentEncodedPlusAndDoesNotEchoCodes() throws {
    let c = try consent()
    let value = testRedirect + "?code=SYNTHETIC%2Bcode%2Fvalue&state=" + spotifyFixtureState
    #expect(try c.callback(value) == value)
    do { _ = try c.callback(callback() + "&state=other") }
    catch { #expect(!error.localizedDescription.contains(testCode)); #expect(!error.localizedDescription.contains(spotifyFixtureState)) }
    let redirect = "https://daemon.example.test/auth/a+b"
    #expect(try consent(consentObject(redirect: redirect)).authorizationURL().host == "accounts.spotify.com")
}

@Test func spotifySyncDecodesOmittedEmptyFieldsAndRetainsIncompleteImports() throws {
    let last: [String: Any] = ["at": 1_790_000_000, "tracks": 10, "candidates": 8, "classical": 2, "retired": 100]
    let raw = try jsonReply(["done": "Imported", "running": false, "last": last])
    let old = try DaemonClient.decode(SpotifyLibrarySync.self, from: raw.data).validated()
    #expect(old.last?.incomplete == false && old.last?.notes == nil)
    #expect(!old.hasPendingWork && old.cooldownUntil == nil)
    #expect(old.libraryIntake == nil && old.genreEnrichment == nil && old.followedArtists == nil &&
            old.artistSampling == nil && old.recentListening == nil)
    var partial = last; partial["genre_artists_pending"] = 1; partial["notes"] = ["Taste scope missing"]
    let value = try DaemonClient.decode(SpotifyLibrarySync.self, from: jsonReply(["done": "Reading", "running": true, "last": partial, "error": "Previous attempt failed"]).data).validated()
    #expect(value.running && value.last?.incomplete == true && value.error != nil)
}

@Test func spotifySyncRejectsMalformedCountsAndEmptyResponses() throws {
    for raw in ["{}", "{\"done\":\"\",\"running\":false}",
                "{\"done\":\"x\",\"running\":false,\"last\":{\"at\":0,\"tracks\":1,\"candidates\":2,\"classical\":0,\"retired\":0}}",
                "{\"done\":\"x\",\"running\":false,\"last\":{\"at\":0,\"tracks\":1,\"candidates\":1,\"classical\":2,\"retired\":0}}"] {
        #expect(throws: (any Error).self) { try DaemonClient.decode(SpotifyLibrarySync.self, from: Data(raw.utf8)).validated() }
    }
}

@Test func spotifyClientUsesExactDaemonRoutesAndDoesNotForgeIdentity() async throws {
    let stub = SpotifyStub(), client = try client(stub)
    _ = try await client.spotifySignIn(); _ = try await client.spotifyLibrarySync()
    let consent = try await client.beginSpotifySignIn()
    _ = try await client.completeSpotifySignIn(callback(), consent: consent)
    _ = try await client.startSpotifyLibrarySync()
    let writes = await stub.writes()
    #expect(writes.map { $0.url!.path } == ["/auth/spotify/begin", "/auth/spotify/complete", "/dj/sync"])
    #expect(try JSONDecoder().decode([String: String].self, from: writes[0].httpBody!) == [:])
    #expect(try JSONDecoder().decode([String: String].self, from: writes[1].httpBody!) == ["redirect": callback()])
    #expect(try JSONDecoder().decode([String: String].self, from: writes[2].httpBody!) == [:])
    for request in await stub.requests {
        #expect(request.url?.host == "daemon.example.test")
        #expect(request.value(forHTTPHeaderField: "Authorization") == nil)
        #expect(request.value(forHTTPHeaderField: "Tailscale-User-Login") == nil)
        #expect(request.url?.query == nil)
    }
}

@Test func spotifyClientDoesNotSendAnInvalidCallback() async throws {
    let stub = SpotifyStub(), client = try client(stub)
    await #expect(throws: SpotifySetupError.invalidCallback) { try await client.completeSpotifySignIn("secret-code", consent: consent()) }
    #expect(await stub.requests.isEmpty)
}

@Test func spotifyClientWritesAreSingleShotAndRedactEveryFailedAcknowledgement() async throws {
    for mode in 0..<3 {
        let stub = SpotifyStub(), client = try client(stub)
        if mode == 0 { await stub.loseWrites() }
        if mode == 1 { await stub.override("POST /auth/spotify/complete", HTTPReply(data: Data(callback().utf8), status: 200)) }
        if mode == 2 { await stub.override("POST /auth/spotify/complete", try jsonReply(["code": "POLICY_DENIED", "detail": callback()], status: 403)) }
        do { _ = try await client.completeSpotifySignIn(callback(), consent: consent()); Issue.record("Expected uncertainty") }
        catch {
            #expect(error as? SpotifySetupError == .uncertain)
            #expect(!error.localizedDescription.contains(testCode) && !error.localizedDescription.contains(spotifyFixtureState))
        }
        #expect(await stub.writes().count == 1)
    }
}

@Test func spotifyClientRejectsContradictoryCompletionAndUnsafeBeginReceipts() async throws {
    let stub = SpotifyStub(), client = try client(stub)
    await stub.override("POST /auth/spotify/complete", try jsonReply(["signed_in": true, "pending": true, "redirect_uri": testRedirect]))
    await #expect(throws: SpotifySetupError.uncertain) { try await client.completeSpotifySignIn(callback(), consent: consent()) }
    await stub.override("POST /auth/spotify/begin", try jsonReply(["url": "https://evil.test/", "redirect_uri": testRedirect]))
    await #expect(throws: SpotifySetupError.uncertain) { try await client.beginSpotifySignIn() }
    #expect(await stub.writes().count == 2)
}

@Test @MainActor func spotifySetupQuietObservationsNeverPollOrWrite() async throws {
    let stub = SpotifyStub(), model = try await ready(stub, poll: .milliseconds(20))
    defer { model.stop() }
    let reads = await stub.requests.count
    try await Task.sleep(for: .milliseconds(90))
    #expect(await stub.requests.count == reads)
    #expect(model.canBegin && model.canSync && !model.canComplete)
    #expect(await stub.writes().isEmpty)
}

@Test @MainActor func spotifySetupConnectsSignInCompletionAndLibraryRefresh() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn(); model.beginSignIn()
    try await eventually { model.canComplete }
    #expect(model.consent != nil)
    model.completeSignIn(callback()); model.completeSignIn(callback())
    try await eventually { model.activity == .idle && model.signIn?.signedIn == true }
    #expect(model.consent == nil)
    model.syncLibrary(); model.syncLibrary()
    try await eventually { model.library?.running == true && model.activity == .idle }
    await stub.finish(partial: true)
    try await eventually { model.library?.last != nil && model.library?.running == false }
    #expect(model.library?.last?.incomplete == true)
    #expect(model.library?.last?.notes == ["Artist lookup rate limited"])
    #expect(await stub.writes().map { $0.url!.path } == ["/auth/spotify/begin", "/auth/spotify/complete", "/dj/sync"])
}

@Test @MainActor func spotifyPendingSignInRequiresExplicitReplacement() async throws {
    let stub = SpotifyStub()
    await stub.setAuth(signed: true, pending: true)
    let model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    #expect(await stub.writes().isEmpty)
    #expect(model.result?.title == "Sign-in already pending")
    model.beginSignIn(replacePending: true)
    try await eventually { model.canComplete }
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyPreflightRefusesAReplacedAuthConfiguration() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    await stub.setRedirect("https://other.example.test/callback")
    model.beginSignIn()
    try await eventually { model.result != nil && model.activity == .idle }
    #expect(await stub.writes().isEmpty && model.consent == nil)
}

@Test @MainActor func spotifyAutomaticBrowserCallbackDoesNotAutomaticallySync() async throws {
    let stub = SpotifyStub(), model = try await ready(stub, poll: .milliseconds(20))
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    await stub.setAuth(signed: true, pending: false)
    try await eventually { model.signIn?.signedIn == true && model.consent == nil }
    #expect(await stub.writes().map { $0.url!.path } == ["/auth/spotify/begin"])
}

@Test @MainActor func spotifyInvalidPasteDoesNotConsumeTheUsableConsentLink() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    model.completeSignIn("not-a-callback-" + testCode)
    #expect(model.canComplete && model.consent != nil)
    #expect(model.result?.title == "Callback not sent")
    #expect(model.result?.detail.contains(testCode) == false)
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifySuspendDuringPreflightPreventsDispatch() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    await stub.hold("GET /auth/spotify")
    model.beginSignIn()
    try await gate(stub)
    model.suspend(); model.beginSignIn()
    await stub.release()
    try await eventually { model.activity == .idle }
    #expect(await stub.writes().isEmpty && model.consent == nil)
}

@Test @MainActor func spotifyLostCompletionStaysUncertainAfterObservedSuccess() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    await stub.loseWrites()
    model.completeSignIn(callback())
    try await eventually { model.activity == .idle && model.signIn?.signedIn == true }
    #expect(model.result?.uncertain == true && model.consent == nil)
    model.refresh(); model.completeSignIn(callback())
    try await eventually { model.activity == .idle }
    #expect(model.result?.uncertain == true)
    #expect(await stub.writes().count == 2)
}

@Test func spotifySignInSupportsLegacyAndUnconfiguredDaemons() throws {
    let legacy = try DaemonClient.decode(SpotifySignIn.self, from: jsonReply([
        "signed_in": false, "pending": false, "redirect_uri": testRedirect
    ]).data).validated()
    #expect(legacy.configured)
    let initial = try DaemonClient.decode(SpotifySignIn.self, from: jsonReply([
        "configured": false, "signed_in": false, "pending": false, "redirect_uri": testRedirect
    ]).data).validated()
    #expect(!initial.configured && !initial.signedIn && !initial.pending)
    for (signedIn, pending) in [(true, false), (false, true), (true, true)] {
        #expect(throws: (any Error).self) {
            try DaemonClient.decode(SpotifySignIn.self, from: jsonReply([
                "configured": false, "signed_in": signedIn, "pending": pending, "redirect_uri": testRedirect
            ]).data).validated()
        }
    }
    #expect(throws: (any Error).self) {
        try DaemonClient.decode(SpotifySignIn.self, from: jsonReply([
            "configured": NSNull(), "signed_in": false, "pending": false, "redirect_uri": testRedirect
        ]).data).validated()
    }
}

@Test func spotifyClientSavesOnlyThePublicAppIDOnTheSelectedDaemon() async throws {
    let stub = SpotifyStub(), client = try client(stub)
    await stub.setConfigured(false)
    let state = try await client.configureSpotifyApp("  " + testClientID + "\n")
    #expect(state.configured && !state.signedIn && !state.pending)
    let writes = await stub.writes()
    #expect(writes.count == 1)
    #expect(writes[0].url?.path == "/auth/spotify/configure")
    #expect(writes[0].url?.host == "daemon.example.test" && writes[0].url?.query == nil)
    #expect(try JSONDecoder().decode([String: String].self, from: writes[0].httpBody!) == ["client_id": testClientID])
    #expect(writes[0].value(forHTTPHeaderField: "Authorization") == nil)
    #expect(writes[0].value(forHTTPHeaderField: "Tailscale-User-Login") == nil)
}

@Test func spotifyInvalidAppIDsNeverReachTheDaemon() async throws {
    let stub = SpotifyStub(), client = try client(stub)
    for value in ["", String(repeating: "a", count: 31), String(repeating: "g", count: 32),
                  String(repeating: "é", count: 32), testClientID + "-secret"] {
        await #expect(throws: SpotifySetupError.invalidClientID) { try await client.configureSpotifyApp(value) }
    }
    #expect(await stub.requests.isEmpty)
}

@Test @MainActor func spotifyFirstRunCanConfigureAndSignInOnTheSameModel() async throws {
    let stub = SpotifyStub()
    await stub.setConfigured(false)
    let model = try await ready(stub)
    defer { model.stop() }
    #expect(model.canConfigure && !model.canBegin && !model.canComplete)
    model.beginSignIn()
    #expect(await stub.writes().isEmpty)
    model.configureApp(testClientID); model.configureApp(testClientID)
    try await eventually { model.activity == .idle && model.signIn?.configured == true }
    #expect(!model.canConfigure && model.canBegin && model.consent == nil)
    #expect(model.result?.title == "Spotify app saved")
    #expect(await stub.writes().map { $0.url!.path } == ["/auth/spotify/configure"])
    model.beginSignIn()
    try await eventually { model.canComplete }
    model.completeSignIn(callback())
    try await eventually { model.activity == .idle && model.signIn?.signedIn == true }
    model.syncLibrary()
    try await eventually { model.activity == .idle && model.library?.running == true }
    #expect(await stub.writes().map { $0.url!.path } == [
        "/auth/spotify/configure", "/auth/spotify/begin", "/auth/spotify/complete", "/dj/sync"
    ])
}

@Test @MainActor func spotifyAppSavePreflightRefusesAnAlreadyConfiguredDaemon() async throws {
    let stub = SpotifyStub()
    await stub.setConfigured(false)
    let model = try await ready(stub)
    defer { model.stop() }
    await stub.setConfigured(true)
    model.configureApp(testClientID)
    try await eventually { model.activity == .idle && model.signIn?.configured == true }
    #expect(await stub.writes().isEmpty)
    #expect(model.result?.title == "Nothing sent" && model.result?.uncertain == false)
    #expect(model.canBegin && !model.canConfigure)
}

@Test @MainActor func spotifyLostAppSaveRemainsUncertainWithoutReplaying() async throws {
    let stub = SpotifyStub()
    await stub.setConfigured(false)
    let model = try await ready(stub)
    defer { model.stop() }
    await stub.loseWrites()
    model.configureApp(testClientID)
    try await eventually { model.activity == .idle && model.signIn?.configured == true }
    #expect(model.result?.uncertain == true && model.canBegin)
    model.refresh()
    try await eventually { model.activity == .idle }
    model.configureApp(testClientID)
    #expect(await stub.writes().count == 1)
    #expect(model.result?.uncertain == true)
    model.suspend(); model.resume()
    try await eventually { model.activity == .idle }
    #expect(model.clientIDDraft == testClientID)
    #expect(model.result?.uncertain == true)
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyPublicAppDraftSurvivesFailedSavesAndPanelReopening() async throws {
    let stub = SpotifyStub()
    await stub.setConfigured(false)
    let model = try await ready(stub)
    defer { model.stop() }
    model.clientIDDraft = "unfinished-public-id"
    model.suspend(); model.resume()
    try await eventually { model.canConfigure }
    #expect(model.clientIDDraft == "unfinished-public-id")
    model.configureApp(model.clientIDDraft)
    #expect(model.result?.title == "Spotify app not saved")
    #expect(model.clientIDDraft == "unfinished-public-id")
    #expect(await stub.writes().isEmpty)

    await stub.override("POST /auth/spotify/configure", try jsonReply([
        "code": "POLICY_DENIED", "detail": "Fixture refusal"
    ], status: 403))
    model.clientIDDraft = testClientID
    model.configureApp(model.clientIDDraft)
    try await eventually { model.activity == .idle && model.result?.uncertain == true }
    model.suspend(); model.resume()
    try await eventually { model.canConfigure }
    #expect(model.clientIDDraft == testClientID)
    #expect(model.result?.uncertain == true)
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyAppSaveCancelsBeforeDispatchAndSerializesSentRequests() async throws {
    for path in ["GET /auth/spotify", "POST /auth/spotify/configure"] {
        let stub = SpotifyStub()
        await stub.setConfigured(false)
        let model = try await ready(stub)
        await stub.hold(path)
        model.configureApp(testClientID)
        try await gate(stub)
        model.configureApp(testClientID); model.beginSignIn(); model.syncLibrary()
        model.suspend()
        await stub.release()
        try await eventually { model.activity == .idle }
        #expect(await stub.writes().count == (path.hasPrefix("GET") ? 0 : 1))
        #expect(model.consent == nil)
        model.stop()
    }
}

@Test @MainActor func spotifyResumeWaitsForCancelledReadToDrainAndDropsOldResults() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    await stub.hold("GET /auth/spotify")
    model.refresh()
    try await gate(stub)
    model.suspend(); model.resume()
    await stub.setAuth(signed: true, pending: false)
    await stub.release()
    try await eventually { model.activity == .idle && model.signIn?.signedIn == true }
    #expect(await stub.maximumInFlight <= 2)
    #expect(await stub.writes().isEmpty)
}

@Test @MainActor func spotifyStatusFailuresStayIndependentAndDoNotExposeErrorEchoes() async throws {
    let stub = SpotifyStub()
    await stub.override("GET /auth/spotify", try jsonReply(["code": "NOT_IMPLEMENTED", "detail": callback()], status: 501))
    await stub.finish()
    let model = try await ready(stub)
    defer { model.stop() }
    #expect(model.signIn == nil && model.library?.last?.tracks == 100)
    #expect(model.canSync && !model.canBegin)
    #expect(model.signInProblem?.contains(testCode) == false)
    await stub.override("GET /auth/spotify", nil)
    await stub.override("GET /dj/sync", HTTPReply(data: Data("bad".utf8), status: 502))
    model.refresh()
    try await eventually { model.activity == .idle && model.libraryProblem != nil }
    #expect(model.signIn != nil && model.library == nil && !model.canSync)
}

@Test @MainActor func spotifyAlreadyRunningSyncPreflightDoesNotDispatchAgain() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    await stub.setRunning(true)
    model.syncLibrary()
    try await eventually { model.library?.running == true && model.activity == .idle }
    #expect(model.result?.title == "Library refresh already running")
    #expect(await stub.writes().isEmpty)
}

@Test @MainActor func spotifyFailureRetriesOnlyReadsAndStopsOnSuspension() async throws {
    let stub = SpotifyStub()
    await stub.override("GET /dj/sync", HTTPReply(data: Data(), status: 503))
    await stub.hold("GET /dj/sync", afterMatches: 2)
    let model = try SpotifySetupModel(client: client(stub),
        timing: .init(poll: .milliseconds(30), maximumRetry: .milliseconds(320)))
    defer { model.stop() }
    model.resume()
    try await gate(stub)
    let times = await stub.syncReadTimes
    try #require(times.count == 3)
    #expect(times[0].duration(to: times[1]) >= .milliseconds(30))
    #expect(times[1].duration(to: times[2]) >= .milliseconds(60))

    model.suspend()
    await stub.release()
    try await eventually { model.activity == .idle }
    let stopped = await stub.requests.count
    // The next retry would have a 120 ms delay.
    try await Task.sleep(for: .milliseconds(160))
    #expect(await stub.requests.count == stopped)
    #expect(await stub.writes().isEmpty)
}

@Test @MainActor func spotifySlowBeginCannotBeOverlappedBySyncAndNeverOpensAnything() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    await stub.hold("POST /auth/spotify/begin")
    model.beginSignIn()
    try await gate(stub)
    model.syncLibrary(); model.beginSignIn(replacePending: true)
    model.suspend()
    await stub.release()
    try await eventually { model.activity == .idle }
    #expect(model.consent == nil)
    #expect(await stub.writes().count == 1)
    model.resume()
    try await eventually { model.activity == .idle && model.signIn?.pending == true }
    #expect(model.consent == nil && !model.canComplete)
}

@Test @MainActor func spotifyStopIsTerminalAndDiscardsConsent() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    model.beginSignIn()
    try await eventually { model.canComplete }
    model.stop(); model.resume(); model.syncLibrary(); model.completeSignIn(callback())
    #expect(!model.active && model.consent == nil)
    try await Task.sleep(for: .milliseconds(40))
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyBrowserOpensOnlyAfterAnExplicitActionAndNeverReceivesACallback() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    var opened = [URL]()
    model.openConsent { opened.append($0); return true }
    #expect(opened.isEmpty)
    model.beginSignIn()
    try await eventually { model.canComplete }
    #expect(opened.isEmpty)
    model.openConsent { opened.append($0); return true }
    #expect(opened.count == 1 && opened[0].host == "accounts.spotify.com" && opened[0].path == "/authorize")
    #expect(!opened[0].absoluteString.contains(testCode))
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyBrowserFailureRetainsTheLinkAndDoesNotRestartSignIn() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    model.openConsent { _ in false }
    #expect(model.browserProblem != nil && model.consent != nil)
    model.openConsent { _ in true }
    #expect(model.browserProblem == nil)
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifySuspendedSetupCannotLaunchTheBrowserAndCanResumeItsPendingFlow() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    model.suspend()
    var opens = 0
    model.openConsent { _ in opens += 1; return true }
    #expect(opens == 0)
    model.resume()
    try await eventually { model.canComplete }
    model.openConsent { _ in opens += 1; return true }
    #expect(opens == 1)
    #expect(await stub.writes().count == 1)
}

@Test @MainActor func spotifyBrowserActionDoesNotEraseAnUncertainLibraryRequest() async throws {
    let stub = SpotifyStub(), model = try await ready(stub)
    defer { model.stop() }
    model.beginSignIn()
    try await eventually { model.canComplete }
    await stub.loseWrites()
    model.syncLibrary()
    try await eventually { model.activity == .idle && model.result?.uncertain == true }
    model.openConsent { _ in true }
    #expect(model.result?.uncertain == true)
    #expect(await stub.writes().count == 2)
}

@Test func spotifySyncKeepsCurrentProgressSeparateFromTheLastFullRefresh() throws {
    var fields: [String: Any] = [:]
    for kind in progressKinds { fields[kind] = progressObject(kind) }
    var recent = progressObject("recent_listening")
    recent["not_before"] = 1_790_007_200
    fields["recent_listening"] = recent
    fields["last"] = ["at": 1_790_000_000, "tracks": 100, "candidates": 90,
                      "classical": 10, "retired": 3, "genre_artists_pending": 99]
    let value = try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply(fields).data).validated()
    #expect(!value.running && value.hasPendingWork && value.error == nil)
    #expect(value.last?.at == 1_790_000_000 && value.last?.tracks == 100)
    #expect(value.last?.genreArtistsPending == 99 && value.genreEnrichment?.pending == 12)
    #expect(value.libraryIntake?.phase == .verifying && value.libraryIntake?.tracks == 950)
    #expect(value.libraryIntake?.verifiedPages == 4 && value.libraryIntake?.pages == 20)
    #expect(value.followedArtists?.phase == .ready && value.followedArtists?.pending == true)
    #expect(value.artistSampling?.pending == 70 && value.artistSampling?.completed == 50)
    #expect(value.artistSampling?.attempted == 50 && value.artistSampling?.limited == false)
    #expect(value.recentListening?.checkedAt == value.last?.at && value.recentListening?.accepted == 47)
    #expect(value.libraryIntake?.nextEligibleAt == 1_790_003_600)
    #expect(value.recentListening?.nextEligibleAt == 1_790_007_200 && value.cooldownUntil == 1_790_007_200)
    for kind in progressKinds {
        let absent = try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([kind: NSNull()]).data).validated()
        #expect(!absent.hasPendingWork && absent.cooldownUntil == nil)
    }
}

@Test func spotifySyncRejectsPartialMalformedOrContradictoryProgress() throws {
    let partials: [[String: Any]] = [[:], ["running": false]]
    for kind in progressKinds {
        for partial in partials {
            #expect(throws: (any Error).self) {
                try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([kind: partial]).data).validated()
            }
        }
        var active = progressObject(kind); active["running"] = true
        #expect(throws: (any Error).self) {
            try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([kind: active]).data).validated()
        }
    }
    let invalid: [(String, String, Any)] = [
        ("library_intake", "phase", "published"), ("library_intake", "verified_pages", 21),
        ("library_intake", "pages", -1), ("library_intake", "pending", "true"),
        ("library_intake", "running", NSNull()), ("library_intake", "retry_at", "later"),
        ("library_intake", "not_before", Int64.max), ("genre_enrichment", "completed", "50"),
        ("genre_enrichment", "requires_refresh", NSNull()), ("genre_enrichment", "pending", -1),
        ("followed_artists", "limited", true), ("followed_artists", "verified_pages", 21),
        ("artist_sampling", "pending", -1), ("artist_sampling", "attempted", "fifty"),
        ("recent_listening", "received", 51), ("recent_listening", "accepted", 49),
        ("recent_listening", "checked_at", -1), ("recent_listening", "checked_at", NSNull()),
        ("recent_listening", "more_available", 1), ("recent_listening", "error", 42)
    ]
    for (kind, field, invalidValue) in invalid {
        var value = progressObject(kind); value[field] = invalidValue
        #expect(throws: (any Error).self) {
            try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([kind: value]).data).validated()
        }
    }
    var intake = progressObject("library_intake"), genres = progressObject("genre_enrichment")
    intake["running"] = true; genres["running"] = true
    #expect(throws: (any Error).self) {
        try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([
            "running": true, "library_intake": intake, "genre_enrichment": genres
        ]).data).validated()
    }
    var recent = progressObject("recent_listening")
    recent["missing_scope"] = true; recent["requires_refresh"] = true
    #expect(throws: (any Error).self) {
        try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply(["recent_listening": recent]).data).validated()
    }
}

@Test func spotifySyncDistinguishesRefreshRequirementsFromLimitedOrRecurringReaders() throws {
    for kind in ["genre_enrichment", "followed_artists", "artist_sampling"] {
        var value = progressObject(kind)
        if kind == "followed_artists" { value["pending"] = false }
        else { value["pending"] = 0 }
        value["requires_refresh"] = true
        let sync = try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply([kind: value]).data).validated()
        #expect(sync.hasPendingWork && sync.last == nil)
    }
    var samples = progressObject("artist_sampling"); samples["limited"] = true
    let limited = try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply(["artist_sampling": samples]).data).validated()
    #expect(limited.artistSampling?.pending == 70 && !limited.hasPendingWork)
    let recent = try DaemonClient.decode(SpotifyLibrarySync.self, from: syncReply(["recent_listening": progressObject("recent_listening")]).data).validated()
    #expect(!recent.hasPendingWork && recent.last == nil)
}

@Test @MainActor func spotifyPausedFirstImportContinuesThroughCooldownRunningAndCompletionUsingOnlyReads() async throws {
    let stub = SpotifyStub()
    await stub.override("GET /dj/sync", try syncReply(["library_intake": progressObject("library_intake")]))
    let model = try await ready(stub, poll: .milliseconds(15), pendingPoll: .milliseconds(100))
    defer { model.stop() }
    #expect(model.library?.running == false && model.library?.hasPendingWork == true)
    #expect(model.library?.last == nil && model.libraryProblem == nil)
    #expect(model.library?.libraryIntake?.nextEligibleAt == 1_790_003_600)
    var active = progressObject("library_intake")
    active["running"] = true; active["verified_pages"] = 12
    await stub.override("GET /dj/sync", try syncReply(["running": true, "library_intake": active]))
    try await eventually { model.activity == .idle && model.library?.libraryIntake?.verifiedPages == 12 }
    #expect(model.library?.running == true && model.library?.last == nil)
    let times = await stub.syncReadTimes
    try #require(times.count >= 2)
    #expect(times[0].duration(to: times[1]) >= .milliseconds(100))

    await stub.finish()
    await stub.override("GET /dj/sync", nil)
    try await eventually { model.activity == .idle && model.library?.last?.tracks == 100 }
    #expect(model.library?.hasPendingWork == false && model.library?.running == false)
    let reads = await stub.requests.count
    try await Task.sleep(for: .milliseconds(140))
    #expect(await stub.requests.count == reads)
    #expect(await stub.writes().isEmpty)
}

@Test @MainActor func spotifyBackgroundProgressObservesPausesAndDropsClosedPanelReplies() async throws {
    for kind in ["genre_enrichment", "followed_artists", "artist_sampling"] {
        let stub = SpotifyStub()
        await stub.override("GET /dj/sync", try syncReply([kind: progressObject(kind)]))
        let model = try await ready(stub, poll: .milliseconds(10), pendingPoll: .milliseconds(50))
        defer { model.stop() }
        #expect(model.library?.hasPendingWork == true && model.library?.last == nil)
        await stub.hold("GET /dj/sync")
        try await gate(stub)
        let observed = model.library
        model.suspend()
        await stub.finish()
        await stub.override("GET /dj/sync", nil)
        await stub.release()
        try await eventually { model.activity == .idle }
        #expect(model.library == observed)
        let reads = await stub.requests.count
        try await Task.sleep(for: .milliseconds(80))
        #expect(await stub.requests.count == reads)
        model.resume()
        try await eventually { model.activity == .idle && model.library?.last?.tracks == 100 }
        #expect(model.library?.hasPendingWork == false)
        #expect(await stub.maximumInFlight <= 2)
        #expect(await stub.writes().isEmpty)
    }
}

@Test @MainActor func spotifyLimitedSamplesAndAcceptedListeningDoNotKeepPollingAsUnfinishedImports() async throws {
    for kind in ["followed_artists", "artist_sampling", "recent_listening"] {
        let stub = SpotifyStub()
        var progress = progressObject(kind)
        if kind != "recent_listening" { progress["limited"] = true }
        if kind == "followed_artists" { progress["pending"] = false }
        await stub.override("GET /dj/sync", try syncReply([kind: progress]))
        let model = try await ready(stub, poll: .milliseconds(10), pendingPoll: .milliseconds(30))
        defer { model.stop() }
        #expect(model.library?.hasPendingWork == false && model.library?.last == nil)
        let reads = await stub.requests.count
        try await Task.sleep(for: .milliseconds(80))
        #expect(await stub.requests.count == reads)
        #expect(await stub.writes().isEmpty)
    }
}
