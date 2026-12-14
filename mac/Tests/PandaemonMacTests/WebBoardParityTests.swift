import Foundation
import XCTest
@testable import PandaemonMac

// Invoked by web-smoke.sh --mac-parity, never by the default Swift test suite.
@MainActor
final class WebBoardParityTests: XCTestCase {
    func testSameNestedBoardThroughStoreAndAuthenticatedWeb() async throws {
        let env = ProcessInfo.processInfo.environment
        guard env["PANDAEMON_MAC_WEB_PARITY"] == "1" else {
            throw XCTSkip("Run scripts/tests/web-smoke.sh --mac-parity for the isolated real-server fixture")
        }
        let home = try XCTUnwrap(env["PANDAEMON_HOME"])
        let run = URL(fileURLWithPath: home).deletingLastPathComponent()
        let expectedHome = URL(fileURLWithPath: "/private/tmp").resolvingSymlinksInPath()
            .appendingPathComponent(run.lastPathComponent).appendingPathComponent("board").path
        guard home == run.appendingPathComponent("board").path,
              URL(fileURLWithPath: home).resolvingSymlinksInPath().path == expectedHome,
              env["HOME"] == run.appendingPathComponent("home").path,
              env["PANDAEMON_CLI"] == run.appendingPathComponent("bin/panda").path,
              run.path.hasPrefix("/private/tmp/panda-web.") else {
            throw CLIError.failed("Expected the private web-smoke fixture")
        }
        let parentID = try XCTUnwrap(env["PANDAEMON_PARITY_PARENT"].flatMap(Int.init))
        let id = try XCTUnwrap(env["PANDAEMON_PARITY_CARD"].flatMap(Int.init))
        let web = try PrivateBoardAPI(launchLink: readLine())
        let store = Store() // No substitutes for the production CLI adapter, board decoder or history reader.
        let path = "/api/cards/\(id)"
        let historyPath = "/api/history/\(id)"
        let actor = "parity/web"

        func compareBoard() async throws {
            let board = try JSONDecoder().decode(Board.self, from: await web.request("/api/board"))
            XCTAssertEqual(store.cards, board.cards)
            XCTAssertEqual(store.totalCards, board.totalCards)
            XCTAssertEqual(store.truncated, 0)
            XCTAssertEqual(store.truncated, board.truncated)
        }
        func compareHistory() async throws -> NSDictionary {
            store.select(id)
            try await wait { !store.detailLoading }
            XCTAssertNil(store.historyError)
            let macJSON = try json(Data(store.history.utf8))
            let webJSON = try json(await web.request(historyPath))
            XCTAssertEqual(macJSON, webJSON)
            return webJSON
        }
        func patch(_ revision: Int, _ fields: [String: Any], status: Int = 200) async throws {
            var input = fields
            input["expected_revision"] = revision
            input["actor"] = actor
            let reply = try json(await web.request(path, patch: input, status: status))
            if status == 200 {
                XCTAssertEqual(reply, ["id": id, "revision": revision + 1] as NSDictionary)
            } else {
                XCTAssertTrue(reply["error"] is String)
            }
        }

        print("PARITY initial-hierarchy")
        store.refresh()
        try await wait { !store.loading }
        XCTAssertNil(store.error)
        try await compareBoard()
        XCTAssertEqual(store.currentID, 1)
        XCTAssertEqual(store.tree.children(of: nil).map(\.id), [1])
        XCTAssertEqual(store.tree.card(1)?.title, "Disposable browser smoke")
        XCTAssertEqual(store.tree.card(1)?.pause, "Paused")
        XCTAssertEqual(store.tree.children(of: 1).map(\.id), [parentID])
        store.open(parentID)
        XCTAssertEqual(store.currentID, parentID)
        XCTAssertEqual(store.tree.children(of: parentID).map(\.id), [id])
        XCTAssertEqual(store.tree.breadcrumb(id).map(\.id), [1, parentID, id])
        let initial = try XCTUnwrap(store.tree.card(id))
        XCTAssertEqual(initial.title, "Nested fixture")
        XCTAssertEqual(initial.revision, 1)
        XCTAssertEqual(initial.column, "Backlog")
        XCTAssertEqual(initial.pause, "Inherit")
        XCTAssertTrue(initial.hasOrdinaryContent)
        _ = try await compareHistory()

        print("PARITY web-to-mac")
        let start = initial.revision
        let checks = ["second", " first ", "second"]
        try await patch(start, ["title": "Parity web title", "description": "Web prose\n🐼", "acceptance_checks": checks])
        store.refresh()
        try await wait { store.selected?.revision == start + 1 }
        XCTAssertEqual(store.selected?.title, "Parity web title")
        XCTAssertEqual(store.selected?.description, "Web prose\n🐼")
        XCTAssertEqual(store.selected?.acceptanceChecks, checks)
        XCTAssertEqual(store.contentDrafts[id]?.revision, start + 1)

        print("PARITY mac-status-and-web-stale")
        store.update(try XCTUnwrap(store.selected), key: "--pause", value: "paused")
        try await wait { store.selected?.revision == start + 2 || store.error != nil }
        XCTAssertNil(store.error)
        XCTAssertEqual(store.selected?.pause, "Paused")
        try await compareBoard()
        let beforeRejection = try await compareHistory()
        try await patch(start + 1, ["title": "Must not persist"], status: 409)
        let afterRejection = try await compareHistory()
        XCTAssertEqual(afterRejection, beforeRejection)

        print("PARITY mac-stale-and-reapply")
        let macDraft = "Mac retained draft\n <literal> "
        store.editContent(id) { $0.description = macDraft }
        try await patch(start + 2, ["title": "Parity final title", "acceptance_checks": ["Web winner"]])
        let webWinner = try json(await web.request(historyPath))
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.currentAvailable == true }
        XCTAssertNotNil(store.error)
        XCTAssertEqual(store.contentDrafts[id]?.description, macDraft)
        XCTAssertEqual(store.selected?.revision, start + 3)
        XCTAssertEqual(store.selected?.acceptanceChecks, ["Web winner"])
        let afterMacRejection = try await compareHistory()
        XCTAssertEqual(afterMacRejection, webWinner)
        store.reapplyContent(id)
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == start + 4 && store.contentDrafts[id]?.dirty == false }
        XCTAssertNil(store.error)
        XCTAssertEqual(store.selectedID, id)
        XCTAssertEqual(store.selected?.parentID, parentID)
        XCTAssertEqual(store.selected?.title, "Parity final title")
        XCTAssertEqual(store.selected?.pause, "Paused")
        XCTAssertEqual(store.selected?.column, "Backlog")
        XCTAssertEqual(store.selected?.description, macDraft)
        XCTAssertEqual(store.selected?.acceptanceChecks, ["Web winner"])
        try await compareBoard()

        print("PARITY final-history")
        let final = try await compareHistory()
        let revisions = try XCTUnwrap(final["revisions"] as? [[String: Any]])
        let snapshots = revisions.compactMap { $0["card"] as? [String: Any] }
        XCTAssertEqual(snapshots.compactMap { $0["revision"] as? Int }, Array(start...(start + 4)))
        XCTAssertEqual(snapshots.compactMap { $0["id"] as? Int }, Array(repeating: id, count: 5))
        let actors = revisions.compactMap { ($0["attribution"] as? [String: Any])?["actor"] as? String }
        XCTAssertEqual(actors, ["web-smoke/cli", actor, "Sera", actor, "Sera"])
        print("PARITY complete")
    }

    private func wait(_ condition: () -> Bool) async throws {
        for _ in 0..<600 {
            if condition() { return }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        throw CLIError.failed("Timed out waiting for Mac Store")
    }

    private func json(_ data: Data) throws -> NSDictionary {
        try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? NSDictionary)
    }
}

private final class PrivateBoardAPI {
    private let origin: String
    private let token: String
    private lazy var session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.connectionProxyDictionary = [:]
        config.httpShouldSetCookies = false
        config.urlCache = nil
        config.timeoutIntervalForRequest = 5
        config.timeoutIntervalForResource = 10
        return URLSession(configuration: config)
    }()

    init(launchLink: String?) throws {
        // From the private bridge to the harness to stdin; never argv, env, or disk.
        guard let link = launchLink,
              link.range(of: #"^http://127\.0\.0\.1:[1-9][0-9]{0,4}/#token=[a-f0-9]{64}$"#, options: .regularExpression) != nil,
              let url = URLComponents(string: link), let port = url.port, (1...65535).contains(port),
              let fragment = url.fragment else {
            throw CLIError.failed("Expected a private IPv4 loopback launch link on stdin")
        }
        origin = "http://127.0.0.1:\(port)"
        token = String(fragment.dropFirst("token=".count))
    }

    func request(_ path: String, patch: [String: Any]? = nil, status: Int = 200) async throws -> Data {
        var request = URLRequest(url: URL(string: origin + path)!)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let patch {
            request.httpMethod = "PATCH"
            request.setValue(origin, forHTTPHeaderField: "Origin")
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: patch)
        }
        let (data, response): (Data, URLResponse)
        do { (data, response) = try await session.data(for: request, delegate: NoRedirects()) }
        catch { throw CLIError.failed("Local HTTP transport failed") }
        let actual = (response as? HTTPURLResponse)?.statusCode
        guard actual == status else {
            throw CLIError.failed("Expected HTTP \(status); got \(actual.map(String.init) ?? "non-HTTP response")")
        }
        guard !String(decoding: data, as: UTF8.self).contains(token) else {
            throw CLIError.failed("Web response unexpectedly contained the session credential")
        }
        return data
    }

}

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
