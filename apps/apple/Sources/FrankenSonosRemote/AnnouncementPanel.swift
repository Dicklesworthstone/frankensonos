#if os(macOS) || os(iOS)
import SwiftUI
import UniformTypeIdentifiers
import FrankenSonosKit

/// No separate network writer: this composer enters RemoteModel's existing
/// one-use review, cancellation, single-flight and persistent-result workflow.
@MainActor struct AnnouncementPanel: View {
    @ObservedObject var bridge: RemoteBridge
    let zone: Zone
    @State private var form: AnnouncementForm
    @State private var problem: String?
    @State private var expanded = false
    @State private var showFilePicker = false
    @State private var pickerID = UUID()
    @State private var fileTask: Task<Void, Never>?
    private var model: RemoteModel { bridge.model }
    private var ready: Bool { model.canPrepare && model.announcements.canStart && model.selectedZone?.sameGroup(as: zone) == true }
    private var topology: [Zone] { model.house?.snapshot?.zones ?? [] }
    private var prepared: Announcement? {
        guard let announcement = try? form.announcement(in: zone),
              (try? announcement.validateTopology(topology)) != nil else { return nil }
        return announcement
    }
    private var speechCount: Int { form.speech.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count }

    init(bridge: RemoteBridge, zone: Zone) {
        self.bridge = bridge; self.zone = zone
        _form = State(initialValue: AnnouncementForm(group: zone, among: bridge.model.house?.snapshot?.zones ?? []))
    }

    var body: some View {
        let presentedPicker = pickerID
        return DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 16) {
                Text("Speak a message, play a chime or upload a WAV, then let the daemon restore the music. Choose rooms across this household’s groups without regrouping them yourself. Other households remain independent.")
                    .font(.callout).foregroundStyle(.secondary)
                if let notice = form.notice { Text(notice).font(.callout).foregroundStyle(.secondary) }
                VStack(alignment: .leading, spacing: 16) {
                    Picker("Announcement source", selection: $form.kind) {
                        Text("Speech").tag(AnnouncementForm.Kind.speech)
                        Text("Chime").tag(AnnouncementForm.Kind.chime)
                        Text("WAV file").tag(AnnouncementForm.Kind.wav)
                    }.pickerStyle(.segmented)
                    if form.kind == .speech {
                        Text("Message").font(.headline)
                        TextEditor(text: $form.speech)
                            .frame(minHeight: 110, maxHeight: 220)
                            .padding(6)
                            .overlay(RoundedRectangle(cornerRadius: 8).stroke(.secondary.opacity(0.4)))
                            .accessibilityLabel("Announcement message")
                        Text("\(speechCount) / \(Announcement.maximumSpeechScalars) Unicode characters")
                            .font(.caption).foregroundStyle(speechCount > Announcement.maximumSpeechScalars ? Color.red : Color.secondary)
                        Text("Uses the local speech engine and voice configured on the daemon, not this device’s voice.")
                            .font(.caption).foregroundStyle(.secondary)
                    } else if form.kind == .chime {
                        Picker("Chime", selection: $form.chime) {
                            ForEach(Announcement.Chime.allCases, id: \.self) { chime in
                                Text(chime.rawValue.capitalized).tag(chime)
                            }
                        }
                    } else { fileSource }
                    Divider()
                    Text("Recipients · \(zone.household)").font(.headline)
                    Text("\(form.selectedRooms.count) rooms selected. Only checked rooms will hear the announcement; their group members are also checked for restoration.")
                        .font(.caption).foregroundStyle(.secondary)
                    if form.availableGroups.isEmpty {
                        Text("Refresh the house to read its grouping before choosing recipients.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    ForEach(form.availableGroups) { recipientGroup in
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Group led by \(recipientGroup.coordinatorRoom)").font(.subheadline.bold())
                            ForEach(recipientGroup.members, id: \.self) { room in
                                Toggle(room, isOn: Binding(get: { form.selectedRooms.contains(room) }, set: {
                                    if form.select(room, selected: $0) { problem = nil }
                                    else { problem = "The room is unavailable or the 256-room recipient limit has been reached." }
                                }))
                                .accessibilityLabel("Announce in \(room), household \(zone.household)")
                                .frame(minHeight: 44)
                            }
                        }
                    }
                    ViewThatFits(in: .horizontal) {
                        HStack { selectionButtons }
                        VStack(alignment: .leading) { selectionButtons }
                    }
                    Stepper("Requested volume: \(form.volume)", value: $form.volume, in: 0...100)
                        .accessibilityLabel("Announcement volume")
                        .accessibilityValue(String(form.volume))
                    Text("House limits can lower this level. The result reports actual announcement levels and anything the daemon could not restore.")
                        .font(.caption).foregroundStyle(.secondary)
                    if prepared == nil {
                        Text(form.selectedRooms.isEmpty ? "Choose at least one room. No rooms are selected by default."
                             : form.kind == .wav ? "Choose a valid WAV and finish its local read before reviewing."
                             : "Enter a nonempty message of at most 1000 Unicode characters, or choose a chime.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    if let problem { Text(problem).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
                    Button {
                        guard ready, expanded else { return }
                        do {
                            let announcement = try form.announcement(in: zone)
                            try announcement.validateTopology(topology)
                            problem = nil
                            model.prepare(.announceJob(announcement), in: zone)
                        } catch { problem = error.localizedDescription }
                    } label: {
                        Label("Review announcement", systemImage: "megaphone")
                            .frame(maxWidth: .infinity, minHeight: 32)
                    }
                    .buttonStyle(.borderedProminent).foregroundStyle(RemoteStyle.accentInk)
                    .disabled(prepared == nil || showFilePicker)
                    .accessibilityHint("Shows the exact message or file details, recipients and volume before sending. Nothing plays yet.")
                }.disabled(!ready)
                Text("Announcements interrupt playback temporarily and are not undoable. Once accepted, playback and restoration continue in the daemon. Open Announcement jobs to inspect the result or request cancellation.")
                    .font(.caption).foregroundStyle(.secondary)
                if model.announcements.needsRefresh {
                    Text("An earlier request has an uncertain outcome. Open Announcement jobs and refresh before starting another announcement.")
                        .font(.callout).foregroundStyle(.secondary)
                }
                Button("Announcement jobs", systemImage: "list.bullet.clipboard") { model.announcements.open() }
                    .buttonStyle(.bordered).disabled(!model.canSchedule)
            }.padding(.top, 16)
        } label: {
            Label("Announcements", systemImage: "megaphone.fill").font(.headline).frame(minHeight: 44)
        }
        .remoteCard()
        .fileImporter(isPresented: $showFilePicker, allowedContentTypes: [.wav]) { result in
            receiveFile(result, picker: presentedPicker)
        }
        .onAppear { synchronizeRecipients() }
        .onChange(of: zone) { _, _ in synchronizeRecipients() }
        .onChange(of: topology) { _, _ in synchronizeRecipients() }
        .onChange(of: model.house?.isConnected) { _, _ in
            form.clearRooms(); cancelFileRead()
        }
        .onChange(of: form.kind) { _, _ in cancelFileRead(); problem = nil }
        .onChange(of: expanded) { _, visible in
            if visible { synchronizeRecipients() }
            else { form.clearRooms(); cancelFileRead() }
        }
        .onChange(of: model.active) { _, active in
            if !active { form.clearRooms(); cancelFileRead() }
        }
        .onDisappear { form.clearRooms(); cancelFileRead() }
    }

    private var fileSource: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Choose a mono or stereo 16-bit PCM WAV, up to 16 MiB and five minutes. It is read locally now and uploaded only after confirmation.")
                .font(.callout).foregroundStyle(.secondary)
            if let clip = form.wav {
                Text(clip.summary).font(.callout).textSelection(.enabled)
                Text(String(format: "Length: %.2f seconds", clip.duration)).font(.caption).foregroundStyle(.secondary)
            }
            if form.fileLoading {
                ProgressView("Reading and validating the WAV…")
                Button("Cancel file read") { cancelFileRead() }.buttonStyle(.bordered)
            } else {
                Button(form.wav == nil ? "Choose WAV" : "Replace WAV", systemImage: "doc.badge.plus") {
                    pickerID = UUID(); problem = nil; showFilePicker = true
                }.buttonStyle(.bordered)
                if form.wav != nil {
                    Button("Remove selected file") { cancelFileRead(); form.removeFile() }.buttonStyle(.bordered)
                }
            }
            Text("The file is not previewed or played during selection. The review retains the loaded bytes, not a path on either device.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func receiveFile(_ result: Result<URL, Error>, picker: UUID) {
        guard pickerID == picker, ready, expanded, form.kind == .wav else { return }
        switch result {
        case .failure:
            form.removeFile()
            problem = "The file picker could not open the WAV. Choose it again. Nothing was uploaded."
        case .success(let url):
            fileTask?.cancel()
            let id = form.beginFileImport()
            fileTask = Task {
                do {
                    let clip = try await AnnouncementWav.load(from: url)
                    guard !Task.isCancelled, ready, expanded else {
                        _ = form.failFileImport(id: id); return
                    }
                    if form.finishFileImport(clip, id: id) { problem = nil }
                } catch {
                    if form.failFileImport(id: id), !Task.isCancelled { problem = error.localizedDescription }
                }
            }
        }
    }

    private func cancelFileRead() {
        pickerID = UUID(); showFilePicker = false
        fileTask?.cancel(); fileTask = nil
        form.cancelFileImport()
    }

    private func synchronizeRecipients() {
        if form.observe(zone, among: topology) { cancelFileRead(); problem = nil }
    }

    @ViewBuilder private var selectionButtons: some View {
        Button("Select this group’s rooms") { form.selectAll(); problem = nil }
            .buttonStyle(.bordered).disabled(form.availableGroups.isEmpty)
        if form.availableGroups.count > 1 {
            Button("Select all \(form.availableRooms.count) rooms in \(zone.household)") {
                if form.selectHousehold() { problem = nil }
            }.buttonStyle(.bordered).disabled(!form.canSelectHousehold)
        }
        Button("Clear selection") { form.clearRooms(); problem = nil }.buttonStyle(.bordered)
    }
}


/// Kept in this existing source file so both the package app and the explicit
/// iOS Xcode source list build the same job and restoration UI.
@MainActor struct AnnouncementJobsPanel: View {
    @ObservedObject var bridge: RemoteBridge
    @State private var confirmAbandon = false
    private var workflow: AnnouncementJobsModel { bridge.model.announcements }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    Text("Accepted announcements continue in the daemon. Closing this screen does not cancel playback or recovery. Receipts keep their original rooms when you select another group.")
                        .font(.callout).foregroundStyle(.secondary)
                    if let review = workflow.review { reviewDetails(review) }
                    if workflow.phase != .idle {
                        HStack(spacing: 12) {
                            ProgressView().controlSize(.small)
                            Text(workflow.phase == .preparing ? "Checking this announcement…" : "Sending the reviewed request…")
                                .font(.callout)
                        }
                    }
                    if let submission = workflow.submission { submissionDetails(submission) }
                    if let result = workflow.result { resultDetails(result) }
                    HStack(spacing: 12) {
                        Button("Refresh jobs", systemImage: "arrow.clockwise") { workflow.refresh() }
                            .buttonStyle(.bordered).disabled(!workflow.canRefresh || workflow.loading)
                        if workflow.loading { ProgressView().controlSize(.small) }
                    }
                    if workflow.needsRefresh {
                        Text("An earlier request may have happened. It has not been repeated. Refresh the visible job list before another announcement change; a later observation does not acknowledge the earlier request.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    if let observed = workflow.observedAt {
                        Text("\(workflow.stale ? "Last observation" : "Observed") \(observed.formatted(date: .abbreviated, time: .standard)). Up to 64 recent jobs visible to this connection.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    if let problem = workflow.problem {
                        Label(problem, systemImage: "exclamationmark.circle")
                            .font(.callout).foregroundStyle(.red).textSelection(.enabled)
                    }
                    if workflow.jobs.isEmpty && workflow.observedAt != nil {
                        Text("No announcement jobs in the last observation. An unacknowledged submission remains uncertain even when no matching job appears here.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    ForEach(workflow.jobs) { job in jobDetails(job) }
                }.padding(20).frame(maxWidth: 700, alignment: .leading).frame(maxWidth: .infinity)
            }
            .navigationTitle("Announcement jobs")
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Close") { workflow.close() } } }
            .onChange(of: workflow.review?.id) { _, _ in confirmAbandon = false }
        }.frame(minWidth: 280, minHeight: 380)
    }

    private func identity(_ job: AnnouncementJob) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text("\(job.kind.capitalized) · \(job.rooms.joined(separator: " + "))")
                .font(.headline).textSelection(.enabled)
            Text("Job \(job.id)").font(.caption.monospaced()).foregroundStyle(.secondary).textSelection(.enabled)
            Text("Created \(Date(timeIntervalSince1970: TimeInterval(job.createdAt)).formatted(date: .abbreviated, time: .standard))")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func jobDetails(_ job: AnnouncementJob) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            identity(job)
            Label(job.stateLabel, systemImage: job.phase == .completed ? "checkmark.circle" : job.phase == .failed ? "exclamationmark.triangle" : "megaphone")
                .font(.subheadline.bold())
            if let finished = job.finishedAt {
                Text("Settled \(Date(timeIntervalSince1970: TimeInterval(finished)).formatted(date: .abbreviated, time: .standard))")
                    .font(.caption).foregroundStyle(.secondary)
            }
            DisclosureGroup("Playback and restoration details") {
                VStack(alignment: .leading, spacing: 10) {
                    Text(job.detail).font(.callout).textSelection(.enabled)
                    ForEach(Array(job.progress.enumerated()), id: \.offset) { _, progress in
                        Text("\(progress.household ?? "Household") · \(progress.rooms.joined(separator: " + ")) · \(progress.phase)\nLead: \(progress.lead)")
                            .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                    }
                }.padding(.top, 8)
            }
            if job.canCancel {
                Button("Review cancellation", systemImage: "stop.circle") { workflow.prepare(.cancel, job: job) }
                    .buttonStyle(.bordered).disabled(!workflow.canManage)
            }
            if job.canAbandon {
                Text("Recovery is waiting. You may explicitly stop its remaining unclaimed work if you want to keep and manage the speakers' current state.")
                    .font(.caption).foregroundStyle(.secondary)
                Button("Review stopping recovery", systemImage: "hand.raised") { workflow.prepare(.abandon, job: job) }
                    .buttonStyle(.bordered).disabled(!workflow.canManage)
            }
        }.remoteCard()
    }

    private func reviewDetails(_ review: AnnouncementJobReview) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(review.operation.title).font(.title2.bold()).accessibilityAddTraits(.isHeader)
            identity(review.job)
            Text(review.operation.explanation).font(.callout).textSelection(.enabled)
            Text("The daemon checks this exact job again when you confirm. A cancellation request is separate from finished restoration.")
                .font(.caption).foregroundStyle(.secondary)
            if review.operation == .abandon {
                Toggle("Keep current playback and stop this job's pending recovery", isOn: $confirmAbandon)
                    .font(.callout)
            }
            HStack(spacing: 12) {
                Button("Back") { workflow.cancelReview() }.buttonStyle(.bordered)
                Button(review.operation == .cancel ? "Request cancellation" : "Stop pending recovery", role: .destructive) {
                    workflow.confirm(review.id, confirmAbandon: confirmAbandon)
                }.buttonStyle(.borderedProminent)
                    .disabled(review.operation == .abandon && !confirmAbandon)
            }.disabled(!workflow.active || workflow.phase != .idle)
        }.remoteCard()
    }

    private func submissionDetails(_ submission: AnnouncementSubmission) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(submissionTitle(submission)).font(.headline)
            Text("Original recipients: \(submission.rooms.joined(separator: " + "))")
                .font(.callout).textSelection(.enabled)
            Text(submission.detail).font(.callout).textSelection(.enabled)
            if let job = submission.job {
                Text("Job \(job.id) · \(job.stateLabel)").font(.caption.monospaced()).textSelection(.enabled)
                if !workflow.jobs.contains(where: { $0.id == job.id }) {
                    Text("This retained receipt is not in the latest visible job list. Its absence does not establish completion.")
                        .font(.caption).foregroundStyle(.secondary)
                    Text(job.detail).font(.callout).textSelection(.enabled)
                }
            }
        }.remoteCard()
    }

    private func resultDetails(_ result: AnnouncementJobResult) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Label(result.kind == .confirmed ? "Request acknowledged" : result.kind == .uncertain ? "Outcome uncertain · not repeated" : "Nothing sent",
                  systemImage: result.kind == .confirmed ? "checkmark.circle" : "exclamationmark.triangle").font(.headline)
            Text(result.operation.title).font(.subheadline)
            identity(result.original)
            Text(result.detail).font(.callout).textSelection(.enabled)
            if let observation = result.observation {
                Text("Response: \(observation.stateLabel)").font(.caption).foregroundStyle(.secondary)
            }
        }.remoteCard()
    }

    private func submissionTitle(_ submission: AnnouncementSubmission) -> String {
        switch submission.kind {
        case .sending: "Waiting for admission"
        case .accepted: "Announcement accepted"
        case .uncertain: "Admission uncertain · not repeated"
        case .notSent: "Announcement not sent"
        }
    }
}

@MainActor struct AnnouncementJobsNotice: View {
    @ObservedObject var bridge: RemoteBridge
    private var workflow: AnnouncementJobsModel { bridge.model.announcements }

    var body: some View {
        if workflow.hasReceipt {
            VStack(alignment: .leading, spacing: 10) {
                Label("Announcement jobs", systemImage: "megaphone").font(.headline)
                if let submission = workflow.submission {
                    Text(submission.rooms.joined(separator: " + ")).font(.caption).textSelection(.enabled)
                    Text(submission.job?.stateLabel ?? submission.detail).font(.callout)
                }
                if let result = workflow.result, result.kind != .confirmed {
                    Text("\(result.operation.title): \(result.kind == .uncertain ? "outcome uncertain; not repeated" : "nothing sent")")
                        .font(.callout)
                }
                Button("View jobs and restoration", systemImage: "list.bullet.clipboard") { workflow.open() }
                    .buttonStyle(.bordered).disabled(!bridge.model.canSchedule)
            }.remoteCard()
        }
    }
}
#endif
