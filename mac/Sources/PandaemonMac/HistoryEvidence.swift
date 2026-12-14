import Foundation
import CoreFoundation

// A presentation model for the actual response, not a shortened preview. Each
// product owns its own metadata and content; no selected-card data is used.
struct HistoryProduct {
    let role: String
    let provenance: String
    let verdict: String?
    let outcomeNotice: String?
    let formatted: String?
    let original: String?
    let contentState: String?
    let rawRecord: String?

    var heading: String { "\(role) · \(provenance)" }
    var outcome: String? { verdict.map { "Recorded outcome: \($0)" } }

    init(_ value: Any, role: String) {
        self.role = role
        guard let product = value as? [String: Any] else {
            provenance = "Unknown provenance"
            verdict = nil
            outcomeNotice = nil
            formatted = Self.serialize(value)
            original = nil
            rawRecord = nil
            contentState = "Unsupported product record; showing available raw value."
            return
        }
        rawRecord = Self.serialize(product)
        let fields = [("Product", "id"), ("Producer card", "card_id"), ("Revision", "revision"),
                      ("Kind", "kind"), ("Name", "name"), ("Creator", "creator")]
        let parts = fields.compactMap { pair -> String? in
            let (label, key) = pair
            guard let value = product[key] else { return nil }
            let text: String?
            if let string = value as? String {
                text = string.isEmpty ? nil : string
            } else if ["id", "card_id", "revision"].contains(key), let number = value as? NSNumber,
                      CFGetTypeID(number) != CFBooleanGetTypeID() {
                text = number.stringValue
            } else {
                text = nil
            }
            guard let text else { return nil }
            return "\(label): \(text)"
        }
        provenance = parts.isEmpty ? "Unknown provenance" : parts.joined(separator: " · ")
        let payload = product["payload"]
        let text = payload as? String
        // Only format structured JSON. Numeric, quoted and other plain text
        // payloads are shown exactly as recorded.
        let parsed = text.flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) }
        let result = (parsed ?? payload) as? [String: Any]
        let recorded = result?["verdict"] as? String
        let kind = product["kind"] as? String
        let known = ["approved", "changes_requested", "passed", "failed", "delivered"]
        verdict = recorded.flatMap { known.contains($0) ? $0 : nil }
        if verdict != nil {
            outcomeNotice = nil
        } else if result?["verdict"] != nil {
            outcomeNotice = "Recorded outcome unrecognized. See content."
        } else if kind == "review" || kind == "verification" {
            outcomeNotice = "Recorded outcome unavailable."
        } else {
            outcomeNotice = nil
        }

        if let text, !text.isEmpty {
            let pretty = parsed.map(Self.serialize) ?? text
            formatted = pretty
            original = pretty.utf8.elementsEqual(text.utf8) ? nil : text
            contentState = nil
        } else if let payload, !(payload is NSNull), text == nil {
            formatted = Self.serialize(payload)
            original = nil
            contentState = "Unexpected payload type; showing available serialized value."
        } else {
            formatted = nil
            original = nil
            contentState = text == nil ? "Content unavailable." : "Empty content."
        }
    }

    static func serialize(_ value: Any) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.prettyPrinted, .sortedKeys, .fragmentsAllowed]),
              let text = String(data: data, encoding: .utf8) else { return "Unable to serialize available value." }
        return text
    }
}

struct HistoryEvidence {
    static let collections = ["events", "revisions", "products", "input_products", "attempts", "dependencies"]
    let raw: String
    let object: [String: Any]?
    let outputs: [HistoryProduct]
    let inputs: [HistoryProduct]
    let notices: [String]
    let isEmpty: Bool

    func records(_ key: String) -> [[String: Any]] {
        (object?[key] as? [Any] ?? []).compactMap { $0 as? [String: Any] }
    }

    init(raw: String) {
        self.raw = raw
        guard let value = try? JSONSerialization.jsonObject(with: Data(raw.utf8), options: [.fragmentsAllowed]),
              let object = value as? [String: Any] else {
            self.object = nil; outputs = []; inputs = []; isEmpty = false
            notices = ["History response unavailable or unsupported; see Full JSON for the raw response."]
            return
        }
        self.object = object
        outputs = (object["products"] as? [Any] ?? []).map { HistoryProduct($0, role: "Output") }
        inputs = (object["input_products"] as? [Any] ?? []).map { HistoryProduct($0, role: "Input") }
        var messages: [String] = []
        var allKnownEmpty = true
        for key in Self.collections {
            guard let array = object[key] as? [Any] else {
                messages.append("History section \(key) unavailable or unsupported; completeness unknown.")
                allKnownEmpty = false
                continue
            }
            if !array.isEmpty { allKnownEmpty = false }
            if !["products", "input_products"].contains(key), array.contains(where: { !($0 is [String: Any]) }) {
                messages.append("History section \(key) contains unsupported entries; see Full JSON.")
            }
        }
        var omissionsKnownEmpty = false
        if let truncated = object["truncated"] as? [String: Any] {
            omissionsKnownEmpty = true
            for key in truncated.keys.sorted() {
                let value = truncated[key]!
                if !Self.collections.contains(key) {
                    messages.append("Unknown history omission collection \(key); completeness unknown.")
                    omissionsKnownEmpty = false
                }
                if let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
                   number.doubleValue.isFinite, number.doubleValue >= 0,
                   number.doubleValue.rounded(.down) == number.doubleValue {
                    if number.doubleValue > 0 {
                        omissionsKnownEmpty = false
                        messages.append("Partial history: server omitted \(number.stringValue) from \(key).")
                    }
                } else {
                    omissionsKnownEmpty = false
                    messages.append("History omission information for \(key) is unsupported; completeness unknown.")
                }
            }
        } else {
            messages.append("History omission information unavailable or unsupported; completeness unknown.")
        }
        // The server returns a deduplicated transitive collection. Only report
        // missing pins, never attach a returned product to a particular parent.
        let returned = Set((object["input_products"] as? [Any] ?? []).compactMap { value -> String? in
            guard let product = value as? [String: Any] else { return nil }
            return Self.pin(id: product["id"], revision: product["revision"])
        })
        var missing = Set<String>()
        for key in ["products", "input_products", "attempts"] {
            for value in object[key] as? [Any] ?? [] {
                guard let record = value as? [String: Any] else { continue }
                for value in record["inputs"] as? [Any] ?? [] {
                    guard let pin = value as? [String: Any] else { continue }
                    if let identity = Self.pin(id: pin["product_id"], revision: pin["revision"]), !returned.contains(identity) {
                        missing.insert(identity)
                    }
                }
            }
        }
        if !missing.isEmpty {
            messages.append("Referenced input evidence not returned: \(missing.sorted().joined(separator: ", ")). It may have been omitted by the server.")
        }
        notices = messages
        isEmpty = allKnownEmpty && omissionsKnownEmpty && missing.isEmpty
    }

    private static func pin(id: Any?, revision: Any?) -> String? {
        func identityPart(_ value: Any?) -> String? {
            if let string = value as? String, !string.isEmpty { return string }
            guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
            return number.stringValue
        }
        guard let id = identityPart(id), let revision = identityPart(revision) else { return nil }
        return "product \(id) revision \(revision)"
    }
}
