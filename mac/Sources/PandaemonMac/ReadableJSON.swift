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
    var body: some View {
        DisclosureGroup("Full JSON") {
            Text(raw).font(.system(.caption, design: .monospaced)).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }.font(.caption)
    }
}

struct HistoryView: View {
    let raw: String
    let home: String?
    var body: some View {
        let data = JSONSnapshot(raw)
        let events = data.array("events")
        let products = data.array("products")
        let inputs = data.array("input_products")
        let revisions = data.array("revisions")
        let attempts = data.array("attempts")
        VStack(alignment: .leading, spacing: 14) {
            if events.isEmpty && products.isEmpty && revisions.isEmpty && attempts.isEmpty { Text("No recorded history yet.").foregroundColor(.secondary) }
            if !events.isEmpty {
                sectionTitle("Activity", count: events.count)
                ForEach(Array(events.enumerated()).reversed(), id: \.offset) { _, event in
                    EventRow(event: event, home: home)
                }
            }
            if !products.isEmpty {
                sectionTitle("Outputs", count: products.count)
                ForEach(Array(products.enumerated()), id: \.offset) { _, product in ProductRow(product: product) }
            }
            if !inputs.isEmpty {
                sectionTitle("Input provenance", count: inputs.count)
                ForEach(Array(inputs.enumerated()), id: \.offset) { _, product in ProductRow(product: product) }
            }
            if !attempts.isEmpty {
                sectionTitle("Attempts", count: attempts.count)
                ForEach(Array(attempts.enumerated()).reversed(), id: \.offset) { _, attempt in
                    let worker = JSONSnapshot.string(attempt["worker"]) ?? "Unknown worker"
                    let generation = JSONSnapshot.string(attempt["generation"]) ?? "?"
                    let ended = (attempt["ended"] as? Bool) == true
                    Text("Attempt \(generation) · \(worker) · \(ended ? "ended" : "active")").font(.callout)
                }
            }
            if !revisions.isEmpty {
                sectionTitle("Revisions", count: revisions.count)
                ForEach(Array(revisions.enumerated()).reversed(), id: \.offset) { _, revision in
                    let card = JSONSnapshot.fields(revision["card"])
                    let attribution = JSONSnapshot.fields(revision["attribution"])
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Revision \(JSONSnapshot.string(card["revision"]) ?? "?") · \(JSONSnapshot.string(card["title"]) ?? "Card")").font(.callout.bold())
                        Text("\(JSONSnapshot.string(attribution["actor"]) ?? "Unknown actor") · \(JSONSnapshot.string(card["column"]) ?? "Unknown state") · \(JSONSnapshot.string(card["pause"]) ?? "Unknown priority")").font(.caption).foregroundColor(.secondary)
                        if let reason = JSONSnapshot.string(attribution["reason"]) { Text(reason).font(.caption) }
                        if let origin = JSONSnapshot.string(attribution["origin"]) { Text("Origin: \(origin)").font(.caption).foregroundColor(.secondary) }
                    }
                }
            }
            let truncated = JSONSnapshot.fields(data.object["truncated"])
            if !truncated.isEmpty { Text("Some older history was omitted by the server.").font(.caption).foregroundColor(.secondary) }
            RawDisclosure(raw: raw)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
    private func sectionTitle(_ title: String, count: Int) -> some View {
        Text("\(title) · \(count)").font(.subheadline.bold())
    }
}

struct EventRow: View {
    let event: [String: Any]
    let home: String?
    var body: some View {
        let input = event["input"] as? [String: Any] ?? event
        let payload = JSONSnapshot.fields(input["payload"])
        let kind = JSONSnapshot.string(input["kind"]) ?? "Event"
        let actor = JSONSnapshot.string(input["actor"]) ?? "Unknown actor"
        let text = JSONSnapshot.string(payload["question"]) ?? JSONSnapshot.string(payload["answer"]) ?? JSONSnapshot.string(payload["summary"]) ?? JSONSnapshot.string(payload["text"]) ?? JSONSnapshot.string(payload["message"])
        VStack(alignment: .leading, spacing: 3) {
            Text("\(kind.replacingOccurrences(of: "_", with: " ").capitalized) · \(actor)").font(.callout.bold())
            if JSONSnapshot.string(input["conversation_id"])?.hasPrefix("fork:") == true,
               payload["answer"] is String {
                DisclosureGroup("Recorded answer") { AnswerPayloadView(payload: payload) }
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
    let product: [String: Any]
    var body: some View {
        let title = JSONSnapshot.string(product["name"]) ?? "Output"
        let creator = JSONSnapshot.string(product["creator"]) ?? "Unknown creator"
        VStack(alignment: .leading, spacing: 3) {
            Text(title).font(.callout.bold())
            Text("\(JSONSnapshot.string(product["kind"]) ?? "product") · \(creator) · revision \(JSONSnapshot.string(product["revision"]) ?? "?")").font(.caption).foregroundColor(.secondary)
            if let card = JSONSnapshot.string(product["card_id"]) { Text("Produced by card #\(card)").font(.caption).foregroundColor(.secondary) }
            if let payload = JSONSnapshot.string(product["payload"]) { Text(JSONSnapshot.short(payload)).font(.caption).textSelection(.enabled) }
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
