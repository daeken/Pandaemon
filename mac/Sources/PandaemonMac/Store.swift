import Foundation
import SwiftUI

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
    @Published var history = ""
    @Published var answer = ""
    @Published var status = ""
    @Published var detailLoading = false
    private let cli = CLI()
    private let loadBoard: () throws -> Board
    private let runMutation: ([String]) throws -> Data
    private let boardQueue: DispatchQueue

    init(loadBoard: (() throws -> Board)? = nil, runMutation: (([String]) throws -> Data)? = nil,
         boardQueue: DispatchQueue = .global(qos: .userInitiated)) {
        let cli = CLI()
        self.loadBoard = loadBoard ?? { try cli.board() }
        self.runMutation = runMutation ?? { try cli.run($0) }
        self.boardQueue = boardQueue
    }

    private func apply(_ board: Board) {
        cards = board.cards
        truncated = board.truncated
        totalCards = board.totalCards
    }

    private var detailGeneration = 0
    // Shared by normal refreshes and mutation results (including recovery loads).
    private var boardGeneration = 0
    private var refreshing = false
    private var refreshPending = false

    var tree: BoardTree { BoardTree(cards: cards) }
    var selected: Card? { tree.card(selectedID) }
    var releaseLogHome: String? { cli.durableHome }

    func refresh() {
        guard !refreshing else { refreshPending = true; return }
        // Pending ticks don't supersede anything until the next load actually starts.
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
                        self.apply(board)
                        self.error = nil
                        if self.currentID == nil, let root = board.cards.first(where: { $0.parentID == nil }) { self.currentID = root.id }
                    case .failure(let error): self.error = error.localizedDescription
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

    func open(_ id: Int) { currentID = id; selectedID = nil; history = ""; answer = "" }
    func select(_ id: Int) { selectedID = id; history = ""; answer = ""; loadHistory(id) }

    func loadHistory(_ id: Int) {
        detailGeneration += 1
        let generation = detailGeneration
        detailLoading = true
        let cli = cli
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try cli.formattedJSON(["history", String(id)]) }
            DispatchQueue.main.async {
                guard self.detailGeneration == generation, self.selectedID == id else { return }
                self.detailLoading = false
                switch result { case .success(let text): self.history = text; case .failure(let error): self.history = "History unavailable: \(error.localizedDescription)" }
            }
        }
    }

    func mutate(_ args: [String], after: (() -> Void)? = nil) {
        guard !busy else { return }
        busy = true
        let runMutation = runMutation
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try runMutation(args) }
            DispatchQueue.main.async {
                // Supersede pre-mutation loads even if the follow-up refresh must wait.
                self.boardGeneration += 1
                self.busy = false
                switch result {
                case .success: self.error = nil; after?(); self.refresh(); if let id = self.selectedID { self.loadHistory(id) }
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
            guard let board = try? loadBoard() else { return }
            DispatchQueue.main.async {
                guard self.boardGeneration == generation else { return }
                self.apply(board)
            }
        }
    }

    func update(_ card: Card, key: String, value: String) {
        mutate(["update", String(card.id), "--revision", String(card.revision), key, value, "--actor", "Sera"])
    }
    func add(parent: Int, title: String, column: String, after: @escaping () -> Void) {
        mutate(["add", String(parent), "--title", title, "--actor", "Sera", "--column", column], after: after)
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
