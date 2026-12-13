import SwiftUI

struct CardDetail: View {
    @EnvironmentObject private var store: Store
    @State private var title = ""
    @State private var message = ""
    @State private var tab = 0

    var body: some View {
        if let card = store.selected {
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
                            Button("Save") { store.update(card, key: "--title", value: title.trimmingCharacters(in: .whitespacesAndNewlines)) }
                                .disabled(store.busy || title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || title == card.title)
                        }
                        Text(card.description.isEmpty ? "No description" : card.description).foregroundColor(.secondary).textSelection(.enabled)
                        Text("\(card.kind) · Column: \(card.column) · revision \(card.revision)").font(.caption).foregroundColor(.secondary)
                        Text(card.childProgressText).font(.callout).foregroundColor(.secondary)
                        FeatureProgressLabel(card: card)
                        WaitingNotice(card: card)
                        if !card.reasons.isEmpty {
                            VStack(alignment: .leading, spacing: 4) {
                                Label("Waiting on", systemImage: "exclamationmark.circle").font(.subheadline.bold()).foregroundColor(.orange)
                                ForEach(card.reasons, id: \.self) { Text($0).font(.callout) }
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
                            if store.detailLoading { ProgressView() }
                            else if store.history.hasPrefix("History unavailable:") { Text(store.history).foregroundColor(.secondary).textSelection(.enabled) }
                            else if store.history.isEmpty { Text("No history available.").foregroundColor(.secondary) }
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
                .onAppear { title = card.title }
                .onChange(of: card.id) { _ in title = card.title; message = ""; tab = 0 }
                .onChange(of: card.title) { title = $0 }
        }
    }
}

struct AddCard: View {
    @EnvironmentObject private var store: Store
    @Environment(\.dismiss) private var dismiss
    let parent: Int
    @State private var title = ""
    @State private var column = "backlog"
    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Add a card").font(.title2.bold())
            TextField("Card title", text: $title)
            Picker("Start in", selection: $column) { Text("Backlog").tag("backlog"); Text("Ideas").tag("ideas") }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Add") {
                    let value = title.trimmingCharacters(in: .whitespacesAndNewlines)
                    store.add(parent: parent, title: value, column: column) { dismiss() }
                }.keyboardShortcut(.defaultAction).disabled(store.busy || title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }.padding(24).frame(width: 400)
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
