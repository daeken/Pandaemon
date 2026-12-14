import SwiftUI

// Presentation only: the decoded eligibility data and retry gate remain intact.
// Both card surfaces consume this value, so a refresh recomputes it from the card.
struct CardWaitingPresentation {
    enum Surface { case detail, tile }

    struct Warning {
        let title: String
        let symbol: String
        let color: Color
        let reasons: [String]
    }

    struct Notice {
        let reason: String?
        let reasonSymbol: String?
        let retryText: String?
    }

    let warning: Warning?
    let notice: Notice?

    init(card: Card, surface: Surface) {
        func isNormalTerminalReason(_ reason: String) -> Bool {
            card.column == "Done" && reason == "column is done"
        }

        let reasons = card.reasons.filter { !isNormalTerminalReason($0) }
        if surface == .detail && !reasons.isEmpty {
            warning = Warning(title: "Waiting on", symbol: "exclamationmark.circle", color: .orange, reasons: reasons)
        } else {
            warning = nil
        }

        let reason = card.waitingReason.flatMap { isNormalTerminalReason($0) ? nil : $0 }
        let retryText = card.retryEligibility.map {
            "Retry eligible from \($0.formatted(date: .abbreviated, time: .standard))"
        }
        if reason != nil || retryText != nil {
            notice = Notice(reason: reason,
                            reasonSymbol: reason == nil ? nil : (card.column == "Blocked" ? "hand.raised" : "clock"),
                            retryText: retryText)
        } else {
            notice = nil
        }
    }
}
