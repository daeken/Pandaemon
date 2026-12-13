import SwiftUI

struct EvidenceCitation: Identifiable {
    let cardID: Int
    let id: Int
    let revision: Int
    let name: String
    let result: [String: Any]

    init?(_ value: Any?) {
        let fields = JSONSnapshot.fields(value)
        guard let cardID = fields["card_id"] as? Int, cardID > 0,
              let id = fields["product_id"] as? Int, id > 0,
              let revision = fields["revision"] as? Int, revision > 0 else { return nil }
        self.cardID = cardID
        self.id = id
        self.revision = revision
        name = JSONSnapshot.string(fields["name"]) ?? "Published product"
        result = JSONSnapshot.fields(fields["result"])
    }

    var address: String { "Card #\(cardID) · product \(id) · revision \(revision)" }
}

struct AnswerPayloadView: View {
    let payload: [String: Any]
    @State private var source: EvidenceCitation?

    var body: some View {
        let trace = JSONSnapshot.fields(payload["trace"])
        VStack(alignment: .leading, spacing: 10) {
            BoardDisplayText(JSONSnapshot.string(payload["answer"]) ?? "Answer recorded.", selectable: true)
            if trace["version"] as? Int == 1 {
                Divider()
                Text("Citation trail").font(.headline)
                let reviewed = trace["reviewed_definitions"] as? [[String: Any]] ?? []
                ForEach(Array(reviewed.enumerated()), id: \.offset) { _, path in
                    citation("Reviewed definition", path["definition"])
                    citation("Approval of that revision", path["review"])
                }
                citation("Closed implementation", trace["implementation"])
                let verified = trace["verifications"] as? [[String: Any]] ?? []
                ForEach(Array(verified.enumerated()), id: \.offset) { _, path in
                    citation("Integration that consumed this implementation", path["integration"])
                    citation("Verification of that integration", path["verification"])
                    if let evidence = HistoricalCountEvidence(trace: trace, verificationPath: path) {
                        historicalCounts(evidence)
                    }
                }
            } else if let evidence = prettyJSON(payload["evidence"]) {
                DisclosureGroup("Recorded evidence (older format)") {
                    Text(evidence).font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
        .sheet(item: $source) { CitationHistory(citation: $0) }
    }

    @ViewBuilder private func citation(_ role: String, _ value: Any?) -> some View {
        if let citation = EvidenceCitation(value) {
            citationButton(role, citation)
        }
    }

    private func citationButton(_ role: String, _ citation: EvidenceCitation) -> some View {
        Button { source = citation } label: {
            VStack(alignment: .leading, spacing: 3) {
                Label(role, systemImage: "arrow.up.right.square")
                BoardDisplayText(citation.address, style: .caption1, color: .secondaryLabelColor)
                    .allowsHitTesting(false).accessibilityHidden(true)
            }.contentShape(Rectangle())
        }.buttonStyle(.link).accessibilityLabel(Text(verbatim: "\(role), \(citation.address)"))
    }

    private func historicalCounts(_ evidence: HistoricalCountEvidence) -> some View {
        GroupBox("Historical count evidence · verifier-attested fixture") {
            VStack(alignment: .leading, spacing: 10) {
                Text("These observations are from the fixture for this cited verification. Fixture IDs do not identify live board cards.")
                    .font(.caption).foregroundColor(.secondary)
                ForEach(Array(evidence.cases.enumerated()), id: \.offset) { _, item in
                    Divider()
                    VStack(alignment: .leading, spacing: 4) {
                        Text(item.title).font(.subheadline.bold())
                        BoardDisplayText(item.fixturePath, selectable: true)
                        BoardDisplayText(item.subjectColumn)
                        BoardDisplayText(item.expectedText)
                        BoardDisplayText(item.observedText)
                        citationButton("Rule’s reviewed definition", item.definition)
                        citationButton("Approval of this definition revision", item.review)
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private func prettyJSON(_ value: Any?) -> String? {
    guard let value, JSONSerialization.isValidJSONObject(value),
          let bytes = try? JSONSerialization.data(withJSONObject: value, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]) else { return nil }
    return String(decoding: bytes, as: UTF8.self)
}

/// Keep the question in place. A citation may point outside the current board
/// snapshot, so fetch it by card ID and still show the saved product if offline.
private struct CitationHistory: View {
    @Environment(\.dismiss) private var dismiss
    let citation: EvidenceCitation
    @State private var history: String?
    @State private var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(citation.name).font(.headline)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Text(citation.address).font(.caption).textSelection(.enabled)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text("Published result at the cited revision").font(.subheadline.bold())
                    if let summary = JSONSnapshot.string(citation.result["summary"]) {
                        Text(summary).textSelection(.enabled)
                    }
                    if let verdict = JSONSnapshot.string(citation.result["verdict"]) { Text("Verdict: \(verdict)") }
                    if let commit = JSONSnapshot.string(citation.result["commit"]) { Text("Commit: \(commit)").textSelection(.enabled) }
                    if let result = prettyJSON(citation.result), !citation.result.isEmpty {
                        DisclosureGroup("Full published result") {
                            Text(result).font(.caption.monospaced()).textSelection(.enabled)
                        }
                    }
                    Divider()
                    if let history {
                        let card = JSONSnapshot.fields(JSONSnapshot(history).object["card"])
                        Text(JSONSnapshot.string(card["title"]) ?? "Source card").font(.headline)
                        DisclosureGroup("Source card history (JSON)") {
                            Text(history).font(.caption.monospaced()).textSelection(.enabled)
                        }
                    } else if let failure {
                        Text("Source card history unavailable: \(failure)").foregroundColor(.secondary)
                    } else { ProgressView("Loading source card…") }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(20).frame(width: 600, height: 450)
        .onAppear {
            let id = citation.cardID
            DispatchQueue.global(qos: .userInitiated).async {
                let loaded = Result { try CLI().formattedJSON(["history", String(id)]) }
                DispatchQueue.main.async {
                    switch loaded {
                    case .success(let text): history = text
                    case .failure(let error): failure = error.localizedDescription
                    }
                }
            }
        }
    }
}
