import DaemonClient
import Foundation
import Observation

enum SetupPreset: String, CaseIterable {
    case none = "No extra rules"
    case russia = "Russia"
    case china = "China"

    var rule: LocalRule? {
        switch self {
        case .none: nil
        case .russia: LocalRule(kind: .geosite, target: "category-ru", route: .direct)
        case .china: LocalRule(kind: .geosite, target: "cn", route: .direct)
        }
    }
}

@Observable
final class SetupFlow {
    enum Step { case welcome, link, routing }
    private(set) var step = Step.welcome
    private(set) var busy = false
    var link = ""
    var preset = SetupPreset.none
    var notice: String?

    var emptyLink: Bool { link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    func back() {
        guard !busy else { return }
        link = ""
        preset = .none
        step = step == .routing ? .link : .welcome
    }

    func skipLink() {
        guard step == .link, !busy else { return }
        link = ""
        step = .routing
    }

    func advance(_ model: ConnectionModel, finish: () -> Void) async {
        guard !busy, !model.preparingUpdate, model.migration?.running != true else { return }
        switch step {
        case .welcome: step = .link
        case .link:
            guard !emptyLink, canSave(model) else { return }
            busy = true
            defer { busy = false }
            switch await model.portals.addFromSetup(link) {
            case .success(let warning):
                link = ""
                step = .routing
                notice = warning
            case .failure(let message): notice = message
            }
        case .routing:
            if let rule = preset.rule {
                guard canSave(model) else { return }
                busy = true
                let result = await model.portals.routing.save(.add(rule))
                if let message = result.notice {
                    if result.saved { preset = .none }
                    notice = message
                    busy = false
                    return
                }
            }
            // Ignore further clicks until the flight closes the window.
            busy = true
            finish()
        }
    }

    private func canSave(_ model: ConnectionModel) -> Bool {
        guard model.status.stage == .disconnected, model.pendingChange == nil,
            !model.protectionWarning, !model.savingProtection, !model.services.isRestartingAgent
        else {
            notice =
                model.status.isAvailable
                ? "Wait until Teleport is disconnected before changing portals or routing in setup."
                : "Open Teleport in the menu bar and check the background service, then try again."
            return false
        }
        return true
    }
}
