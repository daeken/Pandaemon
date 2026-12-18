import XCTest
@testable import PandaemonMac

@MainActor
final class ProjectSwitchingTests: XCTestCase {
    func testSwitchingRootsClearsDetailAndKeepsEachCardsDraft() async throws {
        // One board snapshot, with an empty secondary project listed first.
        let board = try JSONDecoder().decode(Board.self, from: Data(#"""
        {"truncated":0,"cards":[
          {"id":20,"title":"Secondary","parent_id":null,"pause":"Paused","total_children":0},
          {"id":1,"title":"Primary","parent_id":null},
          {"id":2,"title":"Primary request","parent_id":1,"ordinary_content":{"description":"saved","acceptance_checks":[]}},
          {"id":3,"title":"Nested request","parent_id":2}
        ]}
        """#.utf8))
        let releaseHistory = DispatchSemaphore(value: 0)
        let store = Store(loadBoard: { board }, runMutation: { _ in throw CLIError.failed("Unexpected write") },
                          readHistory: { _ in
                              _ = releaseHistory.wait(timeout: .now() + 3)
                              return "primary history"
                          })
        defer { releaseHistory.signal() }
        store.refresh()
        for _ in 0..<200 where store.refreshing { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertEqual(store.boardRead, .connected)
        XCTAssertFalse(store.canBootstrap)
        XCTAssertEqual(store.currentID, 1)
        XCTAssertEqual(store.tree.children(of: nil).map(\.id), [20, 1])
        XCTAssertEqual(store.tree.children(of: store.currentID).map(\.id), [2])
        store.select(2)
        XCTAssertTrue(store.detailLoading)
        store.editContent(2) { $0.description = "unsaved primary draft" }
        store.open(20)
        XCTAssertNil(store.selected)
        XCTAssertFalse(store.detailLoading)
        XCTAssertTrue(store.history.isEmpty)
        XCTAssertEqual(store.tree.breadcrumb(store.currentID).map(\.id), [20])
        XCTAssertTrue(store.tree.children(of: store.currentID).isEmpty)
        XCTAssertNil(store.contentDrafts[20])
        // Refresh while on the empty project must not reset to the default root.
        store.refresh()
        for _ in 0..<200 where store.refreshing { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertEqual(store.currentID, 20)
        XCTAssertEqual(store.contentDrafts[2]?.description, "unsaved primary draft")
        store.open(2)
        XCTAssertEqual(store.tree.breadcrumb(store.currentID).map(\.id), [1, 2])
        XCTAssertEqual(store.tree.children(of: store.currentID).map(\.id), [3])
        store.open(1)
        store.select(2)
        XCTAssertEqual(store.selected?.description, "saved")
        XCTAssertEqual(store.contentDrafts[2]?.description, "unsaved primary draft")
        XCTAssertTrue(store.contentDrafts[2]?.dirty == true)
        releaseHistory.signal()
    }
}
