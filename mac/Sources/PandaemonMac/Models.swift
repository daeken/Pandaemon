import Foundation

struct Waiting: Decodable, Hashable {
    let reason: String?
    let retryAt: Int64?

    enum CodingKeys: String, CodingKey {
        case reason
        case retryAt = "retry_at"
    }
}

struct Card: Decodable, Identifiable, Hashable {
    let id: Int
    let parentID: Int?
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
    let description: String

    enum CodingKeys: String, CodingKey {
        case id, title, column, pause, revision, reasons, kind, description, waiting
        case parentID = "parent_id"
        case blockedDescendants = "blocked_descendants"
        case completedChildren = "completed_children"
        case totalChildren = "total_children"
    }
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(Int.self, forKey: .id)
        parentID = try values.decodeIfPresent(Int.self, forKey: .parentID)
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
        description = try values.decodeIfPresent(String.self, forKey: .description) ?? ""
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
        let explicitTruncated = try values.decodeIfPresent(Int.self, forKey: .truncated)
        truncated = explicitTruncated ?? 0
        if truncated < 0 {
            throw DecodingError.dataCorruptedError(forKey: .truncated, in: values, debugDescription: "Omitted card count cannot be negative")
        }
        totalCards = try values.decodeIfPresent(Int.self, forKey: .totalCards)
        if let totalCards {
            guard totalCards >= cards.count else {
                throw DecodingError.dataCorruptedError(forKey: .totalCards, in: values, debugDescription: "Board total is less than returned card count")
            }
            if let explicitTruncated, totalCards - cards.count != explicitTruncated {
                throw DecodingError.dataCorruptedError(forKey: .totalCards, in: values, debugDescription: "Board total is inconsistent with omitted card count")
            }
        }
    }
}

struct BoardTree {
    let cards: [Card]

    func children(of id: Int?) -> [Card] { cards.filter { $0.parentID == id } }
    func card(_ id: Int?) -> Card? { cards.first { $0.id == id } }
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
