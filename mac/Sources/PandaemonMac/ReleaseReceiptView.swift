import SwiftUI

struct ReleaseReceiptView: View {
    let receipt: ReleaseReceipt
    let home: String?
    @State private var showingLog = false

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text("Deployment: \(receipt.deployment) · \(receipt.outcome ?? "Outcome unavailable")")
                .font(.caption.bold())
            if let reason = receipt.reason {
                Text("Reason: \(reason)").font(.caption).textSelection(.enabled)
            }
            if let digest = receipt.digest {
                Text("Digest: \(digest)").font(.caption).textSelection(.enabled)
            }
            if let log = receipt.log, let home {
                Button("View local log…") { showingLog = true }.font(.caption)
                    .sheet(isPresented: $showingLog) {
                        ReleaseLogPreview(deployment: receipt.deployment, reference: log, home: home)
                    }
            } else {
                Text("Local log unavailable.").font(.caption).foregroundColor(.secondary)
            }
        }
    }
}

private struct ReleaseLogPreview: View {
    let deployment: String
    let reference: ReleaseLogReference
    let home: String
    @Environment(\.dismiss) private var dismiss
    @State private var result: Result<ReleaseLog, Error>?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Deployment log: \(deployment)").font(.headline)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Divider()
            switch result {
            case .success(let log):
                if log.truncated {
                    Text("Showing only the first \(ReleaseLog.byteLimit / 1024) KiB.")
                        .font(.caption).foregroundColor(.secondary)
                }
                if log.text.isEmpty {
                    Text("The local log is empty.").foregroundColor(.secondary)
                } else {
                    ScrollView {
                        Text(verbatim: log.text).font(.system(.body, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            case .failure:
                Text("Local log unavailable. It may be missing, unreadable, or outside the supported log location.")
                    .foregroundColor(.secondary)
            case nil:
                ProgressView("Reading local log…")
            }
        }
        .padding(20).frame(width: 620, height: 400, alignment: .topLeading)
        .task {
            let reference = reference, home = home
            let loaded = await Task.detached(priority: .userInitiated) {
                Result { try ReleaseLog.read(reference, home: home) }
            }.value
            if !Task.isCancelled { result = loaded }
        }
    }
}
