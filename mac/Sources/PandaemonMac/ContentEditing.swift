import Foundation
import Combine

// Swift String equality folds canonical equivalents; authoring preserves exact input.
func contentEqual(_ lhs: String, _ rhs: String) -> Bool { lhs.utf8.elementsEqual(rhs.utf8) }
func contentEqual(_ lhs: [String], _ rhs: [String]) -> Bool {
    lhs.count == rhs.count && zip(lhs, rhs).allSatisfy { contentEqual($0.0, $0.1) }
}

// Rows have identity independent of their text: duplicates and blank checks are real rows.
struct CheckRow: Identifiable, Equatable {
    let id: UUID
    var text: String
    init(_ text: String) { id = UUID(); self.text = text }
}

extension Array where Element == CheckRow {
    mutating func moveCheck(_ id: UUID, by offset: Int) {
        guard let index = firstIndex(where: { $0.id == id }), indices.contains(index + offset) else { return }
        swapAt(index, index + offset)
    }
}

struct ContentDraft {
    let cardID: Int
    var revision: Int
    var baseDescription: String
    var baseChecks: [String]
    var description: String
    var rows: [CheckRow]
    var saving = false
    var needsReview = false
    var currentAvailable = false
    var confirmedRevision: Int?
    var refreshError: String?
    var notice: String?

    init(_ card: Card) {
        cardID = card.id
        revision = card.revision
        baseDescription = card.description
        baseChecks = card.acceptanceChecks
        description = card.description
        rows = card.acceptanceChecks.map(CheckRow.init)
    }
    var checks: [String] { rows.map(\.text) }
    var dirty: Bool { !contentEqual(description, baseDescription) || !contentEqual(checks, baseChecks) }

    mutating func observe(_ card: Card?) {
        guard !saving else { return }
        refreshError = nil
        guard let card else {
            if dirty || needsReview {
                needsReview = true
                currentAvailable = false
                refreshError = "Current card is unavailable (the board may be truncated)."
            }
            return
        }
        guard card.revision >= (confirmedRevision ?? revision) else {
            needsReview = true
            currentAvailable = false
            refreshError = "The refresh returned an older revision. Refresh before review."
            return
        }
        if needsReview {
            if confirmedRevision != nil {
                if card.hasOrdinaryContent && contentEqual(card.description, description) && contentEqual(card.acceptanceChecks, checks) {
                    self = ContentDraft(card)
                    notice = "Saved; showing refreshed board content."
                    return
                }
                notice = "Write acknowledged, but current content differs or is unavailable on this server. Review before editing again."
            }
            currentAvailable = true
        } else if card.revision != revision {
            if dirty {
                needsReview = true
                currentAvailable = true
                notice = "The card changed since this draft began. Review current content before saving."
            } else {
                self = ContentDraft(card)
            }
        }
    }

    // Explicit reapply retains only the fields the user changed, not stale copies
    // of unmodified fields. The user must then choose Save again.
    mutating func reapply(to card: Card) {
        let changedDescription = !contentEqual(description, baseDescription)
        let changedChecks = !contentEqual(checks, baseChecks)
        if !changedDescription { description = card.description }
        if !changedChecks { rows = card.acceptanceChecks.map(CheckRow.init) }
        revision = card.revision
        baseDescription = card.description
        baseChecks = card.acceptanceChecks
        needsReview = false
        currentAvailable = false
        confirmedRevision = nil
        refreshError = nil
        notice = "Draft reapplied to revision \(card.revision). Review and save deliberately."
    }

    func updateArguments() -> [String]? {
        guard dirty else { return nil }
        var args = ["update", String(cardID), "--revision", String(revision), "--actor", "Sera"]
        if !contentEqual(description, baseDescription) {
            args.append(description.isEmpty ? "--clear-description" : "--description=\(description)")
        }
        if !contentEqual(checks, baseChecks) {
            if checks.isEmpty { args.append("--clear-acceptance-checks") }
            else { args.append(contentsOf: checks.map { "--acceptance-check=\($0)" }) }
        }
        return args
    }
}

enum ContentArguments {
    static func add(parent: Int, title: String, column: String, description: String, checks: [String]) -> [String] {
        var args = ["add", String(parent), "--title=\(title)", "--actor", "Sera", "--column", column]
        if !description.isEmpty { args.append("--description=\(description)") }
        args.append(contentsOf: checks.map { "--acceptance-check=\($0)" })
        return args
    }
    static func containsNUL(_ args: [String]) -> Bool { args.contains { $0.utf8.contains(0) } }
}

struct MutationReceipt: Decodable {
    let id: Int
    let revision: Int

    static func decode(_ data: Data, expectedID: Int?, after revision: Int?, legacyAdd: (parent: Int, title: String, column: String)? = nil) throws -> MutationReceipt {
        guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              object["id"] != nil, object["revision"] != nil,
              object.count == 2 || (legacyAdd.map { legacy in
                  object["title"] as? String == legacy.title && object["parent_id"] as? Int == legacy.parent &&
                      (object["column"] as? String)?.lowercased() == legacy.column.lowercased()
              } ?? false) else {
            throw CLIError.invalidOutput("Invalid mutation receipt; inspect the board before retrying.")
        }
        let receipt = try JSONDecoder().decode(MutationReceipt.self, from: data)
        guard receipt.id > 0, receipt.revision > 0,
              expectedID == nil || receipt.id == expectedID,
              revision.map({ receipt.revision > $0 }) ?? true else {
            throw CLIError.invalidOutput("Invalid mutation receipt; inspect the board before retrying.")
        }
        return receipt
    }
}

// The sheet and tests submit this same draft. A receipt blocks resubmission,
// but only a matching board read dismisses a content-bearing Add.
@MainActor
final class AddDraft: ObservableObject, Identifiable {
    let id = UUID()
    let parent: Int
    @Published var title = ""
    @Published var column = "backlog"
    @Published var description = ""
    @Published var rows: [CheckRow] = []
    @Published var notice: String?
    @Published var needsInspection = false
    @Published var submitting = false
    @Published var completed = false
    @Published var receipt: MutationReceipt?

    init(parent: Int) { self.parent = parent }

    var trimmedTitle: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    var checks: [String] { rows.map(\.text) }
    var hasContent: Bool { !description.isEmpty || !rows.isEmpty }
    var canSubmit: Bool { !submitting && receipt == nil && !needsInspection && !trimmedTitle.isEmpty }

    func matches(_ card: Card) -> Bool {
        card.parentID == parent && card.hasOrdinaryContent && contentEqual(card.title, trimmedTitle) &&
            contentEqual(card.description, description) && contentEqual(card.acceptanceChecks, checks)
    }
}
