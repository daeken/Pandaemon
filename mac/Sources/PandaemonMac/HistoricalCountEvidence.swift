import CoreFoundation
import Foundation

/// A presentation model for one saved verification snapshot. This does not
/// attest the run or resolve any fixture ID against a board.
struct HistoricalCountEvidence {
    let cases: [CountCase]

    init?(trace: [String: Any], verificationPath: [String: Any]) {
        guard positiveInteger(trace["version"]) == 1,
              let envelope = exactFields(verificationPath["historical_count_evidence"], ["version", "provenance", "cases"]),
              positiveInteger(envelope["version"]) == 1,
              envelope["provenance"] as? String == "verifier_attested",
              let entries = envelope["cases"] as? [[String: Any]], (1...8).contains(entries.count),
              let integration = RecordedCitation(verificationPath["integration"]),
              let verification = RecordedCitation(verificationPath["verification"]),
              integration.kind == "integration", integration.name == "integrated-revision",
              verification.kind == "verification", verification.name == "verification-result",
              verification.result["verdict"] as? String == "passed",
              let commit = fullCommit(integration.result["commit"]),
              verification.result["commit"] as? String == commit,
              verification.pins(integration),
              let implementation = RecordedCitation(trace["implementation"]),
              implementation.kind == "implementation", implementation.name == "implementation",
              integration.pins(implementation),
              let reviewed = trace["reviewed_definitions"] as? [[String: Any]] else { return nil }

        let citations = reviewed.compactMap(ReviewedRule.init)
        var decoded: [CountCase] = []
        var parents: [Int: Int] = [:]
        var columns: [Int: Column] = [:]
        var identities: Set<CaseIdentity> = []
        for entry in entries {
            guard let item = CountCase(entry, reviewed: citations),
                  implementation.pins(item.sources.definition), implementation.pins(item.sources.review),
                  verification.pins(item.sources.definition), verification.pins(item.sources.review),
                  identities.insert(CaseIdentity(rule: item.rule, root: item.lineage[0], subject: item.subject)).inserted,
                  columns[item.subject, default: item.column] == item.column else { return nil }
            columns[item.subject] = item.column
            for (parent, child) in zip(item.lineage, item.lineage.dropFirst()) {
                guard parents[child, default: parent] == parent else { return nil }
                parents[child] = parent
            }
            decoded.append(item)
        }
        for start in parents.keys {
            var seen = Set<Int>()
            var node: Int? = start
            while let id = node {
                guard seen.insert(id).inserted else { return nil }
                node = parents[id]
            }
        }
        cases = decoded
    }

    struct CountCase {
        fileprivate let rule: Rule
        let lineage: [Int]
        fileprivate let column: Column
        private let expected: Contribution
        private let observed: Contribution
        fileprivate let sources: ReviewedRule

        fileprivate init?(_ entry: [String: Any], reviewed: [ReviewedRule]) {
            guard let fields = exactFields(entry, ["rule", "lineage", "column", "expected", "observed"]),
                  let ruleFields = exactFields(fields["rule"], ["id", "definition", "review"]),
                  let rule = (ruleFields["id"] as? String).flatMap(Rule.init),
                  let definition = Pin(ruleFields["definition"], exact: true),
                  let review = Pin(ruleFields["review"], exact: true),
                  let path = fields["lineage"] as? [Any], (2...8).contains(path.count),
                  let column = (fields["column"] as? String).flatMap(Column.init),
                  let expected = Contribution(fields["expected"], rule: rule),
                  let observed = Contribution(fields["observed"], rule: rule), expected == observed
            else { return nil }
            let lineage = path.compactMap(positiveInteger)
            guard Set(lineage).count == path.count,
                  expected == rule.expected(for: column, direct: path.count == 2) else { return nil }
            let sources = reviewed.filter { $0.definition.pin == definition && $0.review.pin == review && $0.rules.contains(rule) }
            guard sources.count == 1, let source = sources.first else { return nil }
            self.rule = rule
            self.lineage = lineage
            self.column = column
            self.expected = expected
            self.observed = observed
            self.sources = source
        }

        fileprivate var subject: Int { lineage[lineage.count - 1] }
        var title: String { rule.title }
        var fixturePath: String { "Fixture path (parent to subject): " + lineage.map { "#\($0)" }.joined(separator: " → ") }
        var subjectColumn: String { "Fixture subject column: \(column.rawValue)" }
        var expectedText: String { "Expected contribution: \(expected.text)" }
        var observedText: String { "Observed contribution: \(observed.text)" }
        var definition: EvidenceCitation { sources.definition.citation }
        var review: EvidenceCitation { sources.review.citation }
    }
}

fileprivate enum Rule: String {
    case direct = "direct_committed_children"
    case blocked = "explicitly_blocked_descendants"

    var title: String {
        switch self {
        case .direct: return "Direct committed children"
        case .blocked: return "Explicitly blocked descendants"
        }
    }

    // Validate the supplied expectation against the supplied *historical* facts.
    // Never synthesize an observation or read present-day board state.
    func expected(for column: Column, direct: Bool) -> Contribution {
        switch self {
        case .direct: return .children(completed: direct && column == .done, committed: direct && column != .ideas)
        case .blocked: return .blocked(column == .blocked)
        }
    }
}

fileprivate enum Column: String {
    case ideas = "Ideas", backlog = "Backlog", ready = "Ready", inProgress = "InProgress", blocked = "Blocked", done = "Done"
}

private enum Contribution: Equatable {
    case children(completed: Bool, committed: Bool)
    case blocked(Bool)

    init?(_ value: Any?, rule: Rule) {
        switch rule {
        case .direct:
            guard let fields = exactFields(value, ["completed", "committed"]),
                  let completed = boolean(fields["completed"]), let committed = boolean(fields["committed"]) else { return nil }
            self = .children(completed: completed, committed: committed)
        case .blocked:
            guard let fields = exactFields(value, ["blocked"]), let blocked = boolean(fields["blocked"]) else { return nil }
            self = .blocked(blocked)
        }
    }

    var text: String {
        switch self {
        case let .children(completed, committed): return "\(completed ? 1 : 0) completed, \(committed ? 1 : 0) committed"
        case let .blocked(blocked): return "\(blocked ? 1 : 0) explicitly blocked"
        }
    }
}

private struct CaseIdentity: Hashable {
    let rule: Rule
    let root: Int
    let subject: Int
}

fileprivate struct ReviewedRule {
    let definition: RecordedCitation
    let review: RecordedCitation
    let rules: Set<Rule>

    init?(_ path: [String: Any]) {
        guard let definition = RecordedCitation(path["definition"]),
              [("specification", "specification"), ("revision", "revised-work")].contains(where: { $0 == (definition.kind, definition.name) }),
              let review = RecordedCitation(path["review"]), review.kind == "review", review.name == "approved-specification",
              review.result["verdict"] as? String == "approved", review.pins(definition),
              let declared = definition.result["count_rules_v1"] as? [String], (1...2).contains(declared.count) else { return nil }
        let rules = Set(declared.compactMap(Rule.init))
        guard rules.count == declared.count else { return nil }
        self.definition = definition
        self.review = review
        self.rules = rules
    }
}

fileprivate struct RecordedCitation {
    let citation: EvidenceCitation
    let pin: Pin
    let name: String
    let kind: String
    let result: [String: Any]
    private let inputs: [Pin]

    init?(_ value: Any?) {
        guard let fields = value as? [String: Any], positiveInteger(fields["card_id"]) != nil,
              let pin = Pin(fields, exact: false), let citation = EvidenceCitation(fields),
              let name = fields["name"] as? String, let kind = fields["kind"] as? String,
              let result = fields["result"] as? [String: Any], let rawInputs = fields["inputs"] as? [[String: Any]] else { return nil }
        let inputs = rawInputs.compactMap { Pin($0, exact: true) }
        guard inputs.count == rawInputs.count else { return nil }
        self.citation = citation
        self.pin = pin
        self.name = name
        self.kind = kind
        self.result = result
        self.inputs = inputs
    }

    func pins(_ other: RecordedCitation) -> Bool { inputs.contains(other.pin) }
}

fileprivate struct Pin: Equatable {
    let product: Int
    let revision: Int

    init?(_ value: Any?, exact: Bool) {
        guard let fields = exact ? exactFields(value, ["product_id", "revision"]) : value as? [String: Any],
              let product = positiveInteger(fields["product_id"]), let revision = positiveInteger(fields["revision"]) else { return nil }
        self.product = product
        self.revision = revision
    }
}

private func fullCommit(_ value: Any?) -> String? {
    guard let commit = value as? String, [40, 64].contains(commit.utf8.count),
          commit.utf8.allSatisfy({ (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0) })
    else { return nil }
    return commit
}

private func exactFields(_ value: Any?, _ keys: Set<String>) -> [String: Any]? {
    guard let fields = value as? [String: Any], Set(fields.keys) == keys else { return nil }
    return fields
}

// NSNumber bridges true, 1 and 1.0 to Swift Int; the wire contract does not.
private func positiveInteger(_ value: Any?) -> Int? {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
          !["d", "f"].contains(String(cString: number.objCType)), let integer = value as? Int, integer > 0 else { return nil }
    return integer
}

private func boolean(_ value: Any?) -> Bool? {
    guard let number = value as? NSNumber, CFGetTypeID(number) == CFBooleanGetTypeID() else { return nil }
    return number.boolValue
}
