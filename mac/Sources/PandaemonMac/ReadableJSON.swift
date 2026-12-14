import Foundation
import SwiftUI

// The local API evolves independently of the client. Unknown fields remain in
// the disclosure, while missing fields simply omit the corresponding section.
struct JSONSnapshot {
    let raw: String
    let object: [String: Any]
    init(_ raw: String) {
        self.raw = raw
        self.object = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any] ?? [:]
    }
    static func string(_ value: Any?) -> String? {
        guard let value, !(value is NSNull) else { return nil }
        if let s = value as? String { return s.isEmpty ? nil : s }
        if let n = value as? NSNumber { return n.stringValue }
        return nil
    }
    static func short(_ text: String, limit: Int = 700) -> String {
        text.count > limit ? String(text.prefix(limit)) + "…" : text
    }
    static func fields(_ value: Any?) -> [String: Any] { value as? [String: Any] ?? [:] }
    func array(_ key: String) -> [[String: Any]] { (object[key] as? [[String: Any]]) ?? [] }
}

struct RawDisclosure: View {
    let raw: String
    @State private var expanded: Bool
    init(raw: String, initiallyExpanded: Bool = false) {
        self.raw = raw
        _expanded = State(initialValue: initiallyExpanded)
    }
    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            BoardDisplayText(raw, style: .caption1, selectable: true, monospaced: true).frame(maxWidth: .infinity, alignment: .leading)
        } label: { Text("Full JSON") }.font(.caption)
    }
}

struct HistoryView: View {
    let raw: String
    let home: String?
    var initiallyExpanded = false
    var body: some View {
        let evidence = HistoryEvidence(raw: raw)
        let events = evidence.records("events")
        let products = evidence.outputs
        let inputs = evidence.inputs
        let revisions = evidence.records("revisions")
        let attempts = evidence.records("attempts")
        VStack(alignment: .leading, spacing: 14) {
            ForEach(Array(evidence.notices.enumerated()), id: \.offset) { _, notice in
                BoardDisplayText("⚠ " + notice, style: .callout, color: .systemOrange, selectable: true)
            }
            if evidence.isEmpty { BoardDisplayText("No recorded history yet.", color: .secondaryLabelColor) }
            if !events.isEmpty {
                sectionTitle("Activity", count: events.count)
                ForEach(Array(events.enumerated()).reversed(), id: \.offset) { _, event in
                    EventRow(event: event, home: home, initiallyExpanded: initiallyExpanded)
                }
            }
            if !products.isEmpty {
                sectionTitle("Outputs", count: products.count)
                ForEach(Array(products.enumerated()), id: \.offset) { _, product in ProductRow(product: product, initiallyExpanded: initiallyExpanded) }
            }
            if !inputs.isEmpty {
                sectionTitle("Input provenance", count: inputs.count)
                ForEach(Array(inputs.enumerated()), id: \.offset) { _, product in ProductRow(product: product, initiallyExpanded: initiallyExpanded) }
            }
            if !attempts.isEmpty {
                sectionTitle("Attempts", count: attempts.count)
                ForEach(Array(attempts.enumerated()).reversed(), id: \.offset) { _, attempt in
                    let worker = JSONSnapshot.string(attempt["worker"]) ?? "Unknown worker"
                    let generation = JSONSnapshot.string(attempt["generation"]) ?? "?"
                    let ended = (attempt["ended"] as? Bool) == true
                    BoardDisplayText("Attempt \(generation) · \(worker) · \(ended ? "ended" : "active")", style: .callout)
                }
            }
            if !revisions.isEmpty {
                sectionTitle("Revisions", count: revisions.count)
                ForEach(Array(revisions.enumerated()).reversed(), id: \.offset) { _, revision in
                    let card = JSONSnapshot.fields(revision["card"])
                    let attribution = JSONSnapshot.fields(revision["attribution"])
                    VStack(alignment: .leading, spacing: 3) {
                        BoardDisplayText("Revision \(JSONSnapshot.string(card["revision"]) ?? "?") · \(JSONSnapshot.string(card["title"]) ?? "Card")", style: .callout)
                        Text("\(JSONSnapshot.string(attribution["actor"]) ?? "Unknown actor") · \(JSONSnapshot.string(card["column"]) ?? "Unknown state") · \(JSONSnapshot.string(card["pause"]) ?? "Unknown priority")").font(.caption).foregroundColor(.secondary)
                        if let reason = JSONSnapshot.string(attribution["reason"]) { Text(reason).font(.caption) }
                        if let origin = JSONSnapshot.string(attribution["origin"]) { Text("Origin: \(origin)").font(.caption).foregroundColor(.secondary) }
                    }
                }
            }
            RawDisclosure(raw: raw, initiallyExpanded: initiallyExpanded)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
    private func sectionTitle(_ title: String, count: Int) -> some View {
        Text("\(title) · \(count)").font(.subheadline.bold())
    }
}

struct EventRow: View {
    let event: [String: Any]
    let home: String?
    @State private var answerExpanded: Bool
    init(event: [String: Any], home: String?, initiallyExpanded: Bool = false) {
        self.event = event
        self.home = home
        _answerExpanded = State(initialValue: initiallyExpanded)
    }
    var body: some View {
        let input = event["input"] as? [String: Any] ?? event
        let payload = JSONSnapshot.fields(input["payload"])
        let kind = JSONSnapshot.string(input["kind"]) ?? "Event"
        let actor = JSONSnapshot.string(input["actor"]) ?? "Unknown actor"
        let text = JSONSnapshot.string(payload["question"]) ?? JSONSnapshot.string(payload["answer"]) ?? JSONSnapshot.string(payload["summary"]) ?? JSONSnapshot.string(payload["text"]) ?? JSONSnapshot.string(payload["message"])
        VStack(alignment: .leading, spacing: 3) {
            BoardDisplayText("\(kind.replacingOccurrences(of: "_", with: " ").capitalized) · \(actor)", style: .callout)
            if JSONSnapshot.string(input["conversation_id"])?.hasPrefix("fork:") == true,
               payload["answer"] is String {
                DisclosureGroup(isExpanded: $answerExpanded) { AnswerPayloadView(payload: payload) } label: { Text("Recorded answer") }
            } else if let text {
                Text(JSONSnapshot.short(text)).font(.callout).textSelection(.enabled)
            }
            if let state = JSONSnapshot.string(payload["status"]) { Text("Status: \(state)").font(.caption).foregroundColor(.secondary) }
            if let receipt = ReleaseReceipt(event: event) {
                ReleaseReceiptView(receipt: receipt, home: home)
            } else if let deployment = JSONSnapshot.string(payload["deployment"]) {
                Text("Deployment: \(deployment)").font(.caption)
            }
            if let eventID = JSONSnapshot.string(input["event_id"]) { Text(eventID).font(.caption2).foregroundColor(.secondary).textSelection(.enabled) }
        }
    }
}

struct ProductRow: View {
    let product: HistoryProduct
    @State private var expanded: Bool
    @State private var originalExpanded: Bool
    init(product: HistoryProduct, initiallyExpanded: Bool = false) {
        self.product = product
        _expanded = State(initialValue: initiallyExpanded)
        _originalExpanded = State(initialValue: initiallyExpanded)
    }
    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 6) {
                BoardDisplayText(product.provenance, style: .caption1, selectable: true)
                if let state = product.contentState { Text(verbatim: state).foregroundColor(.secondary) }
                if let content = product.formatted {
                    Text("Complete available content").font(.caption.bold())
                    BoardDisplayText(content, style: .caption1, selectable: true, monospaced: true).frame(maxWidth: .infinity, alignment: .leading)
                }
                if let original = product.original {
                    DisclosureGroup(isExpanded: $originalExpanded) {
                        BoardDisplayText(original, style: .caption1, selectable: true, monospaced: true).frame(maxWidth: .infinity, alignment: .leading)
                    } label: { Text("Original payload") }
                }
                if let rawRecord = product.rawRecord {
                    DisclosureGroup("Full product record") {
                        BoardDisplayText(rawRecord, style: .caption1, selectable: true, monospaced: true).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            VStack(alignment: .leading, spacing: 4) {
                BoardDisplayText(product.heading, style: .callout)
                if let outcome = product.outcome {
                    BoardDisplayText(outcome, style: .headline, color: .controlAccentColor)
                } else if let notice = product.outcomeNotice {
                    BoardDisplayText(notice, style: .caption1, color: .secondaryLabelColor)
                }
            }
        }
    }
}

struct AnswerView: View {
    let raw: String
    var body: some View {
        let data = JSONSnapshot(raw)
        let answer = JSONSnapshot.fields(data.object["answer"])
        let question = JSONSnapshot.fields(JSONSnapshot.fields(data.object["question"])["payload"])
        let payload = JSONSnapshot.fields(answer["payload"])
        VStack(alignment: .leading, spacing: 8) {
            if let text = JSONSnapshot.string(question["question"]) {
                Text(text).font(.subheadline.bold()).textSelection(.enabled)
            }
            if let legacyAnswer = JSONSnapshot.string(data.object["answer"]) {
                Text(legacyAnswer).textSelection(.enabled)
            } else {
                AnswerPayloadView(payload: payload)
            }
            if let id = JSONSnapshot.string(answer["event_id"]) { Text("Event: \(id)").font(.caption).foregroundColor(.secondary).textSelection(.enabled) }
            RawDisclosure(raw: raw)
        }
    }
}

struct StatusSummary: View {
    let raw: String
    var body: some View {
        let data = JSONSnapshot(raw)
        let confirmed = JSONSnapshot.fields(data.object["confirmed"])
        let fallback = JSONSnapshot.fields(data.object["fallback"])
        let deployments = JSONSnapshot.fields(data.object["deployments"])
        VStack(alignment: .leading, spacing: 10) {
            if data.object.isEmpty { Text(raw).textSelection(.enabled) }
            else {
                Text("Supervisor: \((data.object["supervisor_running"] as? Bool).map { $0 ? "running" : "not running" } ?? "unknown")").font(.headline)
                Text("Phase: \(JSONSnapshot.string(data.object["phase"]) ?? "unknown") · generation \(JSONSnapshot.string(data.object["generation"]) ?? "?")")
                Text("Confirmed: \(JSONSnapshot.string(confirmed["source"]) ?? "No release yet")")
                if let digest = JSONSnapshot.string(confirmed["sha256"]) { Text("Digest: \(digest)").font(.caption).textSelection(.enabled) }
                if let source = JSONSnapshot.string(fallback["source"]) { Text("Fallback: \(source)") }
                if let pending = JSONSnapshot.string(data.object["pending"]) { Text("Pending deployment: \(pending)") }
                if let error = JSONSnapshot.string(data.object["last_error"]) { Text(error).foregroundColor(.orange).textSelection(.enabled) }
                ForEach(deployments.keys.sorted(), id: \.self) { key in
                    let receipt = JSONSnapshot.fields(deployments[key])
                    VStack(alignment: .leading, spacing: 2) {
                        Text("\(key) · \(JSONSnapshot.string(receipt["outcome"]) ?? "unknown")").font(.callout.bold())
                        if let reason = JSONSnapshot.string(receipt["reason"]) { Text(reason).font(.caption) }
                        if let log = JSONSnapshot.string(receipt["log"]) { Text("Log: \(log)").font(.caption).textSelection(.enabled) }
                    }
                }
                RawDisclosure(raw: raw)
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}
