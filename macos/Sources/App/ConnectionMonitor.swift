import Combine
import DaemonClient
import Foundation

enum DestinationCatalog: Equatable {
    case loading, unavailable, failed
    case loaded([Destination])
}

@MainActor
final class ConnectionMonitor: ObservableObject {
    @Published private(set) var status = DaemonStatus.checking
    @Published private(set) var catalog = DestinationCatalog.loading

    private let client: DaemonStatusClient
    private var observation: Task<Void, Never>?
    private var catalogRequest: Task<Void, Never>?
    private var panelIsOpen = false

    init() {
        let path = ProcessInfo.processInfo.environment["TP_SOCKET"] ?? "/tmp/teleport.sock"
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "development"
        let client = DaemonStatusClient(path: path, clientVersion: version)
        self.client = client
        observation = Task { [weak self] in
            await client.observe { @MainActor [weak self] status in
                self?.receive(status)
            }
        }
    }

    private func receive(_ update: DaemonStatus) {
        guard update != status else { return }
        let wasAvailable = status.isAvailable
        status = update
        if panelIsOpen, wasAvailable != update.isAvailable || update == .unavailable {
            refreshCatalog()
        }
    }

    func panelOpened() {
        panelIsOpen = true
        refreshCatalog()
    }

    func panelClosed() {
        panelIsOpen = false
        catalogRequest?.cancel()
        catalogRequest = nil
        catalog = .loading
    }

    private func refreshCatalog() {
        catalogRequest?.cancel()
        guard status.isAvailable else {
            catalog = status == .checking ? .loading : .unavailable
            return
        }
        catalog = .loading
        catalogRequest = Task { [weak self, client] in
            let result: DestinationCatalog
            do {
                result = .loaded(try await client.listDestinations())
            } catch {
                result = .failed
            }
            guard !Task.isCancelled else { return }
            self?.catalog = result
        }
    }

    deinit {
        observation?.cancel()
        catalogRequest?.cancel()
    }
}
