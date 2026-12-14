import Foundation
import XCTest
@testable import PandaemonMac

// Opt-in integration against a separately provisioned, disposable running
// Pandaemon home. Never point this at a real board: this test creates a card.
// Set PANDAEMON_CONTENT_TEST_CLI (absolute path), PANDAEMON_CONTENT_TEST_HOME,
// and PANDAEMON_CONTENT_TEST_PARENT. The test does not start or deploy a server.
@MainActor
final class OrdinaryContentIntegrationTests: XCTestCase {
    private func fixture(previousServer: Bool = false) throws -> (CLI, Store, Int) {
        let env = ProcessInfo.processInfo.environment
        guard let path = env["PANDAEMON_CONTENT_TEST_CLI"], path.hasPrefix("/"),
              let home = env["PANDAEMON_CONTENT_TEST_HOME"], home.hasPrefix("/"),
              let parent = env["PANDAEMON_CONTENT_TEST_PARENT"].flatMap(Int.init) else {
            throw XCTSkip("Requires an explicitly provisioned disposable Pandaemon CLI, home and parent")
        }
        guard (env["PANDAEMON_CONTENT_TEST_PREVIOUS_SERVER"] == "1") == previousServer else {
            throw XCTSkip("Integration test mode does not match the provisioned server")
        }
        let resolved = URL(fileURLWithPath: home).resolvingSymlinksInPath().path
        let marker = URL(fileURLWithPath: resolved).appendingPathComponent(".pandaemon-mac-content-test")
        guard FileManager.default.fileExists(atPath: marker.path),
              let mode = try FileManager.default.attributesOfItem(atPath: resolved)[.posixPermissions] as? NSNumber,
              mode.intValue & 0o077 == 0 else {
            throw CLIError.failed("Supply a canonical, private, disposable home with a .pandaemon-mac-content-test marker")
        }
        let processEnvironment = ["PANDAEMON_CLI": path, "PANDAEMON_HOME": resolved, "HOME": resolved]
        let cli = CLI(environment: processEnvironment)
        let store = Store(loadBoard: { try cli.board() }, runMutation: { try cli.run($0) },
                          readHistory: { try cli.formattedJSON(["history", String($0)]) })
        return (cli, store, parent)
    }

    private func wait(_ store: Store, _ condition: () -> Bool) async throws {
        for _ in 0..<600 {
            if condition() { return }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        throw CLIError.failed("Timed out waiting for CLI/board operation: \(store.error ?? "no error")")
    }

    func testMacStoreAgainstActualCLIAndBoard() async throws {
        let (cli, store, parent) = try fixture()
        let titleOnly = AddDraft(parent: parent)
        titleOnly.title = "Mac title-only integration"
        store.addContent(titleOnly)
        try await wait(store) { titleOnly.completed || titleOnly.needsInspection }
        XCTAssertTrue(titleOnly.completed, titleOnly.notice ?? "No title-only acknowledgement")
        let titleOnlyID = try XCTUnwrap(titleOnly.receipt).id
        try await wait(store) { store.cards.contains { $0.id == titleOnlyID } }
        store.select(titleOnlyID)
        XCTAssertEqual(store.contentDrafts[titleOnlyID]?.description, "")
        XCTAssertEqual(store.contentDrafts[titleOnlyID]?.checks, [])

        let initial = "  initial\n\n🐼 \n"
        let checks = [" duplicate ", "", " duplicate ", "-dash"]
        let title = "Mac content integration \(UUID().uuidString)"
        let draft = AddDraft(parent: parent)
        draft.title = title; draft.column = "ideas"
        draft.description = initial; draft.rows = checks.map(CheckRow.init)
        store.addContent(draft)
        try await wait(store) { draft.completed || draft.needsInspection }
        XCTAssertTrue(draft.completed, draft.notice ?? "No Add confirmation")
        let id = try XCTUnwrap(draft.receipt).id
        store.select(id)
        let created = try XCTUnwrap(store.selected)
        XCTAssertEqual(created.title, title)
        XCTAssertEqual(created.description, initial)
        XCTAssertEqual(created.acceptanceChecks, checks)
        let edited = "\n- edited\n  \n"
        let newChecks = ["", "again", "again", ""]
        store.editContent(id) { $0.description = edited; $0.rows = newChecks.map(CheckRow.init) }
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.notice == "Saved; showing refreshed board content." || store.error != nil }
        XCTAssertNil(store.error)
        store.selectedID = nil
        store.refresh()
        try await wait(store) { !store.loading && store.cards.first(where: { $0.id == id })?.revision == created.revision + 1 }
        store.select(id)
        let reopened = try XCTUnwrap(store.selected)
        XCTAssertEqual(reopened.title, title)
        XCTAssertEqual(reopened.description, edited)
        XCTAssertEqual(reopened.acceptanceChecks, newChecks)
        store.editContent(id) { $0.description = "" }
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.revision == reopened.revision + 1 || store.error != nil }
        XCTAssertNil(store.error)
        XCTAssertEqual(store.selected?.description, "")
        XCTAssertEqual(store.selected?.acceptanceChecks, newChecks)
        store.editContent(id) { $0.description = "keep description" }
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.revision == reopened.revision + 2 || store.error != nil }
        XCTAssertNil(store.error)
        store.editContent(id) { $0.rows = [] }
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.revision == reopened.revision + 3 || store.error != nil }
        XCTAssertNil(store.error)
        XCTAssertEqual(store.selected?.description, "keep description")
        XCTAssertEqual(store.selected?.acceptanceChecks, [])
        let savedRevision = try XCTUnwrap(store.selected).revision
        store.editContent(id) { $0.description = "stale draft" }
        _ = try cli.run(["update", String(id), "--revision", String(savedRevision), "--actor", "outside fixture",
                         "--acceptance-check=external"])
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.currentAvailable == true }
        XCTAssertNotNil(store.error)
        XCTAssertEqual(store.selected?.revision, savedRevision + 1)
        XCTAssertEqual(store.contentDrafts[id]?.description, "stale draft")
        store.reapplyContent(id)
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.revision == savedRevision + 2 && store.contentDrafts[id]?.dirty == false }
        XCTAssertNil(store.error)
        store.saveTitle(id, title: "- Renamed \(title)")
        try await wait(store) { store.selected?.revision == savedRevision + 3 || store.error != nil }
        XCTAssertNil(store.error)
        XCTAssertEqual(store.selected?.title, "- Renamed \(title)")
        XCTAssertEqual(store.selected?.description, "stale draft")
        XCTAssertEqual(store.selected?.acceptanceChecks, ["external"])
    }

    func testMacStoreAgainstActualPreviousServer() async throws {
        let (cli, store, parent) = try fixture(previousServer: true)
        let plain = AddDraft(parent: parent)
        plain.title = "Legacy default Add"
        store.addContent(plain)
        try await wait(store) { plain.completed || plain.needsInspection }
        XCTAssertTrue(plain.completed)
        let id = try XCTUnwrap(plain.receipt).id
        try await wait(store) { store.cards.contains { $0.id == id } }
        store.select(id)
        XCTAssertFalse(try XCTUnwrap(store.selected).hasOrdinaryContent, "Expected a pre-content server")
        XCTAssertEqual(store.contentDrafts[id]?.description, "")
        XCTAssertEqual(store.contentDrafts[id]?.checks, [])
        store.editContent(id) { $0.description = "keep\nthis"; $0.rows = [CheckRow("")] }
        store.saveContent(id)
        try await wait(store) { store.contentDrafts[id]?.currentAvailable == true }
        XCTAssertTrue(store.error?.contains("no legacy fallback") == true)
        XCTAssertEqual(store.contentDrafts[id]?.description, "keep\nthis")
        XCTAssertEqual(store.contentDrafts[id]?.checks, [""])
        XCTAssertEqual(store.selected?.revision, plain.receipt?.revision)
        let expected = try cli.board().cards.map(\.id)
        let rich = AddDraft(parent: parent)
        rich.title = "Must not create a partial card"; rich.rows = [CheckRow("")]
        store.addContent(rich)
        try await wait(store) { rich.needsInspection || rich.completed }
        XCTAssertTrue(rich.needsInspection)
        XCTAssertFalse(rich.completed)
        XCTAssertEqual(rich.checks, [""])
        XCTAssertEqual(try cli.board().cards.map(\.id), expected)
    }
}
