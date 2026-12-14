import SwiftUI

struct CardDetail: View {
    @EnvironmentObject private var store: Store
    @State private var title = ""
    @State private var lastTitle = ""
    @State private var message = ""
    @State private var tab = 0

    var body: some View {
        if let card = store.selected {
            let waiting = CardWaitingPresentation(card: card, surface: .detail)
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("Card #\(card.id)").font(.headline)
                    Spacer()
                    Button { store.selectedID = nil } label: { Image(systemName: "xmark") }.buttonStyle(.plain)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        HStack {
                            TextField("Title", text: $title)
                            Button("Save title") { store.saveTitle(card.id, title: title) }
                                .disabled(store.busy || title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || contentEqual(title.trimmingCharacters(in: .whitespacesAndNewlines), card.title))
                        }
                        if card.parentID != nil { contentEditor(card) }
                        ReviewedRequestAction(card: card, hasUnsavedEdits: !contentEqual(title, card.title) || store.contentDrafts[card.id]?.dirty == true)
                            .id(card.id)
                        if !card.jobDescription.isEmpty {
                            Text("Job description").font(.subheadline.bold())
                            Text(verbatim: card.jobDescription).foregroundColor(.secondary).textSelection(.enabled)
                        }
                        Text("\(card.kind) · Column: \(card.column) · revision \(card.revision)").font(.caption).foregroundColor(.secondary)
                        Text(card.childProgressText).font(.callout).foregroundColor(.secondary)
                        FeatureProgressLabel(card: card)
                        WaitingNotice(notice: waiting.notice)
                        if let warning = waiting.warning {
                            VStack(alignment: .leading, spacing: 4) {
                                Label(warning.title, systemImage: warning.symbol).font(.subheadline.bold()).foregroundColor(warning.color)
                                ForEach(Array(warning.reasons.enumerated()), id: \.offset) { _, reason in
                                    Text(verbatim: reason).font(.callout)
                                }
                            }
                        }
                        HStack {
                            Text("Scheduling")
                            Spacer()
                            Menu(card.pause) {
                                ForEach(["Inherit", "Paused", "Normal", "High"], id: \.self) { value in
                                    Button(value) { store.update(card, key: "--pause", value: value.lowercased()) }
                                }
                            }.disabled(store.busy)
                        }
                        HStack {
                            Text("Move to")
                            Spacer()
                            Menu(card.column == "InProgress" ? "In progress" : card.column) {
                                ForEach(["Ideas", "Backlog", "Blocked"], id: \.self) { value in
                                    Button(value) { store.update(card, key: "--column", value: value.lowercased()) }
                                }
                            }.disabled(store.busy)
                        }
                        Button("Open this board") { store.open(card.id) }
                        Divider()
                        Picker("Detail", selection: $tab) { Text("History").tag(0); Text("Ask").tag(1) }.pickerStyle(.segmented)
                        if tab == 0 {
                            Button("Refresh history") { store.loadHistory(card.id) }.disabled(store.detailLoading)
                            if store.detailLoading { ProgressView() }
                            else if let error = store.historyError { BoardDisplayText(error, color: .secondaryLabelColor, selectable: true) }
                            else { HistoryView(raw: store.history, home: store.releaseLogHome).id(card.id) }
                        } else {
                            Text("Ask this card about its work").font(.subheadline)
                            Text("Answers use local, published evidence from closed implementation work. No provider is called.")
                                .font(.caption).foregroundColor(.secondary)
                            TextEditor(text: $message).font(.body).frame(minHeight: 85).overlay(RoundedRectangle(cornerRadius: 5).stroke(Color.secondary.opacity(0.3)))
                            Button("Ask") { let text = message.trimmingCharacters(in: .whitespacesAndNewlines); store.ask(card.id, message: text) }
                                .disabled(store.busy || message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            if !store.answer.isEmpty { AnswerView(raw: store.answer) }
                        }
                    }
                }
            }.padding(16)
                .onAppear { title = card.title; lastTitle = card.title }
                .onChange(of: card.id) { _ in title = card.title; lastTitle = card.title; message = ""; tab = 0 }
                .onChange(of: card.title) { newTitle in
                    if contentEqual(title, lastTitle) { title = newTitle }
                    lastTitle = newTitle
                }
        }
    }
    @ViewBuilder private func contentEditor(_ card: Card) -> some View {
        if let draft = store.contentDrafts[card.id] {
            let description = Binding<String>(get: { store.contentDrafts[card.id]?.description ?? "" },
                                              set: { value in store.editContent(card.id) { $0.description = value } })
            let rows = Binding<[CheckRow]>(get: { store.contentDrafts[card.id]?.rows ?? [] },
                                           set: { value in store.editContent(card.id) { $0.rows = value } })
            VStack(alignment: .leading, spacing: 8) {
                Text("Ordinary card content").font(.headline)
                ContentFields(description: description, rows: rows).disabled(store.busy || draft.saving || draft.needsReview)
                if let notice = draft.notice { Text(verbatim: notice).foregroundColor(.orange).textSelection(.enabled) }
                if let error = draft.refreshError { Text(verbatim: error).foregroundColor(.orange).textSelection(.enabled) }
                if draft.needsReview {
                    Text("Current revision \(card.revision)").font(.subheadline.bold())
                    Text(card.description.isEmpty ? "Current description: empty" : "Current description: \(card.description)").textSelection(.enabled)
                    Text("Current acceptance checks (\(card.acceptanceChecks.count)):")
                    ForEach(Array(card.acceptanceChecks.enumerated()), id: \.offset) { index, check in
                        Text("\(index + 1). \(check.isEmpty ? "(empty check)" : check)").textSelection(.enabled)
                    }
                    HStack {
                        Button("Discard draft; use current") { store.discardContent(card.id) }
                        Button("Review and reapply draft") { store.reapplyContent(card.id) }
                    }.disabled(store.busy || !draft.currentAvailable)
                    Button("Refresh current card") { store.refresh() }
                } else {
                    HStack {
                        Button("Save content") { store.saveContent(card.id) }
                            .disabled(store.busy || !draft.dirty)
                        Button("Discard content draft") { store.discardContent(card.id) }
                            .disabled(store.busy || !draft.dirty)
                    }
                }
            }
        }
    }
}

// Explicit rows (rather than splitting a text area) preserve blanks and duplicates.
struct ContentFields: View {
    @Binding var description: String
    @Binding var rows: [CheckRow]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack { Text("Description"); Spacer(); Button("Clear description") { description = "" } }
            TextEditor(text: $description).frame(minHeight: 85)
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(Color.secondary.opacity(0.3)))
                .accessibilityLabel("Description")
            HStack {
                Text("Acceptance checks (\(rows.count))")
                Spacer()
                Button("Clear checks") { rows.removeAll() }.disabled(rows.isEmpty)
            }
            if rows.isEmpty { Text("No checks").foregroundColor(.secondary) }
            ForEach($rows) { $row in
                HStack {
                    TextField("Empty check", text: $row.text, axis: .vertical)
                        .accessibilityLabel("Acceptance check")
                    Button("↑") { rows.moveCheck(row.id, by: -1) }.help("Move check up")
                        .disabled(rows.first?.id == row.id)
                    Button("↓") { rows.moveCheck(row.id, by: 1) }.help("Move check down")
                        .disabled(rows.last?.id == row.id)
                    Button("Remove") { rows.removeAll { $0.id == row.id } }
                }
            }
            Button("Add check") { rows.append(CheckRow("")) }
        }
    }
}

struct AddCard: View {
    @EnvironmentObject private var store: Store
    @Environment(\.dismiss) private var dismiss
    @ObservedObject var draft: AddDraft

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Add a card").font(.title2.bold())
            Group {
                TextField("Card title", text: $draft.title)
                Picker("Start in", selection: $draft.column) { Text("Backlog").tag("backlog"); Text("Ideas").tag("ideas") }
                ScrollView { ContentFields(description: $draft.description, rows: $draft.rows) }.frame(maxHeight: 320)
            }.disabled(store.busy || draft.receipt != nil)
            if let notice = draft.notice { Text(verbatim: notice).foregroundColor(.orange).textSelection(.enabled) }
            if draft.needsInspection || draft.receipt != nil {
                Button("Refresh board") { store.refresh() }
                if let error = store.error, error != draft.notice {
                    Text(verbatim: error).foregroundColor(.orange).textSelection(.enabled)
                }
            }
            if draft.needsInspection {
                Text("Inspect the board before deciding whether to retry; the card may already exist.")
                ScrollView {
                    VStack(alignment: .leading) {
                        ForEach(store.cards.filter { $0.parentID == draft.parent }) { card in
                            Text("#\(card.id) · \(card.title) · revision \(card.revision)")
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 90)
                if store.truncated > 0 { Text("The board omitted \(store.truncated) cards; inspect the CLI or history before retrying.").foregroundColor(.orange) }
                Button("I inspected the board; allow another Add") { draft.needsInspection = false }
            }
            HStack {
                Spacer()
                Button(draft.receipt == nil ? "Cancel" : "Close without verification") { dismiss() }
                    .keyboardShortcut(.cancelAction).disabled(draft.submitting)
                Button("Add") { store.addContent(draft) }
                    .keyboardShortcut(.defaultAction).disabled(store.busy || !draft.canSubmit)
            }
        }.padding(24).frame(width: 460).interactiveDismissDisabled()
            .onChange(of: draft.completed) { if $0 { dismiss() } }
            .onDisappear { store.closeAdd(draft) }
    }
}

struct StatusView: View {
    @EnvironmentObject private var store: Store
    @Environment(\.dismiss) private var dismiss
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack { Text("Pandaemon status").font(.title2.bold()); Spacer(); Button("Done") { dismiss() } }
            ScrollView { StatusSummary(raw: store.status) }
            Button("Refresh status") { store.loadStatus() }
        }.padding(20).frame(width: 600, height: 400)
    }
}
