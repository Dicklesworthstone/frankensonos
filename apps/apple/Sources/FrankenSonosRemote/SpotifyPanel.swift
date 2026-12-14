#if os(macOS) || os(iOS)
import SwiftUI
import FrankenSonosKit

@MainActor struct SpotifySetupButton: View {
    @ObservedObject var bridge: RemoteBridge
    @Binding var isPresented: Bool
    var body: some View {
        Button("Spotify & Library", systemImage: "music.note.list") { isPresented = true }
            .disabled(!bridge.model.canSchedule)
            .help("Connect the daemon to your Spotify library. No selected speaker is required.")
    }
}

@MainActor struct SpotifyPanel: View {
    @ObservedObject var bridge: RemoteBridge
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @State private var callback = ""
    @State private var replacePending = false
    @State private var browserFailure: String?
    @State private var browserRequest = UUID()
    private var model: SpotifySetupModel { bridge.spotify }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Label("Spotify & your DJ library", systemImage: "music.note.list").font(.title2.bold())
                Spacer()
                Button { dismiss() } label: { Image(systemName: "xmark").frame(width: 44, height: 44) }
                    .buttonStyle(.plain).keyboardShortcut(.cancelAction).accessibilityLabel("Close Spotify setup")
            }
            Text(bridge.endpoint).font(.caption).textSelection(.enabled)
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if !model.active { Text("Setup suspended. Displayed observations may be stale.") }
                    if let result = model.result {
                        GroupBox(result.title) {
                            VStack(alignment: .leading, spacing: 8) {
                                if result.uncertain { Label("Refresh cannot acknowledge or repeat a lost request", systemImage: "exclamationmark.triangle") }
                                Text(result.detail).textSelection(.enabled)
                                Button("Dismiss result") { model.dismissResult() }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    signIn
                    library
                    Text("These actions affect the selected daemon's account and cache, not a selected room. They do not start music, change your Spotify library, or configure the speakers' Spotify service linkage.")
                        .font(.callout).foregroundStyle(.secondary)
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            HStack {
                if model.activity != .idle { ProgressView().controlSize(.small); Text(activity) }
                else if let at = model.observedAt { Text("Last status check: \(at.formatted(date: .omitted, time: .standard))").font(.caption) }
                Spacer()
                Button("Refresh status") { model.refresh() }.disabled(!model.active || model.activity != .idle)
            }
            Text("Closing this panel stops its requests, not a library job already running on the daemon. A sent sign-in request may still take effect.")
                .font(.caption).foregroundStyle(.secondary)
        }
        .padding(20).frame(maxWidth: 760)
        .background(RemoteStyle.background)
        #if os(macOS)
        .frame(width: 700, height: 640)
        #endif
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
        .onAppear { model.resume() }
        .onDisappear { browserRequest = UUID(); callback = ""; model.suspend() }
        .onChange(of: model.active) { _, active in if !active { callback = "" } }
        .onChange(of: model.consent) { _, consent in if consent == nil { callback = "" } }
        .onChange(of: callback) { _, text in if text.utf8.count > 16_384 { callback = "" } }
        .confirmationDialog("Replace the pending Spotify sign-in?", isPresented: $replacePending, titleVisibility: .visible) {
            Button("Replace pending sign-in") { callback = ""; model.beginSignIn(replacePending: true) }
            Button("Keep existing sign-in", role: .cancel) { }
        } message: {
            Text("The earlier browser flow will no longer complete. This creates a new consent link on the daemon; it does not open a browser automatically.")
        }
    }

    private var signIn: some View {
        GroupBox("1. Connect Spotify on the daemon") {
            VStack(alignment: .leading, spacing: 10) {
                if let state = model.signIn {
                    Text("Registered return address: \(state.redirectUri)").font(.caption).textSelection(.enabled)
                    if state.configured {
                        Label(state.signedIn ? "The daemon has a cached Spotify grant" : "The daemon has no cached Spotify grant",
                              systemImage: state.signedIn ? "checkmark.circle" : "person.crop.circle.badge.questionmark")
                        Text("Cached sign-in alone does not verify token validity or a completed library import.").font(.caption).foregroundStyle(.secondary)
                        if state.pending { Text("A consent flow is waiting for the browser to return.") }
                        VStack(alignment: .leading, spacing: 12) {
                            Button(state.pending ? "Replace pending sign-in…" : (state.signedIn ? "Reconnect Spotify" : "Begin Spotify sign-in")) {
                                if state.pending { replacePending = true }
                                else { callback = ""; model.beginSignIn() }
                            }.disabled(!model.canBegin)
                            if model.consent != nil {
                                Button("Open Spotify in browser", action: openSpotify)
                                    .buttonStyle(.borderedProminent).foregroundStyle(RemoteStyle.accentInk).disabled(!model.canComplete)
                            }
                        }
                        if model.consent != nil {
                            Text("Authorize read-only access in Spotify, then return here. If the return address cannot be reached from this device, paste the complete address the browser landed on below. Do not share that address: it contains a one-time code.")
                                .font(.callout)
                            SecureField("Paste the complete callback address", text: $callback)
                                .textFieldStyle(.roundedBorder).accessibilityLabel("Spotify callback address, kept only until submission or closing")
                                #if os(iOS)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                #endif
                            Button("Complete sign-in once") {
                                let text = callback; callback = ""; model.completeSignIn(text)
                            }.disabled(!model.canComplete || callback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            if let problem = browserFailure ?? model.browserProblem { Text(problem).font(.callout) }
                        } else if state.pending {
                            Text("This panel has no usable consent link. Complete the existing flow in its original browser, or explicitly replace it above.").font(.callout)
                        }
                    } else {
                        appConfiguration
                    }
                } else {
                    Text(model.signInProblem ?? "Reading the daemon's sign-in status…").textSelection(.enabled)
                    Text("Configure the Spotify client ID and registered redirect URI on the daemon host. This remote never asks for a client secret or stores an access/refresh token.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(4)
        }
    }

    private var appConfiguration: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label("No Spotify app configured on this daemon", systemImage: "person.crop.circle.badge.plus")
            Text("Open your Spotify app settings, register the exact return address shown above, then copy its Client ID.")
                .font(.callout)
            Link("Open Spotify app settings", destination: URL(string: "https://developer.spotify.com/dashboard")!)
            TextField("Spotify Client ID (32 hexadecimal characters)", text: Binding(
                get: { model.clientIDDraft }, set: { model.clientIDDraft = $0 }
            ))
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Spotify app public Client ID")
                #if os(iOS)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                #endif
            Button("Save Spotify app") { model.configureApp(model.clientIDDraft) }
                .disabled(!model.canConfigure || model.clientIDDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            Text("The public Client ID is saved on the selected daemon and takes effect without a restart. Sign-in is a separate next step; no client secret is needed.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private var library: some View {
        GroupBox("2. Refresh the DJ library") {
            VStack(alignment: .leading, spacing: 10) {
                if let sync = model.library {
                    if sync.running {
                        HStack { ProgressView().controlSize(.small); Text("A library update is running on the daemon") }
                    }
                    Text(sync.done).textSelection(.enabled)
                    if let error = sync.error {
                        Text("Last reported failure: " + error).textSelection(.enabled)
                    }
                    currentProgress(sync)
                    if let last = sync.last {
                        Divider()
                        Text("Last completed full refresh: \(Date(timeIntervalSince1970: Double(last.at)).formatted())").font(.headline)
                        Text("\(last.tracks) tracks • \(last.candidates) DJ candidates • \(last.classical) classical • \(last.retired) retired")
                        if last.incomplete { Label("That pass left some data unread", systemImage: "exclamationmark.triangle") }
                        if sync.genreEnrichment == nil, let pending = last.genreArtistsPending, pending > 0 {
                            Text("That pass left \(pending) artist genre lookups for later daemon passes.")
                        }
                        ForEach(Array((last.notes ?? []).enumerated()), id: \.offset) { _, note in Text(note).font(.callout).textSelection(.enabled) }
                        Text("Background progress does not change this full-refresh completion time or these saved counts.").font(.caption).foregroundStyle(.secondary)
                    } else { Text("No completed library import was reported.").foregroundStyle(.secondary) }
                    Button("Refresh library now") { model.syncLibrary() }.disabled(!model.canSync)
                } else {
                    Text(model.libraryProblem ?? "Reading library status…").textSelection(.enabled)
                }
                Text("The daemon reads your own Spotify library and updates its local cache. Future DJ picks use the refreshed pool; accepting a refresh request is not proof that it finished.")
                    .font(.caption).foregroundStyle(.secondary)
            }.frame(maxWidth: .infinity, alignment: .leading).padding(4)
        }
    }

    @ViewBuilder private func currentProgress(_ sync: SpotifyLibrarySync) -> some View {
        if let intake = sync.libraryIntake { savedIntake(intake) }
        if let genres = sync.genreEnrichment { genreProgress(genres) }
        if let followed = sync.followedArtists { followedProgress(followed) }
        if let samples = sync.artistSampling { sampleProgress(samples) }
        if let recent = sync.recentListening { recentProgress(recent) }
        if let until = sync.cooldownUntil {
            syncDate("Spotify cooldown: no provider reads before", until)
            Text("Status checks can continue during the cooldown. A manual refresh also respects it.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func savedIntake(_ value: SpotifySavedLibraryIntake) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Saved music refresh").font(.headline)
            if value.running || value.pending {
                switch value.phase {
                case .reading: Text("Reading saved albums, liked tracks and album tracks.")
                case .verifying: Text("Checking retained pages before the full refresh can be published.")
                case .ready: Text("Saved music is retained; the full refresh still needs to finish before publication.")
                }
                if !value.running { Text("This pass is paused. Progress is saved for the daemon to continue.") }
            } else { Text("Saved music intake is complete.") }
            Text("\(value.pages) validated pages retained • \(value.tracks) track rows • \(value.verifiedPages) pages rechecked")
            if value.pending {
                Text("These rows can include the same track in several collections. The public library stays unchanged until this read finishes.")
                    .font(.caption).foregroundStyle(.secondary)
                if !value.running { syncDate("Next saved-music pass eligible at", value.nextEligibleAt) }
            }
        }
    }

    private func genreProgress(_ value: SpotifyGenreEnrichment) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Artist genres").font(.headline)
            if value.requiresRefresh { Text("A full library refresh is needed before genre lookups can continue.") }
            else if value.running { Text("A bounded artist genre pass is running.") }
            else if value.pending > 0 { Text("The daemon continues the remaining artist lookups in background passes.") }
            else { Text("Artist genres are complete for the cached library.") }
            Text("\(value.pending) lookups pending • \(value.completed) completed in the latest pass")
            if !value.running && value.pending > 0 && !value.requiresRefresh {
                syncDate("Next genre pass eligible at", value.nextEligibleAt)
            }
        }
    }

    private func followedProgress(_ value: SpotifyFollowedArtists) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Followed artists").font(.headline)
            if value.requiresRefresh { Text("A full library refresh is needed before followed-artist intake can continue.") }
            else if value.limited { Text("The retained directory reached its cache limit. It is incomplete, and automatic reads have stopped for this scan.") }
            else if value.running || value.pending {
                switch value.phase {
                case .reading: Text("Reading the artists you follow in bounded passes.")
                case .verifying: Text("Checking retained followed-artist pages before reconciliation.")
                case .ready: Text("Followed artists are retained and verified. A full library refresh still needs to reconcile them.")
                }
                if !value.running { Text("Progress is saved between passes.") }
            } else { Text("Followed-artist directory intake is complete.") }
            Text("\(value.pages) validated pages retained • \(value.artists) artists • \(value.verifiedPages) pages verified for reconciliation")
            if !value.running && value.pending && !value.requiresRefresh && !value.limited {
                syncDate(value.phase == .ready ? "Next library reconciliation eligible at" : "Next followed-artist pass eligible at", value.nextEligibleAt)
            }
        }
    }

    private func sampleProgress(_ value: SpotifyArtistSampling) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Artist sample discovery").font(.headline)
            if value.requiresRefresh { Text("A full library refresh is needed before artist sampling can continue.") }
            else if value.limited { Text("Artist sampling reached its cache limit. Automatic sample reads are paused for this refresh cycle.") }
            else if value.running { Text("Reading artist samples in a bounded background pass.") }
            else if value.pending > 0 { Text("The daemon continues sampling the remaining artists for future DJ choices.") }
            else { Text("Artist sampling is complete for this refresh cycle.") }
            Text("\(value.pending) artists left • \(value.completed) sampled this cycle • \(value.attempted) attempted in the latest pass")
            if !value.running && value.pending > 0 && !value.requiresRefresh && !value.limited {
                syncDate("Next artist-sample pass eligible at", value.nextEligibleAt)
            }
        }
    }

    private func recentProgress(_ value: SpotifyRecentListening) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Recent Spotify listening").font(.headline)
            if value.running { Text("Checking your latest plays so the DJ can avoid music you just heard.") }
            else if value.missingScope { Text("Reconnect Spotify with the recent-listening grant to enable this check.") }
            else if value.requiresRefresh { Text("The current Spotify account needs a full library refresh before listening can be accepted.") }
            else if let error = value.error { Text("Latest listening check failed: " + error).textSelection(.enabled) }
            else if value.checkedAt == nil { Text("No recent-listening window has been accepted yet.") }
            if let checked = value.checkedAt {
                syncDate("Last accepted listening check", checked)
                Text("\(value.received) history rows • \(value.accepted) distinct tracks accepted • \(value.skipped) unavailable or non-track rows skipped")
            }
            Text("Each check reads at most the latest 50 plays; older listening between checks can be missed.")
                .font(.caption).foregroundStyle(.secondary)
            if value.moreAvailable { Text("This window may omit older plays.").font(.caption) }
            if !value.running && !value.missingScope && !value.requiresRefresh {
                syncDate("Next listening check eligible at", value.nextEligibleAt)
            }
        }
    }

    @ViewBuilder private func syncDate(_ label: String, _ seconds: Int64?) -> some View {
        if let seconds {
            Text("\(label) \(Date(timeIntervalSince1970: Double(seconds)).formatted())").font(.caption)
        }
    }

    private func openSpotify() {
        let request = UUID()
        browserRequest = request; browserFailure = nil
        model.openConsent { url in
            openURL(url) { accepted in
                Task { @MainActor in
                    guard browserRequest == request && model.active else { return }
                    if !accepted {
                        browserFailure = "The browser could not open Spotify. Try again; no new sign-in was started."
                    }
                }
            }
            return true
        }
    }

    private var activity: String {
        switch model.activity {
        case .idle: ""
        case .reading: "Reading account and library status…"
        case .configuring: "Saving the Spotify app on the daemon…"
        case .beginning: "Requesting a consent link…"
        case .completing: "Completing sign-in once…"
        case .syncing: "Requesting a library refresh…"
        }
    }
}
#endif
