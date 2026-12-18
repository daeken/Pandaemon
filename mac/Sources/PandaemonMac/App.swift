import AppKit
import SwiftUI
import Combine

@main
struct PandaemonApp: App {
    @StateObject private var store = Store()
    var body: some Scene {
        WindowGroup { MainView().environmentObject(store).frame(minWidth: 850, minHeight: 560) }
        Settings { ProviderSettings() }
    }
}

struct MainView: View {
    @EnvironmentObject private var store: Store
    @State private var statusVisible = false
    @State private var addDraft: AddDraft?
    private let refreshTicks: AnyPublisher<Date, Never>

    init(refreshTicks: AnyPublisher<Date, Never> = Timer.publish(every: 15, on: .main, in: .common).autoconnect().eraseToAnyPublisher()) {
        self.refreshTicks = refreshTicks
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            BoardNotices()
            if store.cards.isEmpty { Spacer() }
            BoardRecoveryPresentation()
            if store.cards.isEmpty {
                Spacer()
            } else {
                HStack(spacing: 0) {
                    board
                    if store.selected != nil {
                        Divider()
                        CardDetail().frame(width: 330)
                    }
                }
            }
        }
        .background(Color(nsColor: .windowBackgroundColor))
        .onAppear { store.refresh() }
        .onReceive(refreshTicks) { _ in store.refresh(replacingInFlight: false) }
        .sheet(item: $addDraft) { AddCard(draft: $0) }
        .sheet(isPresented: $statusVisible) { StatusView() }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Image(systemName: "square.stack.3d.up.fill").foregroundColor(.accentColor)
                let activeRoot = store.tree.topLevelRoot(of: store.currentID)?.id
                Menu {
                    ForEach(store.tree.children(of: nil)) { root in
                        Button { store.open(root.id) } label: {
                            if root.id == activeRoot { Label(root.title, systemImage: "checkmark") }
                            else { Text(verbatim: root.title) }
                        }
                    }
                } label: { Text("Projects").font(.headline) }
                .disabled(store.tree.children(of: nil).isEmpty)
                Spacer()
                if store.busy { ProgressView().controlSize(.small) }
                Button { store.loadStatus(); statusVisible = true } label: { Label("Status", systemImage: "waveform.path.ecg") }
                Button { store.refresh() } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                Button { if let id = store.currentID { addDraft = AddDraft(parent: id) } } label: { Label("Add card", systemImage: "plus") }.disabled(store.currentID == nil || store.busy)
            }
            BoardTotalLabel()
            HStack(spacing: 5) {
                ForEach(store.tree.breadcrumb(store.currentID)) { card in
                    if card.id != store.tree.breadcrumb(store.currentID).first?.id { Image(systemName: "chevron.right").font(.caption2).foregroundColor(.secondary) }
                    Button(card.title) { store.open(card.id) }.buttonStyle(.plain).foregroundColor(card.id == store.currentID ? .primary : .accentColor)
                }
                Spacer()
                if let card = store.tree.card(store.currentID) {
                    Button("Board details") { store.select(card.id) }.buttonStyle(.link)
                    VStack(alignment: .trailing, spacing: 4) {
                        BoardDisplayText(card.childProgressText, style: .subheadline, color: .secondaryLabelColor)
                        FeatureProgressLabel(card: card)
                    }
                    if card.blockedDescendants > 0 { Label("\(card.blockedDescendants) blocked", systemImage: "exclamationmark.circle").foregroundColor(.orange) }
                }
            }.font(.subheadline)
        }.padding(16)
    }

    private var board: some View {
        ScrollView(.horizontal) {
            HStack(alignment: .top, spacing: 12) {
                ForEach(BoardColumn.allCases, id: \.rawValue) { column in
                    let children = store.tree.children(of: store.currentID).filter { $0.column == column.rawValue }
                    VStack(alignment: .leading, spacing: 10) {
                        HStack { Text(column.label).font(.headline); Spacer(); Text(store.truncated > 0 ? "\(children.count) shown" : "\(children.count)").foregroundColor(.secondary) }
                        ScrollView {
                            LazyVStack(spacing: 8) {
                                ForEach(children) { card in CardTile(card: card) }
                            }.padding(.bottom, 8)
                        }
                    }.padding(12).frame(width: 235).frame(maxHeight: .infinity, alignment: .top)
                        .background(Color(nsColor: .controlBackgroundColor).opacity(0.75)).cornerRadius(12)
                }
            }.padding([.horizontal, .bottom], 16)
        }
    }
}

private struct BoardRecoveryPresentation: View {
    @EnvironmentObject private var store: Store

    var body: some View {
        if store.boardRead != .connected || store.bootstrapNotice != nil {
            VStack(alignment: .leading, spacing: 8) {
                switch store.boardRead {
                case .waiting:
                    ProgressView("Loading board…")
                case .failed(let detail):
                    BoardDisplayText("Could not connect to or read the Pandaemon board", style: .title3)
                    if !store.cards.isEmpty { BoardDisplayText("Showing the last loaded board.") }
                    BoardDisplayText(detail, selectable: true)
                    if let home = store.boardHome { BoardDisplayText("Selected board home: \(home)", selectable: true) }
                    BoardDisplayText("Check the configured CLI path. Start or reconnect the existing Pandaemon service for this same home, then retry. Do not initialize a new home or seed a graph to recover a connection. See Safe board recovery in mac/README.md.")
                    retry
                case .unconfirmed:
                    BoardDisplayText("Board contents unconfirmed", style: .title3)
                    if !store.cards.isEmpty { BoardDisplayText("Showing the last loaded board data.") }
                    BoardDisplayText("The reply does not confirm a complete, root-only board. Retry to check the board again.")
                    retry
                case .uninitialized:
                    BoardDisplayText(store.refreshing ? "Checking the board…" : "Connected — only the built-in root is on this board", style: .title3)
                    if let home = store.boardHome { BoardDisplayText("Selected board home: \(home)", selectable: true) }
                    if store.canBootstrap {
                        BoardDisplayText("Optional Bootstrap adds Pandaemon’s built-in development exercise under this root: a feature, its planning card, and follow-up ideas. It does not start the service or deploy a release.")
                    }
                    HStack {
                        retry
                        if store.canBootstrap {
                            BoardActionButton(title: "Bootstrap Pandaemon", id: "board-bootstrap") { store.bootstrap() }
                        }
                    }
                case .connected:
                    EmptyView()
                }
                if let notice = store.bootstrapNotice { BoardDisplayText(notice, selectable: true) }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var retry: some View {
        HStack {
            BoardActionButton(title: "Retry", id: "board-retry") { store.refresh() }
            if store.refreshing { ProgressView().controlSize(.small).accessibilityLabel("Checking the board") }
        }
    }
}

// Native actions retain AppKit keyboard and accessibility behavior and can be
// exercised through target/action in an offscreen production window.
private struct BoardActionButton: NSViewRepresentable {
    let title: String
    let id: String
    let action: () -> Void

    final class Coordinator: NSObject {
        var action: () -> Void
        init(_ action: @escaping () -> Void) { self.action = action }
        @objc func press(_ sender: NSButton) { action() }
    }

    func makeCoordinator() -> Coordinator { Coordinator(action) }

    func makeNSView(context: Context) -> NSButton {
        let button = NSButton(title: title, target: context.coordinator, action: #selector(Coordinator.press(_:)))
        button.setAccessibilityIdentifier(id)
        return button
    }

    func updateNSView(_ button: NSButton, context: Context) {
        context.coordinator.action = action
    }
}

// These views read the same Store used by the window; the total is independent
// of the current navigation context and of the returned-card count.
struct BoardTotalLabel: View {
    @EnvironmentObject private var store: Store

    var body: some View {
        if let total = store.totalCards {
            BoardDisplayText("Entire board: \(total) \(total == 1 ? "card" : "cards") total",
                             style: .subheadline, color: .secondaryLabelColor)
                .accessibilityIdentifier("board-total")
        }
    }
}

struct BoardNotices: View {
    @EnvironmentObject private var store: Store

    var body: some View {
        if let error = store.error, error != store.boardFailure {
            HStack(alignment: .top) {
                Image(systemName: "exclamationmark.triangle.fill").foregroundColor(.orange)
                BoardDisplayText(error, selectable: true)
                Spacer()
                Button("Dismiss") { store.dismissError() }.buttonStyle(.plain)
            }.padding(12).frame(maxWidth: .infinity, alignment: .leading).background(Color.orange.opacity(0.1))
        }
        if store.truncated > 0 {
            Label {
                BoardDisplayText("Some cards are not shown (\(store.truncated) omitted). Child progress comes from the server.",
                                 style: .callout, color: .secondaryLabelColor)
            } icon: {
                Image(systemName: "exclamationmark.triangle")
            }
            .font(.callout).foregroundColor(.secondary)
            .padding(.horizontal, 16).padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.orange.opacity(0.08))
        }
    }
}

struct FeatureProgressLabel: View {
    @EnvironmentObject private var store: Store
    let card: Card

    var body: some View {
        if let progress = store.tree.featureProgress(card) {
            BoardDisplayText(progress, style: .callout)
                .accessibilityIdentifier("feature-progress-\(card.id)")
        }
    }
}

struct WaitingNotice: View {
    let notice: CardWaitingPresentation.Notice?

    var body: some View {
        if let notice {
            VStack(alignment: .leading, spacing: 4) {
                if let reason = notice.reason, let symbol = notice.reasonSymbol {
                    HStack(alignment: .firstTextBaseline, spacing: 5) {
                        Image(systemName: symbol).foregroundColor(.orange)
                        Text(verbatim: reason).fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let retryText = notice.retryText {
                    Text(verbatim: retryText)
                        .foregroundColor(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .font(.callout)
            .textSelection(.enabled)
        }
    }
}

struct CardTile: View {
    @EnvironmentObject private var store: Store
    let card: Card
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button { store.select(card.id) } label: {
                BoardDisplayText(card.title, style: .headline)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel(Text(verbatim: card.title))
            HStack {
                Text(card.kind).lineLimit(1)
                Spacer()
                if card.pause == "Paused" { Image(systemName: "pause.circle.fill").foregroundColor(.orange) }
                if card.blockedDescendants > 0 { Label("\(card.blockedDescendants)", systemImage: "exclamationmark.circle").foregroundColor(.orange) }
            }.font(.caption).foregroundColor(.secondary)
            WaitingNotice(notice: CardWaitingPresentation(card: card, surface: .tile).notice)
            FeatureProgressLabel(card: card)
            HStack {
                Text(card.childProgressText).font(.caption).foregroundColor(.secondary)
                Spacer()
                Button("Open board") { store.open(card.id) }.buttonStyle(.link).font(.caption)
            }
        }.padding(12).background(Color(nsColor: .windowBackgroundColor)).cornerRadius(9)
            .overlay(RoundedRectangle(cornerRadius: 9).stroke(store.selectedID == card.id ? Color.accentColor : Color.clear, lineWidth: 2))
    }
}
