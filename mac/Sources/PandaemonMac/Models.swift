import Foundation

struct Card: Decodable, Identifiable, Hashable {
    let id: Int
    let parentID: Int?
    let title: String
    let column: String
    let pause: String
    let revision: Int
    let blockedDescendants: Int
    let reasons: [String]
    let kind: String
    let description: String

    enum CodingKeys: String, CodingKey {
        case id, title, column, pause, revision, reasons, kind, description
        case parentID = "parent_id"
        case blockedDescendants = "blocked_descendants"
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
        reasons = try values.decodeIfPresent([String].self, forKey: .reasons) ?? []
        kind = try values.decodeIfPresent(String.self, forKey: .kind) ?? "card"
        description = try values.decodeIfPresent(String.self, forKey: .description) ?? ""
    }
}

struct Board: Decodable { let cards: [Card] }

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
