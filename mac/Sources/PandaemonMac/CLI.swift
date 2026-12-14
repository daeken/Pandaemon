import Foundation

enum CLIError: LocalizedError {
    case unavailable(String)
    case failed(String)
    case invalidOutput(String)
    var errorDescription: String? {
        switch self {
        case .unavailable(let message), .failed(let message), .invalidOutput(let message): return message
        }
    }
}

struct CLI {
    let executable: URL
    let executablePath: String
    let environment: [String: String]

    init(environment: [String: String] = ProcessInfo.processInfo.environment) {
        self.environment = environment
        let path = environment["PANDAEMON_CLI"] ?? NSHomeDirectory() + "/Library/Application Support/Pandaemon/bin/panda"
        executablePath = path
        executable = URL(fileURLWithPath: path)
    }

    // Match the CLI's durable-home selection, independently of its executable path.
    var durableHome: String? {
        environment["PANDAEMON_HOME"] ?? environment["HOME"].map { $0 + "/Library/Application Support/Pandaemon" }
    }

    func run(_ arguments: [String]) throws -> Data {
        guard executablePath.hasPrefix("/"), FileManager.default.isExecutableFile(atPath: executable.path) else {
            throw CLIError.unavailable("Pandaemon CLI is unavailable at \(executablePath). Install it or set PANDAEMON_CLI to its absolute path.")
        }
        guard !arguments.contains(where: { $0.utf8.contains(0) }) else {
            throw CLIError.failed("An argument contains NUL, which cannot be passed to Pandaemon.")
        }
        let process = Process()
        process.executableURL = executable
        process.environment = environment
        process.arguments = arguments
        let stdout = Pipe(), stderr = Pipe()
        process.standardOutput = stdout
        process.standardError = stderr
        do { try process.run() } catch { throw CLIError.unavailable("Could not start Pandaemon: \(error.localizedDescription)") }
        // Drain both pipes concurrently, including for commands with large output.
        let group = DispatchGroup()
        let output = LockedData(), errors = LockedData()
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async { output.set(stdout.fileHandleForReading.readDataToEndOfFile()); group.leave() }
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async { errors.set(stderr.fileHandleForReading.readDataToEndOfFile()); group.leave() }
        process.waitUntilExit()
        group.wait()
        guard process.terminationStatus == 0 else {
            let detail = String(data: errors.value, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
            throw CLIError.failed(detail?.isEmpty == false ? detail! : "Pandaemon command failed (exit \(process.terminationStatus)).")
        }
        return output.value
    }

    func board() throws -> Board {
        do { return try JSONDecoder().decode(Board.self, from: run(["board"])) }
        catch let error as CLIError { throw error }
        catch { throw CLIError.invalidOutput("Could not read the board response: \(error.localizedDescription)") }
    }

    func formattedJSON(_ arguments: [String]) throws -> String {
        let data = try run(arguments)
        do {
            let json = try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
            let formatted = try JSONSerialization.data(withJSONObject: json, options: [.prettyPrinted, .sortedKeys, .fragmentsAllowed])
            return String(decoding: formatted, as: UTF8.self)
        } catch { throw CLIError.invalidOutput("Could not read the response: \(error.localizedDescription)") }
    }
}

private final class LockedData {
    private let lock = NSLock()
    private var storage = Data()
    func set(_ value: Data) { lock.lock(); defer { lock.unlock() }; storage = value }
    var value: Data { lock.lock(); defer { lock.unlock() }; return storage }
}
