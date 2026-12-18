import Foundation

// Builds arguments only. Nothing here reads the board, runs a command, or starts work.
struct ReviewedRequest: Identifiable {
    let card: Card
    let rootID: Int?

    init(card: Card, tree: BoardTree) {
        self.card = card
        rootID = tree.topLevelRoot(of: card.id)?.id
    }

    // `feature` and `develop` target the built-in root, not an arbitrary project.
    var supportsBuiltInWorkflow: Bool { rootID == 1 && Self.isOrdinaryRequest(card) }
    var id: Int { card.id }
    var featureKey: String { "mac-request-\(id)-r\(card.revision)" }

    static func isOrdinaryRequest(_ card: Card) -> Bool {
        card.parentID != nil && card.feature == nil && (card.key == "card-\(card.id)" || card.kind == "card")
    }

    // `feature` has no description flag. Carry the description as part of the
    // original goal, not as an extra acceptance check or an update to the source.
    var goal: String {
        card.description.isEmpty ? card.title : card.title + "\n\nRequest description:\n" + card.description
    }

    var briefIssues: [String] {
        var issues: [String] = []
        if !card.hasOrdinaryContent { issues.append("Saved description/checks are unavailable. Refresh with a compatible server before continuing.") }
        if Self.trim(goal).isEmpty || Self.trim(card.title).isEmpty || goal.utf8.count > 4096 {
            issues.append("Save a nonempty title and fit the combined title and description within 4,096 UTF-8 bytes.")
        }
        let checks = card.acceptanceChecks
        if checks.count > 16 { issues.append("Save at most 16 acceptance checks for reviewed work.") }
        // Rust compares trimmed UTF-8, rather than Swift's canonical equivalence.
        var seen = Set<Data>()
        for (index, check) in checks.enumerated() {
            let trimmed = Self.trim(check)
            if trimmed.isEmpty || check.utf8.count > 1024 || !seen.insert(Data(trimmed.utf8)).inserted {
                issues.append("Check \(index + 1) must be nonempty, distinct after trimming, and at most 1,024 UTF-8 bytes.")
            }
        }
        if ([goal] + checks).contains(where: { $0.utf8.contains(0) }) {
            issues.append("NUL cannot be passed to the CLI. Remove it from the saved request.")
        }
        return issues
    }

    fileprivate static func trim(_ text: String) -> String {
        // Unicode White_Space, as used by Rust str::trim (not all of Foundation's spaces).
        let whitespace = CharacterSet(charactersIn: "\u{0009}\u{000a}\u{000b}\u{000c}\u{000d}\u{0020}\u{0085}\u{00a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}")
        return text.trimmingCharacters(in: whitespace)
    }
}

struct ReviewedRequestCommands {
    let request: ReviewedRequest
    let executable: String
    let home: String
    let executableAvailable: Bool
    var repo = "" { didSet { if !repo.utf8.elementsEqual(oldValue.utf8) { prerequisitesConfirmed = false } } }
    var base = "" { didSet { if base != oldValue { prerequisitesConfirmed = false } } }
    var prerequisitesConfirmed = false
    var actor = ""
    var featureCard = ""
    var promote = false

    init(request: ReviewedRequest, cli: CLI, isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }) {
        self.request = request
        executable = cli.executablePath
        // The Rust CLI gives PANDA_SOCKET priority even over --home.
        home = cli.environment["PANDA_SOCKET"] ?? cli.durableHome ?? ""
        executableAvailable = Self.absolutePath(executable) && isExecutable(executable)
    }

    var setupIssues: [String] {
        var issues: [String] = []
        if !request.supportsBuiltInWorkflow { issues.append("This guide is only available for requests on the built-in Pandaemon project.") }
        if !executableAvailable { issues.append("Install the matching panda CLI or set PANDAEMON_CLI to its absolute executable path, then reopen the guide.") }
        if !Self.absolutePath(home) { issues.append("The app needs an absolute Pandaemon home. Check its PANDA_SOCKET or PANDAEMON_HOME configuration.") }
        return issues
    }

    var targetIssues: [String] {
        var issues: [String] = []
        if !Self.absolutePath(repo) { issues.append("Enter the absolute path to the supported checkout.") }
        if base.utf8.count != 40 || !base.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) {
            issues.append("Enter the exact base: a full 40-character lowercase Git SHA.")
        }
        return issues
    }

    private static func absolutePath(_ path: String) -> Bool {
        path.hasPrefix("/") && !path.utf8.contains(0)
    }

    func preflight(_ action: Preflight) -> String? {
        guard setupIssues.isEmpty else { return nil }
        return command(action.arguments)
    }

    enum Preflight: String, CaseIterable {
        case featureHelp = "feature --help", developHelp = "develop --help", show, providers
        var arguments: [String] {
            switch self {
            case .featureHelp: return ["feature", "--help"]
            case .developHelp: return ["develop", "--help"]
            case .show, .providers: return [rawValue]
            }
        }
    }

    var localBaseLookup: String? {
        guard request.supportsBuiltInWorkflow, Self.absolutePath(repo) else { return nil }
        return Self.literalCommand(["/usr/bin/git", "-C", repo, "rev-parse", "--verify", "HEAD"])
    }

    var validActor: Bool {
        !ReviewedRequest.trim(actor).isEmpty && actor.utf8.count <= 128 && !actor.utf8.contains(0)
    }

    var featureCommand: String? {
        guard ready, validActor else { return nil }
        let checks = request.card.acceptanceChecks.map { "--acceptance-check=\($0)" }
        return command(["feature", "--id=\(request.featureKey)", "--title=\(request.goal)", "--actor=\(actor)"] + checks)
    }

    var validFeatureCard: Bool {
        featureCard.utf8.allSatisfy { (48...57).contains($0) }
            && Int64(featureCard).map { $0 >= 2 && $0 != Int64(request.id) && String($0) == featureCard } == true
    }

    var developCommand: String? {
        guard ready, validFeatureCard else { return nil }
        return command(["develop", "--feature-card=\(featureCard)", "--repo=\(repo)", "--base=\(base)"] + (promote ? ["--promote"] : []))
    }

    private var ready: Bool {
        prerequisitesConfirmed && setupIssues.isEmpty && targetIssues.isEmpty && request.briefIssues.isEmpty
    }

    private func command(_ arguments: [String]) -> String? {
        // Prevent stale terminal overrides from redirecting the explicitly selected board.
        Self.literalCommand(["/usr/bin/env", "-u", "PANDA_SOCKET", executable, "--home=\(home)"] + arguments)
    }

    // Single physical line, no trailing newline. Both macOS zsh and Bash
    // support ANSI-C quotes. Octal escapes keep terminal controls, invisible
    // Unicode, apostrophes and history expansion out of the pasted input.
    static func literalCommand(_ arguments: [String]) -> String? {
        guard !arguments.contains(where: { $0.utf8.contains(0) }) else { return nil }
        return arguments.map { argument in
            if !argument.isEmpty && argument.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || "_-/=.".utf8.contains($0) }) {
                return argument
            }
            let escaped = argument.utf8.map { byte -> String in
                if (32...126).contains(byte), ![33, 39, 92].contains(byte) { return String(UnicodeScalar(byte)) }
                let octal = String(byte, radix: 8)
                return "\\" + String(repeating: "0", count: 3 - octal.count) + octal
            }.joined()
            return "$'" + escaped + "'"
        }.joined(separator: " ")
    }
}
