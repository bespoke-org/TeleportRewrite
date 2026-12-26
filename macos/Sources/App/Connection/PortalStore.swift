import DaemonClient
import Foundation
import Observation

/// Keep editing independent of the menu's short-lived selection and connection requests.
@Observable
final class PortalStore {
    private let client: DaemonClient?
    let routing: RoutingStore
    private let defaults: UserDefaults
    private(set) var favouriteIDs: [String]
    private(set) var refreshingID: String?
    private(set) var names: [String: String]
    private(set) var list: DestinationList?
    private(set) var catalogRevision = 0
    private(set) var busy = false
    @ObservationIgnored var onChange: (() -> Void)?
    var notice: String?

    init(client: DaemonClient?, defaults: UserDefaults = .standard) {
        self.client = client
        routing = RoutingStore(client: client)
        self.defaults = defaults
        favouriteIDs = defaults.stringArray(forKey: "favouriteDestinationIDs") ?? []
        names = defaults.dictionary(forKey: "portalNames") as? [String: String] ?? [:]
        // The picker only enables sources matching the subscription's fetched revision.
        routing.onSourceConflict = { [weak self] in await self?.load() }
    }

    func toggleFavourite(_ id: String) {
        if favouriteIDs.contains(id) {
            favouriteIDs.removeAll { $0 == id }
        } else {
            favouriteIDs.append(id)
        }
        defaults.set(favouriteIDs, forKey: "favouriteDestinationIDs")
    }

    // The original name participates in the node ID. A display name must never change selection.
    func rename(_ key: String, to name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let value = trimmed.isEmpty ? nil : trimmed
        guard names[key] != value else { return }
        names[key] = value
        defaults.set(names, forKey: "portalNames")
    }

    func shareLink(_ target: PortalTarget) async throws -> String {
        guard let client else { throw DaemonProtocolError.unsupportedOperation }
        return try await client.shareLink(target)
    }

    func load() async {
        guard !busy, let client else { return }
        busy = true
        defer { busy = false }
        await reload(using: client, afterChange: false)
    }

    private func reload(using client: DaemonClient, afterChange: Bool) async {
        let previous = list
        do {
            list = try await client.destinationList(forManagement: true)
        } catch {
            // Keep the editor anchored to its row if the daemon stops responding.
            if !Task.isCancelled, list != nil, notice == nil {
                notice = "Couldn’t reload portals. Reopen Portals to try again."
            }
        }
        // Routing can change without any change to subscription metadata. A fast load
        // can start and finish before SwiftUI sees the busy state.
        catalogRevision += 1
        // A refresh can replace servers without changing any subscription metadata.
        if afterChange || (previous != nil && previous != list) { onChange?() }
    }

    @discardableResult
    func update(_ change: PortalChange, name: String = "") async -> Bool {
        guard !busy, let client else { return false }
        busy = true
        if case .refreshSubscription(let id) = change { refreshingID = id }
        defer {
            busy = false
            refreshingID = nil
        }
        do {
            switch try await client.updatePortals(change) {
            case .nodesImported(let ids) where ids.isEmpty:
                notice = "This portal is already in your destinations."
            case .nodesImported(let ids) where ids.count == 1:
                rename(Destination.nameKey(ids[0]), to: name)
            case .nodesImported:
                if !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    notice = "Use the sliders beside each portal to give it a name."
                }
            case .subscriptionAdded(let id):
                rename(PortalSubscription.nameKey(id), to: name)
            case .subscriptionRefreshed(let hasWarning):
                // Other clients can change routing between loads. Keep provider diagnostics private.
                if hasWarning {
                    notice =
                        "Subscription refreshed with a warning. Check for skipped portals or disabled TCP routing."
                }
            case .nodeDeleted(let id): rename(Destination.nameKey(id), to: "")
            case .subscriptionDeleted(let id): rename(PortalSubscription.nameKey(id), to: "")
            }
            await reload(using: client, afterChange: true)
            return true
        } catch DaemonProtocolError.unsupportedOperation {
            notice = "Update Teleport’s background service to use this action."
        } catch let failure as DaemonFailure {
            // Provider diagnostics can contain credentials. Keep them out of alerts.
            if failure.isRoutingNotApplied {
                if case .deleteSubscription(let id) = change {
                    rename(PortalSubscription.nameKey(id), to: "")
                }
                notice = RoutingStore.savedWarning
                await reload(using: client, afterChange: true)
                return true
            }
            if failure.isRoutingBusy {
                notice = RoutingStore.busyMessage
                return false
            }
            if failure.code == .notFound {
                notice = "This item is no longer available."
                await reload(using: client, afterChange: true)
                return false
            }
            switch change {
            case .importNode: notice = "Couldn’t import the portal. Check the config link."
            case .addSubscription:
                notice = "Couldn’t add the subscription. Check its URL and your connection."
            case .refreshSubscription:
                notice =
                    "Couldn’t refresh the subscription. The existing portals are still available."
            case .deleteNode, .deleteSubscription:
                notice =
                    failure.code == .conflict
                    ? "Switch destinations or disconnect before deleting this item."
                    : "Couldn’t delete this item. Try again."
                // The selection may have been cleared before the catalog write failed.
                await reload(using: client, afterChange: true)
            }
        } catch {
            notice = "Couldn’t confirm the change. Check the list before trying again."
            await reload(using: client, afterChange: true)
        }
        return false
    }
}

extension Destination {
    static func nameKey(_ id: String) -> String { "node.\(id)" }
    var nameKey: String { Self.nameKey(id) }

    func displayName(_ names: [String: String]) -> String {
        source?.id == nil ? names[nameKey] ?? name : name
    }
}

extension PortalSubscription {
    static func nameKey(_ id: String) -> String { "subscription.\(id)" }
    var nameKey: String { Self.nameKey(id) }

    static func fallbackName(_ id: String) -> String {
        id == "local" ? "Local File" : "Subscription"
    }

    var defaultName: String {
        if let profileTitle { return profileTitle }
        if id != "local", let host, !host.isEmpty { return host }
        return Self.fallbackName(id)
    }
}

extension DestinationList {
    var standalone: [Destination] { nodes.filter { $0.source?.id == nil } }

    // Restored records can share an ID. Never offer another account’s links.
    func uniqueSubscription(id: String) -> PortalSubscription? {
        let matches = subscriptions.filter { $0.id == id }
        return matches.count == 1 ? matches.first : nil
    }
}
