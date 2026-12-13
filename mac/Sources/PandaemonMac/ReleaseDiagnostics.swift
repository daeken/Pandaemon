import Darwin
import Foundation

struct ReleaseReceipt {
    let deployment: String
    let outcome: String?
    let digest: String?
    let reason: String?
    let log: ReleaseLogReference?

    // History is the source of truth here, not the latest supervisor status.
    // Each event keeps its own receipt, including failures before a promotion.
    init?(event: [String: Any]) {
        let input = event["input"] as? [String: Any] ?? event
        guard input["kind"] as? String == "release_result",
              let payload = input["payload"] as? [String: Any],
              let deployment = payload["deployment"] as? String, !deployment.isEmpty else { return nil }
        let evidence = payload["evidence"] as? [String: Any] ?? [:]
        let release = evidence["release"] as? [String: Any] ?? [:]
        self.deployment = deployment
        outcome = Self.nonEmpty(evidence["outcome"])
        digest = Self.nonEmpty(release["sha256"])
        reason = Self.nonEmpty(evidence["reason"])
        log = ReleaseLogReference(deployment: deployment, path: evidence["log"] as? String)
    }

    private static func nonEmpty(_ value: Any?) -> String? {
        guard let text = value as? String, !text.isEmpty else { return nil }
        return text
    }
}

struct ReleaseLogReference: Equatable, Sendable {
    fileprivate let filename: String

    init?(deployment: String, path: String?) {
        let id = deployment.utf8
        // The supervisor emits one fixed relative path for this deployment ID.
        guard (1...100).contains(id.count), id.allSatisfy({
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95
        }) else { return nil }
        let filename = "deploy-\(deployment).log"
        guard path == "logs/\(filename)" else { return nil }
        self.filename = filename
    }
}

struct ReleaseLog: Sendable {
    let text: String
    let truncated: Bool

    static let byteLimit = 64 * 1024
    struct Unavailable: Error {}

    static func read(_ reference: ReleaseLogReference, home: String?) throws -> ReleaseLog {
        guard let home, home.hasPrefix("/"), !home.utf8.contains(0) else { throw Unavailable() }
        let components = home.split(separator: "/")
        guard !components.contains(where: { $0 == "." || $0 == ".." }) else { throw Unavailable() }

        // Walk directories by descriptor rather than check an absolute path
        // and reopen it later. No component (including logs) may be a symlink.
        let directoryFlags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC
        var directory = open("/", directoryFlags)
        guard directory >= 0 else { throw Unavailable() }
        defer { close(directory) }
        for component in components.map(String.init) + ["logs"] {
            let next = openat(directory, component, directoryFlags)
            guard next >= 0 else { throw Unavailable() }
            close(directory)
            directory = next
        }

        // Reject special files before opening, then verify the opened file too.
        // O_NONBLOCK prevents a swapped FIFO from blocking the preview.
        var expected = stat()
        guard fstatat(directory, reference.filename, &expected, AT_SYMLINK_NOFOLLOW) == 0,
              isSingleLinkRegularFile(expected) else { throw Unavailable() }
        let file = openat(directory, reference.filename, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard file >= 0 else { throw Unavailable() }
        defer { close(file) }
        var opened = stat()
        guard fstat(file, &opened) == 0, isSingleLinkRegularFile(opened),
              opened.st_dev == expected.st_dev, opened.st_ino == expected.st_ino else { throw Unavailable() }

        var bytes = [UInt8](repeating: 0, count: byteLimit + 1)
        var total = 0
        while total < bytes.count {
            let count = bytes.withUnsafeMutableBytes { buffer in
                Darwin.read(file, buffer.baseAddress!.advanced(by: total), buffer.count - total)
            }
            if count == 0 { break }
            if count < 0 {
                if errno == EINTR { continue }
                throw Unavailable()
            }
            total += count
        }
        return ReleaseLog(text: String(decoding: bytes.prefix(min(total, byteLimit)), as: UTF8.self),
                          truncated: total > byteLimit)
    }

    private static func isSingleLinkRegularFile(_ info: stat) -> Bool {
        (info.st_mode & S_IFMT) == S_IFREG && info.st_nlink == 1
    }
}
