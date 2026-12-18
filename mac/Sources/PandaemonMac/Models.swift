import Foundation

struct Waiting: Decodable, Hashable {
    let reason: String?
    let retryAt: Int64?

    enum CodingKeys: String, CodingKey {
        case reason
        case retryAt = "retry_at"
    }
}

struct FeatureBrief: Decodable, Hashable {
    let id: String
    let release: Bool?
}

struct OrdinaryContent: Decodable, Hashable {
    let description: String
    let acceptanceChecks: [String]
    let isComplete: Bool

    enum CodingKeys: String, CodingKey {
        case description
        case acceptanceChecks = "acceptance_checks"
    }
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        let description = try values.decodeIfPresent(String.self, forKey: .description)
        let checks = try values.decodeIfPresent([String].self, forKey: .acceptanceChecks)
        isComplete = description != nil && checks != nil
        self.description = description ?? ""
        acceptanceChecks = checks ?? []
    }
}

struct Card: Decodable, Identifiable, Hashable {
    let id: Int
    let parentID: Int?
    // A missing parent is not proof that this is the server's root.
    let hasExplicitNullParent: Bool
    let title: String
    let column: String
    let pause: String
    let revision: Int
    let blockedDescendants: Int
    let completedChildren: Int?
    let totalChildren: Int?
    let reasons: [String]
    let waiting: Waiting?
    let kind: String
    // Ordinary content is distinct from the runtime job description and feature brief.
    let description: String
    let acceptanceChecks: [String]
    let hasOrdinaryContent: Bool
    let jobDescription: String
    let key: String?
    let feature: FeatureBrief?
    let verificationOutcome: String?

    enum CodingKeys: String, CodingKey {
        case id, title, column, pause, revision, reasons, kind, description, waiting, key, feature
        case ordinaryContent = "ordinary_content"
        case verificationOutcome = "verification_outcome"
        case parentID = "parent_id"
        case blockedDescendants = "blocked_descendants"
        case completedChildren = "completed_children"
        case totalChildren = "total_children"
    }
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(Int.self, forKey: .id)
        parentID = try values.decodeIfPresent(Int.self, forKey: .parentID)
        if values.contains(.parentID) {
            hasExplicitNullParent = try values.decodeNil(forKey: .parentID)
        } else {
            hasExplicitNullParent = false
        }
        title = try values.decode(String.self, forKey: .title)
        column = try values.decodeIfPresent(String.self, forKey: .column) ?? "Backlog"
        pause = try values.decodeIfPresent(String.self, forKey: .pause) ?? "Normal"
        revision = try values.decodeIfPresent(Int.self, forKey: .revision) ?? 1
        blockedDescendants = try values.decodeIfPresent(Int.self, forKey: .blockedDescendants) ?? 0
        if blockedDescendants < 0 {
            throw DecodingError.dataCorruptedError(forKey: .blockedDescendants, in: values, debugDescription: "Blocked descendant count cannot be negative")
        }
        completedChildren = try values.decodeIfPresent(Int.self, forKey: .completedChildren)
        totalChildren = try values.decodeIfPresent(Int.self, forKey: .totalChildren)
        if let completed = completedChildren, completed < 0 {
            throw DecodingError.dataCorruptedError(forKey: .completedChildren, in: values, debugDescription: "Child count cannot be negative")
        }
        if let total = totalChildren, total < 0 {
            throw DecodingError.dataCorruptedError(forKey: .totalChildren, in: values, debugDescription: "Child count cannot be negative")
        }
        if let completed = completedChildren, let total = totalChildren, completed > total {
            throw DecodingError.dataCorruptedError(forKey: .completedChildren, in: values, debugDescription: "Completed child count exceeds total")
        }
        waiting = try values.decodeIfPresent(Waiting.self, forKey: .waiting)
        reasons = try values.decodeIfPresent([String].self, forKey: .reasons) ?? []
        kind = try values.decodeIfPresent(String.self, forKey: .kind) ?? "card"
        let content = try values.decodeIfPresent(OrdinaryContent.self, forKey: .ordinaryContent)
        hasOrdinaryContent = content?.isComplete == true
        jobDescription = try values.decodeIfPresent(String.self, forKey: .description) ?? ""
        description = content?.description ?? ""
        acceptanceChecks = content?.acceptanceChecks ?? []
        key = try values.decodeIfPresent(String.self, forKey: .key)
        feature = try values.decodeIfPresent(FeatureBrief.self, forKey: .feature)
        verificationOutcome = try values.decodeIfPresent(String.self, forKey: .verificationOutcome)
    }

    var waitingReason: String? {
        guard let reason = waiting?.reason,
              !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return reason
    }

    // The time gates a possible retry. It does not schedule a dispatch.
    var retryEligibility: Date? {
        guard column == "Backlog" || column == "Ready",
              pause != "Paused", reasons.isEmpty,
              let seconds = waiting?.retryAt else { return nil }
        return Date(timeIntervalSince1970: TimeInterval(seconds))
    }

    var childProgressText: String {
        guard let completedChildren, let totalChildren else { return "Child progress unavailable" }
        return "\(completedChildren) of \(totalChildren) children complete"
    }
}

struct Board: Decodable {
    let cards: [Card]
    let truncated: Int
    let totalCards: Int?
    let isComplete: Bool

    var setupEligible: Bool {
        isComplete && cards.count == 1 && cards[0].id == 1 && cards[0].hasExplicitNullParent
            && (cards[0].totalChildren ?? 0) == 0 && (cards[0].completedChildren ?? 0) == 0
    }

    enum CodingKeys: String, CodingKey {
        case cards, truncated
        case totalCards = "total_cards"
        case returnedCards = "returned_cards"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        cards = try values.decode([Card].self, forKey: .cards)
        if let returnedCards = try values.decodeIfPresent(Int.self, forKey: .returnedCards),
           returnedCards != cards.count {
            throw DecodingError.dataCorruptedError(forKey: .returnedCards, in: values, debugDescription: "Returned card count does not match cards")
        }
        guard Set(cards.map(\.id)).count == cards.count else {
            throw DecodingError.dataCorruptedError(forKey: .cards, in: values, debugDescription: "Duplicate card IDs")
        }
        let explicitTruncated = try values.decodeIfPresent(Int.self, forKey: .truncated)
        if let explicitTruncated, explicitTruncated < 0 {
            throw DecodingError.dataCorruptedError(forKey: .truncated, in: values, debugDescription: "Omitted card count cannot be negative")
        }
        totalCards = try values.decodeIfPresent(Int.self, forKey: .totalCards)
        isComplete = totalCards == cards.count || explicitTruncated == 0
        if let totalCards {
            guard totalCards >= cards.count else {
                throw DecodingError.dataCorruptedError(forKey: .totalCards, in: values, debugDescription: "Board total is less than returned card count")
            }
            if let explicitTruncated, totalCards - cards.count != explicitTruncated {
                throw DecodingError.dataCorruptedError(forKey: .totalCards, in: values, debugDescription: "Board total is inconsistent with omitted card count")
            }
        }
        truncated = explicitTruncated ?? 0
    }
}

struct BoardTree {
    let cards: [Card]

    func children(of id: Int?) -> [Card] { cards.filter { $0.parentID == id } }
    func card(_ id: Int?) -> Card? { cards.first { $0.id == id } }

    // Presentation only: do not move the parent or treat Done as a favorable verdict.
    func featureProgress(_ parent: Card) -> String? {
        guard parent.kind == "project", parent.key == "feature", let feature = parent.feature,
              let total = parent.totalChildren, let done = parent.completedChildren, total > 0 else { return nil }
        let committed = children(of: parent.id).filter { $0.column != "Ideas" }
        let verification = committed.filter { $0.kind == "verification" && $0.key == "verify" }
        // A globally truncated response is fine only if this feature's committed
        // children are all present; otherwise even uniqueness isn't established.
        var outcome: String?
        if committed.count == total, committed.filter({ $0.column == "Done" }).count == done,
           verification.count == 1, let check = verification.first,
           check.feature == feature, check.column == "Done" {
            outcome = check.verificationOutcome
        }
        let status: String
        switch outcome {
        case "passed": status = "Development verification passed"
        case "failed": status = "Development verification failed"
        default:
            guard done == total else { return nil }
            status = "All committed children are Done; check their outcomes"
        }
        if feature.release == true {
            return status + ". See the release card for supervised release status."
        }
        return status
    }
    func topLevelRoot(of id: Int?) -> Card? {
        guard let root = breadcrumb(id).first, root.hasExplicitNullParent else { return nil }
        return root
    }

    func breadcrumb(_ id: Int?) -> [Card] {
        var result: [Card] = []
        var next = id
        var seen = Set<Int>()
        while let current = next, seen.insert(current).inserted, let card = card(current) {
            result.append(card)
            next = card.parentID
        }
        return result.reversed()
    }
}

enum BoardColumn: String, CaseIterable {
    case ideas = "Ideas", backlog = "Backlog", ready = "Ready", inProgress = "InProgress", blocked = "Blocked", done = "Done"
    var label: String { self == .inProgress ? "In progress" : rawValue }
}
