import Foundation
import SwiftUI

enum BoardReadState: Equatable {
    case waiting
    case connected
    case uninitialized
    case unconfirmed
    case failed(String)
}

private struct BootstrapReceipt: Decodable {
    let feature: Int
    let planning: Int
    let ideas: [Int]

    static func read(_ data: Data) throws -> Self {
        guard let receipt = try? JSONDecoder().decode(Self.self, from: data),
              !receipt.ideas.isEmpty,
              receipt.ids.allSatisfy({ $0 > 1 }),
              Set(receipt.ids).count == receipt.ids.count else {
            throw CLIError.invalidOutput("Could not read the Bootstrap receipt.")
        }
        return receipt
    }

    private var ids: [Int] { [feature, planning] + ideas }

    func isVisible(on board: Board) -> Bool {
        board.cards.contains { $0.id == feature && $0.parentID == 1 }
            && board.cards.contains { $0.id == planning && $0.parentID == feature }
            && ideas.allSatisfy { id in board.cards.contains { $0.id == id && $0.parentID == 1 } }
    }
}

@MainActor
final class Store: ObservableObject {
    @Published var cards: [Card] = []
    @Published var truncated = 0
    @Published var totalCards: Int?
    @Published var currentID: Int?
    @Published var selectedID: Int?
    @Published var error: String?
    @Published var busy = false
    @Published var loading = false
    @Published private(set) var boardRead: BoardReadState = .waiting
    @Published private(set) var bootstrapNotice: String?
    private var bootstrapAttempted = false
    private var bootstrapReceipt: BootstrapReceipt?
    private var setupGeneration: Int?
    @Published var history = ""
    @Published var historyError: String?
    @Published var answer = ""
    @Published var status = ""
    @Published var detailLoading = false
    // Drafts survive selection and board navigation; they are never keyed by view lifetime.
    @Published private(set) var contentDrafts: [Int: ContentDraft] = [:]
    private var contentError: String?
    private var pendingAdd: AddDraft?
    private let cli: CLI
    private let loadBoard: () throws -> Board
    private let runMutation: ([String]) throws -> Data
    private let boardQueue: DispatchQueue
    private let readHistory: (Int) throws -> String

    init(cli: CLI = CLI(), loadBoard: (() throws -> Board)? = nil, runMutation: (([String]) throws -> Data)? = nil,
         boardQueue: DispatchQueue = .global(qos: .userInitiated), readHistory: ((Int) throws -> String)? = nil) {
        self.cli = cli
        self.loadBoard = loadBoard ?? { try cli.board() }
        self.runMutation = runMutation ?? { try cli.run($0) }
        self.boardQueue = boardQueue
        self.readHistory = readHistory ?? { String(decoding: try cli.run(["history", String($0)]), as: UTF8.self) }
    }

    private func apply(_ board: Board) {
        cards = board.cards
        truncated = board.truncated
        totalCards = board.totalCards
        if !contentDrafts.isEmpty {
            let byID = Dictionary(board.cards.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            contentDrafts = contentDrafts.mapValues { current in
                var draft = current
                draft.observe(byID[draft.cardID])
                return draft
            }
        }
        if let card = selected { beginContent(card) }
        if let draft = pendingAdd, let receipt = draft.receipt {
            if let card = board.cards.first(where: { $0.id == receipt.id && $0.revision >= receipt.revision }),
               draft.matches(card) {
                draft.completed = true
                draft.notice = nil
                pendingAdd = nil
            } else {
                draft.notice = "Add acknowledged as #\(receipt.id), but its content could not be verified. The card may be omitted, changed, or on an incompatible server. Refresh or inspect it; do not Add again."
            }
        }
    }

    private var detailGeneration = 0
    // Shared by normal refreshes and mutation results (including recovery loads).
    private var boardGeneration = 0
    @Published private(set) var refreshing = false
    private var refreshPending = false

    var tree: BoardTree { BoardTree(cards: cards) }
    var selected: Card? { tree.card(selectedID) }
    var releaseLogHome: String? { cli.durableHome }

    var boardHome: String? { cli.environment["PANDA_SOCKET"] ?? cli.durableHome }
    var boardFailure: String? {
        if case .failed(let detail) = boardRead { return detail }
        return nil
    }
    var canBootstrap: Bool {
        boardRead == .uninitialized && setupGeneration == boardGeneration
            && !refreshing && !refreshPending && !busy && !bootstrapAttempted
    }

    func refresh(replacingInFlight: Bool = true) {
        if refreshing {
            // An explicit Retry needs a new observation. Poll ticks coalesce without
            // starving slow reads; only the next actual poll advances the generation.
            if replacingInFlight { boardGeneration += 1 }
            refreshPending = true
            return
        }
        boardGeneration += 1
        let generation = boardGeneration
        refreshing = true
        loading = cards.isEmpty
        let loadBoard = loadBoard
        boardQueue.async {
            let result = Result { try loadBoard() }
            DispatchQueue.main.async {
                self.refreshing = false
                self.loading = false
                if self.boardGeneration == generation {
                    switch result {
                    case .success(let board):
                        self.acceptBoard(board)
                        self.error = self.contentError
                    case .failure(let error):
                        self.boardRead = .failed(error.localizedDescription)
                        let message = "Refresh failed: \(error.localizedDescription)"
                        self.error = self.contentError.map { $0 + " " + message } ?? error.localizedDescription
                        for id in Array(self.contentDrafts.keys) {
                            guard var draft = self.contentDrafts[id], draft.needsReview else { continue }
                            draft.currentAvailable = false
                            draft.refreshError = message
                            self.contentDrafts[id] = draft
                        }
                        if let draft = self.pendingAdd, let receipt = draft.receipt {
                            draft.notice = "Add acknowledged as #\(receipt.id), but not verified. " + message
                        }
                    }
                }
                // Even a stale completion must let the pending refresh run.
                if self.refreshPending {
                    self.refreshPending = false
                    self.refresh()
                }
            }
        }
    }

    private func acceptBoard(_ board: Board) {
        let unconfirmed = board.cards.count <= 1 && !board.setupEligible
        // An inconclusive near-empty response is not evidence that loaded projects vanished.
        if !unconfirmed || (cards.count <= 1 && !board.cards.isEmpty) {
            apply(board)
            if tree.card(currentID) == nil {
                currentID = cards.first(where: { $0.id == 1 && $0.hasExplicitNullParent })?.id
                    ?? cards.first(where: { $0.parentID == nil })?.id
                clearSelection()
            }
        }
        boardRead = board.setupEligible ? .uninitialized : unconfirmed ? .unconfirmed : .connected
        setupGeneration = board.setupEligible ? boardGeneration : nil
        if let receipt = bootstrapReceipt {
            if receipt.isVisible(on: board) {
                bootstrapNotice = "Bootstrap completed. The development graph is on the board."
                bootstrapReceipt = nil
            } else {
                bootstrapNotice = "Bootstrap was acknowledged, but its graph is not yet confirmed on this board. Inspect or retry the board read; do not repeat Bootstrap."
            }
        }
    }

    func bootstrap() {
        guard canBootstrap else { return }
        bootstrapAttempted = true
        busy = true
        bootstrapNotice = "Bootstrap requested…"
        let run = runMutation
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try BootstrapReceipt.read(run(["bootstrap"])) }
            DispatchQueue.main.async {
                self.busy = false
                // A read during the write may not include its effects. The result is
                // operation evidence only; never let it replace a board observation.
                switch result {
                case .success(let receipt):
                    self.bootstrapReceipt = receipt
                    self.bootstrapNotice = "Bootstrap acknowledged. Checking the board…"
                case .failure(let error):
                    self.bootstrapNotice = "Bootstrap failed or its outcome is unknown: \(error.localizedDescription) Inspect the board; do not repeat Bootstrap without checking its outcome."
                }
                self.refresh()
            }
        }
    }

    func open(_ id: Int) { currentID = id; clearSelection() }

    func clearSelection() {
        detailGeneration += 1
        selectedID = nil
        detailLoading = false
        history = ""
        historyError = nil
        answer = ""
    }
    func select(_ id: Int) {
        selectedID = id; history = ""; historyError = nil; answer = ""
        if let card = selected { beginContent(card) }
        loadHistory(id)
    }

    func loadHistory(_ id: Int) {
        detailGeneration += 1
        let generation = detailGeneration
        detailLoading = true
        historyError = nil
        let readHistory = readHistory
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try readHistory(id) }
            DispatchQueue.main.async {
                guard self.detailGeneration == generation, self.selectedID == id else { return }
                self.detailLoading = false
                switch result {
                case .success(let text): self.history = text; self.historyError = nil
                case .failure(let error): self.history = ""; self.historyError = "History unavailable: \(error.localizedDescription)"
                }
            }
        }
    }

    func mutate(_ args: [String], after: (() -> Void)? = nil) {
        guard args.first != "bootstrap", !busy else { return }
        busy = true
        let runMutation = runMutation
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try runMutation(args) }
            DispatchQueue.main.async {
                // Supersede pre-mutation loads even if the follow-up refresh must wait.
                self.boardGeneration += 1
                self.busy = false
                switch result {
                case .success: self.error = self.contentError; after?(); self.refresh(); if let id = self.selectedID { self.loadHistory(id) }
                case .failure(let error): self.error = error.localizedDescription; self.refreshAfterError()
                }
            }
        }
    }

    // Refresh stale revision data without immediately hiding the operation error.
    private func refreshAfterError() {
        let generation = boardGeneration
        let loadBoard = loadBoard
        boardQueue.async {
            let result = Result { try loadBoard() }
            DispatchQueue.main.async {
                guard self.boardGeneration == generation else { return }
                switch result {
                case .success(let board): self.acceptBoard(board)
                case .failure(let error): self.boardRead = .failed(error.localizedDescription)
                }
            }
        }
    }

    private func beginContent(_ card: Card) {
        if card.parentID != nil, contentDrafts[card.id] == nil { contentDrafts[card.id] = ContentDraft(card) }
    }

    func editContent(_ id: Int, _ edit: (inout ContentDraft) -> Void) {
        guard var draft = contentDrafts[id], !draft.saving, !draft.needsReview else { return }
        edit(&draft)
        contentDrafts[id] = draft
    }

    func discardContent(_ id: Int) {
        guard let card = tree.card(id), let draft = contentDrafts[id], !draft.saving,
              !draft.needsReview || draft.currentAvailable else { return }
        contentDrafts[id] = ContentDraft(card)
    }

    func reapplyContent(_ id: Int) {
        guard let card = tree.card(id), var draft = contentDrafts[id], draft.currentAvailable else { return }
        draft.reapply(to: card)
        contentDrafts[id] = draft
    }

    func saveContent(_ id: Int) {
        guard !busy, tree.card(id)?.parentID != nil, var draft = contentDrafts[id], !draft.saving, !draft.needsReview,
              let args = draft.updateArguments() else { return }
        guard !ContentArguments.containsNUL(args) else {
            draft.notice = "Content contains NUL, which cannot be passed to the CLI. Remove it before saving."
            contentDrafts[id] = draft
            return
        }
        let revision = draft.revision
        draft.saving = true
        draft.notice = nil
        contentDrafts[id] = draft
        busy = true
        let run = runMutation
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try MutationReceipt.decode(run(args), expectedID: id, after: revision) }
            DispatchQueue.main.async {
                self.boardGeneration += 1
                self.busy = false
                guard var draft = self.contentDrafts[id] else { return }
                draft.saving = false
                draft.needsReview = true
                draft.currentAvailable = false
                switch result {
                case .success(let receipt):
                    draft.confirmedRevision = receipt.revision
                    draft.notice = "Write acknowledged; verifying the saved content."
                    self.contentError = nil
                    if self.selectedID == id { self.loadHistory(id) }
                case .failure(let error):
                    draft.notice = "Save failed or its outcome is unknown: \(error.localizedDescription) Inspect current board data before retrying."
                    self.contentError = draft.notice
                }
                self.error = self.contentError
                self.contentDrafts[id] = draft
                self.refresh()
            }
        }
    }

    func addContent(_ draft: AddDraft) {
        guard !busy, pendingAdd == nil, draft.canSubmit else { return }
        let args = ContentArguments.add(parent: draft.parent, title: draft.trimmedTitle, column: draft.column,
                                        description: draft.description, checks: draft.checks)
        guard !ContentArguments.containsNUL(args) else {
            draft.notice = "Content contains NUL, which cannot be passed to the CLI. Remove it before adding."
            return
        }
        busy = true
        draft.submitting = true
        draft.notice = nil
        let legacyTitle = draft.hasContent ? nil : draft.trimmedTitle
        let parent = draft.parent
        let column = draft.column
        let run = runMutation
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result {
                try MutationReceipt.decode(run(args), expectedID: nil, after: nil,
                                           legacyAdd: legacyTitle.map { (parent, $0, column) })
            }
            DispatchQueue.main.async {
                self.boardGeneration += 1
                self.busy = false
                draft.submitting = false
                switch result {
                case .success(let receipt):
                    draft.receipt = receipt
                    if draft.hasContent {
                        self.pendingAdd = draft
                        draft.notice = "Add acknowledged as #\(receipt.id); verifying the saved content."
                    } else {
                        draft.completed = true
                    }
                    self.contentError = nil
                case .failure(let error):
                    draft.notice = "Add failed or its outcome is unknown: \(error.localizedDescription)"
                    draft.needsInspection = true
                    self.contentError = draft.notice
                }
                self.error = self.contentError
                self.refresh()
            }
        }
    }

    func closeAdd(_ draft: AddDraft) {
        if pendingAdd === draft { pendingAdd = nil }
    }

    func dismissError() { contentError = nil; error = nil }

    func update(_ card: Card, key: String, value: String) {
        mutate(["update", String(card.id), "--revision", String(card.revision), "\(key)=\(value)", "--actor", "Sera"])
    }

    func saveTitle(_ id: Int, title: String) {
        guard let card = tree.card(id) else { return }
        let value = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty, !contentEqual(value, card.title) else { return }
        update(card, key: "--title", value: value)
    }

    func ask(_ id: Int, message: String) {
        guard !busy else { return }
        busy = true
        let cli = cli
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try cli.formattedJSON(["ask", String(id), "--message", message]) }
            DispatchQueue.main.async {
                self.busy = false
                switch result {
                case .success(let text): if self.selectedID == id { self.answer = text; self.loadHistory(id) }; self.refresh()
                case .failure(let error): self.error = error.localizedDescription
                }
            }
        }
    }
    func loadStatus() {
        let cli = cli
        status = "Loading…"
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try cli.formattedJSON(["status"]) }
            DispatchQueue.main.async {
                switch result { case .success(let value): self.status = value; case .failure(let error): self.status = "Status unavailable: \(error.localizedDescription)" }
            }
        }
    }
}
