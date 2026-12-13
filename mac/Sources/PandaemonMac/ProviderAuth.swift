import Darwin
import Foundation

enum KeyProvider: String, Sendable {
    case jev, deepseek

    var authProvider: AuthProvider { self == .jev ? .jev : .deepseek }
}

enum AuthProvider: String, Sendable {
    case openai, jev, deepseek

    var name: String {
        switch self {
        case .openai: return "OpenAI"
        case .jev: return "Jev"
        case .deepseek: return "DeepSeek"
        }
    }
}

struct ProviderReadiness: Decodable, Equatable, Sendable {
    let openai: OpenAI
    let jev: Jev
    let deepseek: DeepSeek

    struct OpenAI: Decodable, Equatable, Sendable {
        let storageHealthy, hasToken, scopeOk, unexpired, ready: Bool
    }
    struct Jev: Decodable, Equatable, Sendable {
        let storageHealthy, hasKey, enabled, ready: Bool
    }
    struct DeepSeek: Decodable, Equatable, Sendable {
        let storageHealthy, hasKey, ready: Bool
    }
}

struct BrowserAuthorization: Decodable, Equatable, Sendable {
    let url: URL

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        let rawURL = try values.decode(String.self, forKey: .url)
        guard try values.decodeNil(forKey: .code),
              let parts = URLComponents(string: rawURL),
              parts.scheme?.lowercased() == "https", parts.host?.lowercased() == "auth.openai.com",
              parts.user == nil, parts.password == nil, parts.port == nil,
              let url = parts.url else {
            throw AuthError.invalidResponse
        }
        self.url = url
    }

    private enum CodingKeys: String, CodingKey { case url, code }
}

enum AuthError: LocalizedError, Equatable {
    case unavailable, failed, invalidResponse, timedOut, invalidKey

    var errorDescription: String? {
        // Never surface child stderr, unparsed stdout, or launch/decoding errors.
        switch self {
        case .unavailable: return "Could not start the Pandaemon CLI. Check that Pandaemon is installed and up to date."
        case .failed: return "The Pandaemon CLI could not complete this request. Check your setup and try again."
        case .invalidResponse: return "The Pandaemon CLI sent an unexpected response. Check that it is up to date."
        case .timedOut: return "The request timed out. Try again."
        case .invalidKey: return "Enter a nonempty API key with no spaces or line breaks."
        }
    }
}

protocol ProviderAuthenticating: Sendable {
    func status() async throws -> ProviderReadiness
    func set(_ provider: KeyProvider, key: String) async throws
    func logout(_ provider: AuthProvider) async throws
    func loginOpenAI(onAuthorization: @escaping @Sendable (BrowserAuthorization) -> Void) async throws
}

struct ProviderAuth: ProviderAuthenticating {
    private let cli: CLI
    private let commandTimeout: TimeInterval
    private let loginTimeout: TimeInterval

    init(cli: CLI = CLI(), commandTimeout: TimeInterval = 30, loginTimeout: TimeInterval = 16 * 60) {
        self.cli = cli
        self.commandTimeout = commandTimeout
        self.loginTimeout = loginTimeout
    }

    func status() async throws -> ProviderReadiness {
        let data = try await run(["status"], output: .status)
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        do { return try decoder.decode(ProviderReadiness.self, from: data) }
        catch { throw AuthError.invalidResponse }
    }

    func set(_ provider: KeyProvider, key: String) async throws {
        guard (1...16_384).contains(key.utf8.count), key.utf8.allSatisfy({ (33...126).contains($0) }) else {
            throw AuthError.invalidKey
        }
        _ = try await run(["set", provider.rawValue], input: Data(key.utf8))
    }

    func logout(_ provider: AuthProvider) async throws {
        _ = try await run(["logout", provider.rawValue])
    }

    func loginOpenAI(onAuthorization: @escaping @Sendable (BrowserAuthorization) -> Void) async throws {
        _ = try await run(["login", "openai"], output: .challenge(onAuthorization))
    }

    private enum Output: Sendable {
        case discard, status, challenge(@Sendable (BrowserAuthorization) -> Void)
    }

    private func run(_ arguments: [String], input: Data? = nil, output: Output = .discard) async throws -> Data {
        let cancellation = ProcessCancellation()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                DispatchQueue.global(qos: .userInitiated).async {
                    continuation.resume(with: Result {
                        try execute(["auth"] + arguments, input: input, output: output, cancellation: cancellation)
                    })
                }
            }
        } onCancel: {
            cancellation.cancel()
        }
    }

    // Run off the main actor. Nonblocking I/O lets cancellation and deadlines take effect
    // even before a challenge arrives or when a child stops consuming stdin.
    private func execute(_ arguments: [String], input: Data?, output: Output, cancellation: ProcessCancellation) throws -> Data {
        try cancellation.check()
        guard cli.executablePath.hasPrefix("/"), FileManager.default.isExecutableFile(atPath: cli.executable.path) else {
            throw AuthError.unavailable
        }

        let process = Process()
        process.executableURL = cli.executable
        process.arguments = arguments
        process.environment = cli.environment
        process.standardError = FileHandle.nullDevice
        let stdout = Pipe()
        process.standardOutput = stdout
        let readFD = stdout.fileHandleForReading.fileDescriptor
        guard fcntl(readFD, F_SETFL, O_NONBLOCK) != -1 else { throw AuthError.unavailable }

        // A socket pair is a byte stream through fd 0, with SO_NOSIGPIPE on our end
        // so an early child exit cannot crash the app during a write.
        let stdin = try input.map { _ in try SecretInput() }
        defer { stdin?.close() }
        process.standardInput = stdin?.reader ?? FileHandle.nullDevice
        try cancellation.check()
        do { try process.run() } catch { throw AuthError.unavailable }
        defer { Self.stop(process) }
        stdin?.closeReader()

        let clock = ContinuousClock()
        var deadline = clock.now.advanced(by: .seconds(commandTimeout))
        var mode = output
        var pending = Data()
        var deliveredChallenge = false
        var readBuffer = [UInt8](repeating: 0, count: 4096)
        var written = 0
        while true {
            try cancellation.check()
            guard clock.now < deadline else { throw AuthError.timedOut }

            var progressed = false
            let readCount = read(readFD, &readBuffer, readBuffer.count)
            if readCount > 0 {
                progressed = true
                switch mode {
                case .discard: break
                case .status:
                    pending.append(contentsOf: readBuffer.prefix(readCount))
                    guard pending.count <= 16_384 else { throw AuthError.invalidResponse }
                case .challenge(let deliver):
                    let chunk = readBuffer.prefix(readCount)
                    if let newline = chunk.firstIndex(of: 10) {
                        pending.append(contentsOf: chunk[..<newline])
                        guard pending.count <= 4096,
                              let challenge = try? JSONDecoder().decode(BrowserAuthorization.self, from: pending) else {
                            throw AuthError.invalidResponse
                        }
                        try cancellation.check()
                        mode = .discard
                        pending = Data()
                        deliveredChallenge = true
                        deadline = clock.now.advanced(by: .seconds(loginTimeout))
                        deliver(challenge)
                    } else {
                        pending.append(contentsOf: chunk)
                        guard pending.count <= 4096 else { throw AuthError.invalidResponse }
                    }
                }
            } else if readCount == -1 && errno != EAGAIN && errno != EINTR {
                throw AuthError.failed
            }

            if let input, let stdin, written < input.count {
                let count = try stdin.write(input, offset: written)
                written += count
                progressed = progressed || count > 0
                if written == input.count { stdin.closeWriter() }
            }

            if !process.isRunning && !progressed {
                // Drain buffered stdout before trusting exit status. Do not wait on EOF
                // from any descendant that might still have inherited the pipe.
                try cancellation.check()
                guard process.terminationStatus == 0, written == (input?.count ?? 0) else { throw AuthError.failed }
                if case .challenge = output, !deliveredChallenge { throw AuthError.invalidResponse }
                return pending
            }
            if !progressed { Thread.sleep(forTimeInterval: 0.025) }
        }
    }

    private static func stop(_ process: Process) {
        guard process.isRunning else { return }
        process.terminate()
        for _ in 0..<8 {
            if !process.isRunning { return }
            Thread.sleep(forTimeInterval: 0.025)
        }
        if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
    }
}

private final class ProcessCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    func cancel() { lock.lock(); cancelled = true; lock.unlock() }
    func check() throws {
        lock.lock(); defer { lock.unlock() }
        if cancelled { throw CancellationError() }
    }
}

private struct SecretInput {
    let reader: FileHandle
    let writer: FileHandle

    init() throws {
        var fds: [Int32] = [-1, -1]
        guard socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0 else { throw AuthError.unavailable }
        reader = FileHandle(fileDescriptor: fds[0], closeOnDealloc: true)
        writer = FileHandle(fileDescriptor: fds[1], closeOnDealloc: true)
        var enabled: Int32 = 1
        guard fcntl(fds[0], F_SETFD, FD_CLOEXEC) != -1,
              fcntl(fds[1], F_SETFD, FD_CLOEXEC) != -1,
              fcntl(fds[1], F_SETFL, O_NONBLOCK) != -1,
              setsockopt(fds[1], SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size)) == 0 else {
            close()
            throw AuthError.unavailable
        }
    }

    func write(_ input: Data, offset: Int) throws -> Int {
        let count = input.withUnsafeBytes { bytes in
            Darwin.write(writer.fileDescriptor, bytes.baseAddress!.advanced(by: offset), bytes.count - offset)
        }
        if count >= 0 { return count }
        if errno == EAGAIN || errno == EINTR { return 0 }
        throw AuthError.failed
    }

    func closeReader() { try? reader.close() }
    func closeWriter() { try? writer.close() }
    func close() { closeReader(); closeWriter() }
}
