import SwiftUI
import Testing

@testable import DaemonClient
@testable import TeleportMenuBar

@MainActor
struct ConnectionModelTests {
    @Test func preparingAnUpdatePausesCommandsAndRegistrationUntilCancelled() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let agent = TestService(.enabled)
        let model = ConnectionModel(client: daemon.client, agent: agent)
        try await waitUntil { model.status.stage == .disconnected }
        _ = try await model.pauseForUpdate()
        model.panelOpened()
        model.retryRegistration()
        model.restartAgent()
        model.toggleConnection()
        #expect(model.preparingUpdate)
        #expect(model.powerAction == nil)
        #expect(await agent.restarts == 0)
        #expect(daemon.commands.isEmpty)
        model.resumeAfterUpdate()
        try await waitUntil { daemon.statusReads == 2 }
        #expect(!model.preparingUpdate)
    }

    @Test func killSwitchRestoresWarningAndWaitsForRelease() async throws {
        let daemon = TestDaemon()
        daemon.supportsKillSwitch = true
        let model = try await openPanel(
            daemon, snapshot: #""stage":"disconnected","kill_switch":"armed""#)
        #expect(model.blocking && !model.canChangeProtection)
        #expect(model.statusTitle == "Internet blocked")
        #expect(model.powerAction == .connect("oslo"))
        model.allowDirectTraffic()
        model.allowDirectTraffic()
        try await waitUntil { daemon.commands == ["disconnect"] }
        #expect(model.blocking)
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected","kill_switch":"enabled"}}"#)
        try await waitUntil { model.canChangeProtection }
        #expect(!model.protectionWarning && model.killSwitch == .enabled)
        model.setKillSwitch(false)
        model.setKillSwitch(false)
        try await waitUntil { daemon.commands == ["disconnect", "patch_settings"] }
    }

    @Test func killSwitchTracksRecoveryAndUnknownState() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"reconnecting","mode":"tun","kill_switch":"armed""#)
        #expect(model.blocking)
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","mode":"tun","kill_switch":"armed"}}"#)
        try await waitUntil { model.status.isVPNConnected }
        #expect(!model.protectionWarning && !model.canChangeProtection)
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected","kill_switch":"unknown"}}"#)
        try await waitUntil { model.protectionUnconfirmed }
        #expect(!model.blocking && !model.canChangeProtection)
    }

    @Test func openingMenuPreloadsPortalsBeforeSettings() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        let menu = NSHostingView(rootView: MenuBarView(model: model))
        menu.frame = NSRect(x: 0, y: 0, width: 280, height: 200)
        menu.layoutSubtreeIfNeeded()
        // The destination picker and portal management list have separate requests.
        daemon.savedDestination("oslo")
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil && model.portals.list != nil }
        #expect(model.portals.list?.nodes.count == 2)
        withExtendedLifetime(menu) {}
    }

    @Test func pickerRefreshesForPortalChangesButNotTheInitialList() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil }
        let initial = model.catalog

        daemon.savedDestination("oslo")
        await model.portals.load()
        try #require(model.catalog == initial)

        daemon.savedDestination("warsaw")
        await model.portals.load()
        daemon.savedDestination("warsaw")
        try await waitUntil { model.catalog.list?.savedNodeID == "warsaw" }
    }

    @Test(arguments: [false, true])
    func refreshWithUnchangedMetadataReloadsPickerOnlyOnSuccess(reject: Bool) async throws {
        let daemon = TestDaemon()
        daemon.supportsRefresh = true
        try await daemon.start(snapshot: #""stage":"disconnected""#, reject: reject)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil }
        daemon.savedDestination("oslo")
        await model.portals.load()
        let initial = model.catalog
        if !reject {
            daemon.savedDestination("oslo")
            daemon.savedDestination("warsaw")
        }
        await model.refreshSubscription("north")
        #expect(daemon.commands == ["refresh_subscription"])
        if reject {
            #expect(model.catalog == initial)
            #expect(model.destinations.notice?.contains("private") == false)
        } else {
            try await waitUntil { model.catalog.list?.savedNodeID == "warsaw" }
            #expect(model.destinations.notice == nil)
        }
    }

    @Test func datapathWarningsRefreshOpenRoutingWithoutAConnectionChange() async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        let confirmed = #"{"result":"routing","sources":[],"local_rules":[]}"#
        daemon.routing = confirmed
        try await daemon.start(snapshot: #""stage":"connected","mode":"tun""#)
        let model = ConnectionModel(client: daemon.client, defaults: defaults)
        try await waitUntil { model.status.isVPNConnected }
        let initial = model.status
        let routing = model.portals.routing
        daemon.savedDestination("oslo")
        let pane = RoutingSettings(
            store: model.portals, selected: true, connection: initial.snapshot
        ).environment(\.scenePhase, .active).defaultAppStorage(defaults)
        let host = NSHostingView(rootView: pane)
        host.frame = NSRect(x: 0, y: 0, width: 520, height: 462)
        try await waitUntil {
            host.layoutSubtreeIfNeeded()
            return routing.snapshot != nil
        }

        let warning =
            #"{"event":"notice","notice":{"severity":"warning","code":"datapath_unavailable","message":"private"}}"#
        daemon.routing =
            #"{"result":"routing","sources":[],"local_rules":[{"kind":"exact","target":"cdn.test","route":"block"}],"unconfirmed":true}"#
        daemon.emit(warning.replacingOccurrences(of: "datapath_unavailable", with: "unsupported"))
        daemon.emit(warning)
        try await waitUntil {
            host.layoutSubtreeIfNeeded()
            return routing.snapshot?.unconfirmed == true
        }
        #expect(routing.snapshot?.localRules.first?.target == "cdn.test")
        #expect(routing.datapathWarnings == 1)
        #expect(daemon.statusReads == 1)

        // An error causes resubscription. A warning can arrive before its initial status reply.
        daemon.routing = confirmed
        daemon.eventBeforeStatus = warning
        daemon.emit(#"{"event":"notice","notice":{"severity":"error","code":"internal"}}"#)
        try await waitUntil {
            host.layoutSubtreeIfNeeded()
            return routing.snapshot?.localRules == []
        }
        #expect(routing.snapshot?.unconfirmed == nil)
        #expect(routing.notice == nil)
        #expect(model.status == initial)
        #expect(model.connectionMessage == nil)
        #expect(daemon.statusReads == 2)
        #expect(daemon.commands.isEmpty)
    }

    @Test func refreshWarningReachesMenuWithoutCachedRoutingState() async throws {
        let daemon = TestDaemon()
        daemon.supportsRefresh = true
        daemon.refreshWarning = true
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        daemon.savedDestination("oslo")
        await model.refreshSubscription("north")
        let notice = try #require(model.destinations.notice)
        #expect(notice.contains("TCP routing"))
        #expect(!notice.contains("private"))
    }

    @Test func manualResultSurvivesOverlappingSubscriptionRefresh() async throws {
        let daemon = TestDaemon()
        daemon.cachedProbes = #"[{"node_id":"oslo","ttfb_ms":42}]"#
        daemon.probeEvents = [#"{"node_id":"oslo","ttfb_ms":17}"#]
        daemon.supportsRefresh = true
        let model = try await openPanel(daemon, holdAcknowledgement: true)
        let node = try #require(model.catalog.list?.nodes.first)
        #expect(model.catalog.list?.probes[node.id]?.label == "42 ms")
        model.destinations.checkLatency([node])
        try await waitUntil { daemon.commands == ["probe_nodes"] }
        daemon.savedDestination("oslo")
        await model.refreshSubscription("north")
        #expect(daemon.commands == ["probe_nodes", "refresh_subscription"])
        daemon.acknowledge()
        try await waitUntil { model.destinations.checking.isEmpty }
        daemon.savedDestination("warsaw")
        try await waitUntil { model.catalog.list?.savedNodeID == "warsaw" }
        #expect(model.catalog.list?.probes["oslo"]?.label == "17 ms")
    }

    @Test func manualChecksUpdateEachRowAndLeaveSelectionAlone() async throws {
        let daemon = TestDaemon()
        daemon.probeEvents = [
            #"{"node_id":"warsaw","ttfb_ms":38}"#,
            #"{"node_id":"oslo","error":{"code":"io","message":"timeout"}}"#,
        ]
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil }
        let nodes = try #require(model.catalog.list?.nodes)
        model.destinations.checkLatency(nodes)
        model.destinations.checkLatency(nodes)
        #expect(model.destinations.checking.count == 2)
        try await waitUntil { model.destinations.checking.isEmpty }
        let list = try #require(model.catalog.list)
        #expect(list.probes["oslo"]?.label == "Failed")
        #expect(list.probes["warsaw"]?.label == "38 ms")
        #expect(list.probes.count == 2)
        #expect(list.savedNodeID == "oslo")
        #expect(daemon.commands == ["probe_nodes"])
        #expect(model.destinations.notice == nil)
    }

    @Test func failedManualCheckLeavesPreviousResultAndClearsUnfinishedRows() async throws {
        let daemon = TestDaemon()
        daemon.cachedProbes = #"[{"node_id":"oslo","ttfb_ms":42}]"#
        daemon.probeEvents = [
            #"{"node_id":"oslo","error":{"code":"datapath_unavailable","message":"private"}}"#
        ]
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil }
        model.destinations.checkLatency(try #require(model.catalog.list?.nodes))
        try await waitUntil { model.destinations.checking.isEmpty }
        #expect(model.catalog.list?.probes["oslo"]?.label == "42 ms")
        #expect(model.destinations.notice?.contains("private") == false)
        #expect(daemon.commands == ["probe_nodes"])
    }

    @Test func pickerReadsCachedMeasurementsOnEachOpen() async throws {
        let daemon = TestDaemon()
        daemon.cachedProbes = #"[{"node_id":"oslo","ttfb_ms":42}]"#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list?.savedNodeID == "oslo" }
        daemon.cachedProbes = #"[{"node_id":"oslo","error":{"code":"io","message":"timeout"}}]"#
        #expect(model.catalog.list?.probes["oslo"]?.label == "42 ms")
        #expect(model.catalog.list?.probes["warsaw"] == nil)
        model.panelClosed()
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { if case .loaded = model.catalog { true } else { false } }
        #expect(model.catalog.list?.probes["oslo"]?.label == "Failed")
        #expect(daemon.commands.isEmpty)
    }

    @Test(arguments: [false, true])
    func launchConnectsOnceWithTheMenuClosed(openBriefly: Bool) async throws {
        let daemon = TestDaemon()
        let helper = TestService(.enabled)
        let model = ConnectionModel(
            client: daemon.client, helper: helper, connectOnLaunch: true)
        try await waitUntil { model.status == .unavailable }
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        if openBriefly {
            try await waitUntil { model.status.stage == .disconnected }
            model.panelOpened()
            model.panelClosed()
        }
        daemon.savedDestination("warsaw")

        try await waitUntil { daemon.commands == ["connect"] }
        #expect(model.pendingChange == .connect("warsaw"))
        #expect(await helper.checks == [true])
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","node_id":"warsaw","mode":"tun"}}"#)
        try await waitUntil { model.status.isVPNConnected && model.pendingChange == nil }

        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.status.stage == .disconnected }
        model.panelOpened()
        daemon.savedDestination("warsaw")
        try await waitUntil { model.powerAction == .connect("warsaw") }
        #expect(daemon.commands == ["connect"])
    }

    @Test(arguments: [ConnectionStage.connected, .connecting, .disconnecting, .disconnected])
    func launchLeavesExistingSessionAlone(stage: ConnectionStage) async throws {
        let daemon = TestDaemon()
        try await daemon.start(
            snapshot: #""stage":"\#(stage.rawValue)","node_id":"oslo","mode":"tun""#)
        let model = ConnectionModel(client: daemon.client, connectOnLaunch: true)
        try await waitUntil { model.status.stage == stage }
        if stage == .disconnected {
            // A session started while the initial destination lookup was still in flight.
            daemon.emit(
                #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"oslo"}}"#)
            try await waitUntil { model.status.isVPNConnected }
        }
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.status.stage == .disconnected }
        model.panelOpened()
        daemon.savedDestination("warsaw")
        try await waitUntil { model.powerAction == .connect("warsaw") }
        #expect(daemon.commands.isEmpty)
    }

    @Test(arguments: ["oslo", "warsaw"])
    func launchRechecksThePortalAfterHelperApproval(selection: String) async throws {
        let daemon = TestDaemon()
        let helper = TestService(.requiresApproval)
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client, helper: helper, connectOnLaunch: true)
        daemon.savedDestination("oslo")
        try await waitUntil { model.awaitingHelperApproval }
        daemon.savedDestination(selection)
        await helper.approve()
        try await waitUntil { model.pendingChange == nil || !daemon.commands.isEmpty }
        #expect(daemon.commands == (selection == "oslo" ? ["connect"] : []))
    }

    @Test func launchSkipsMissingDestinationAndNeverPicksAFallback() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client, connectOnLaunch: true)
        daemon.savedDestination("removed")
        try await waitUntil { model.catalog.list?.savedNodeID == "removed" }
        #expect(model.pendingChange == nil)
        #expect(daemon.commands.isEmpty)
    }

    @Test func disablingConnectOnLaunchWhileLoadingCancelsTheAttempt() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client, connectOnLaunch: true)
        try await waitUntil { model.status.stage == .disconnected }
        model.cancelLaunchConnection()
        daemon.savedDestination("oslo")
        try await waitUntil { model.powerAction == .connect("oslo") }
        #expect(daemon.commands.isEmpty)
    }

    @Test(arguments: [ConnectionStage.waitingForNetwork, .reconnecting])
    func recoveryAllowsSwitchAndImmediateCancellation(stage: ConnectionStage) async throws {
        let daemon = TestDaemon()
        try await daemon.start(
            snapshot: #""stage":"\#(stage.rawValue)","node_id":"oslo","mode":"tun""#)
        let model = ConnectionModel(client: daemon.client, connectOnLaunch: true)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list != nil && model.status.stage == stage }
        #expect(!model.status.isVPNConnected)
        #expect(
            model.statusTitle
                == (stage == .waitingForNetwork ? "Waiting for network…" : "Reconnecting…"))
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"waiting_for_network","mode":"tun","node_id":"warsaw"}}"#
        )
        try await waitUntil {
            model.status.snapshot?.nodeID == "warsaw" && model.pendingChange == nil
        }
        #expect(model.statusTitle == "Waiting for network…")
        model.chooseDestination("oslo")
        try await waitUntil { daemon.commands == ["switch_node", "switch_node"] }
        model.toggleConnection()
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["switch_node", "switch_node", "disconnect"] }
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.pendingChange == nil }
        #expect(model.lastMessage == nil)
    }

    @Test func selectionUsesSavedOrReportedIDAndBlocksChangesDuringTransitions() {
        let nodes = [
            Destination(id: "a", name: "Same"),
            Destination(id: "b", name: "Same"),
            Destination(id: "c", name: "Next"),
        ]
        let list = DestinationList(nodes: nodes, savedNodeID: "a")
        for stage in [
            ConnectionStage.disconnected, .connecting, .connected, .disconnecting,
            .waitingForNetwork, .reconnecting,
        ] {
            let status = DaemonStatus.reported(
                ConnectionSnapshot(stage: stage, mode: .tun, nodeID: "b", lastError: nil))
            #expect(ConnectionChange.disconnect.isConfirmed(by: status) == (stage == .disconnected))
            #expect(ConnectionChange.connect("b").isConfirmed(by: status) == (stage == .connected))
            #expect(!ConnectionChange.connect("a").isConfirmed(by: status))
            #expect(
                ConnectionChange.switchTo("b").isConfirmed(by: status)
                    == (stage == .connected || status.isRecoveringVPN))
            #expect(!ConnectionChange.switchTo("a").isConfirmed(by: status))
            switch stage {
            case .disconnected:
                #expect(list.selectedID(for: status) == "a")
                #expect(list.change(to: "b", status: status) == .save("b"))
                #expect(list.change(to: "a", status: status) == nil)
            case .connected, .waitingForNetwork, .reconnecting:
                #expect(list.selectedID(for: status) == "b")
                #expect(list.change(to: "a", status: status) == .switchTo("a"))
                #expect(list.change(to: "b", status: status) == nil)
            case .connecting, .disconnecting:
                #expect(
                    list.selectedID(for: status) == "b",
                    "Show the destination reported while \(stage)")
                #expect(list.change(to: "a", status: status) == nil)
            }
            #expect(list.change(to: "missing", status: status) == nil)
        }
        #expect(list.change(to: "a", status: .unavailable) == nil)
    }

    @Test(arguments: [nil, RunMode.unknown])
    func unrecognizedModeCannotConfirmOrSwitch(mode: RunMode?) {
        let list = DestinationList(
            nodes: [Destination(id: "next", name: "Next")], savedNodeID: "next")
        let view = ConnectionSnapshot(
            stage: .connected, mode: mode, nodeID: "current", lastError: nil)
        let status = DaemonStatus.reported(view)
        #expect(!status.isVPNConnected)
        #expect(!ConnectionChange.connect("current").isConfirmed(by: status))
        #expect(!ConnectionChange.switchTo("current").isConfirmed(by: status))
        #expect(list.change(to: "next", status: status) == nil)
    }

    @Test(arguments: [ConnectionStage.connected, .disconnecting])
    func disconnectFinishesWithoutASecondCommand(initialStage: ConnectionStage) async throws {
        let daemon = TestDaemon()
        let agent = TestService(.enabled)
        let timeout = Duration.milliseconds(300)
        let model = ConnectionModel(
            client: daemon.client, agent: agent,
            confirmationTimeout: timeout)
        try await waitUntil { model.status == .unavailable }
        #expect(model.statusTitle == "Service unavailable")
        #expect(model.status.stage == nil)
        model.panelOpened()
        #expect(model.catalog == .unavailable)
        model.panelClosed()

        let snapshot =
            #"""
            "stage":"\#(initialStage.rawValue)","mode":"tun",\#
            "node_id":"warsaw","datapath":{"pid":1032}
            """#
        try await daemon.start(snapshot: snapshot)

        model.retryStatus()
        #expect(model.status == .checking)
        try await waitUntil { model.status.stage == initialStage }
        if initialStage == .connected {
            model.toggleConnection()
            #expect(model.pendingChange == .disconnect)
            #expect(model.statusTitle == "Disconnecting…")
            model.toggleConnection()
            try await waitUntil { daemon.commands.count == 1 }
            daemon.emit(
                #"""
                {"event":"state","view":{"stage":"disconnecting",\#
                "mode":"tun","node_id":"warsaw","datapath":{"pid":1032}}}
                """#
            )
            try await waitUntil { model.status.stage == .disconnecting }
            try await waitUntil { model.connectionMessage != nil }
            #expect(model.pendingChange == .disconnect)
        }

        #expect(model.statusTitle == "Disconnecting…")
        #expect(model.powerAction == nil)
        model.toggleConnection()
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected","datapath":{}}}"#)
        try await waitUntil { model.status.stage == .disconnected && model.pendingChange == nil }
        #expect(model.statusTitle == "Disconnected")
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands.count == (initialStage == .connected ? 1 : 0))
        #expect(await agent.restarts == 0)
    }

    @Test(arguments: [true, false])
    func connectNeedsBothAcknowledgementAndTunnelState(stateFirst: Bool) async throws {
        let daemon = TestDaemon()
        try await daemon.start(
            snapshot: #""stage":"disconnected""#, holdAcknowledgement: stateFirst)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("warsaw")
        try await waitUntil { model.powerAction == .connect("warsaw") }
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        #expect(model.pendingChange == .connect("warsaw"))

        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","node_id":"warsaw","mode":"tun"}}"#)
        if stateFirst {
            try await waitUntil { model.status.isVPNConnected }
            #expect(model.pendingChange == .connect("warsaw"))
            daemon.acknowledge()
        }
        try await waitUntil { model.pendingChange == nil && model.powerAction == .disconnect }
        #expect(model.connectionMessage == nil)
    }

    @Test(arguments: [true, false])
    func outcomeRechecksAMissedConnectionOrAnImmediateExit(interrupted: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon)
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        let connected = #""stage":"connected","mode":"tun","node_id":"oslo""#
        if interrupted {
            daemon.emit(#"{"event":"state","view":{\#(connected)}}"#, completesChange: false)
            try await waitUntil { model.status.isVPNConnected }
            daemon.emit(
                #"""
                {"event":"state","view":{"stage":"disconnected","last_error":{
                "code":"core_exited_early","message":"exited","detail":{"reason":"connection_interrupted"}}}}
                """#, completesChange: false)
            daemon.savedDestination("oslo")
            try await waitUntil { model.status.stage == .disconnected }
        } else {
            daemon.setSnapshot(connected)
        }
        daemon.finishChange(#"{"status":"ok","response":{"result":"status",\#(connected)}}"#)
        try await waitUntil { model.pendingChange == nil }
        #expect(model.status.isVPNConnected == !interrupted)
        #expect(
            model.connectionMessage
                == (interrupted ? .text("The connection ended unexpectedly.") : nil))
        #expect(daemon.commands == ["connect"])
    }

    @Test(arguments: [true, false])
    func repeatedInterruptionBelongsToThePreviousSession(saving: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon,
            snapshot:
                #""stage":"disconnected","last_error":{"code":"core_exited_early","message":"exited","detail":{"reason":"connection_interrupted"}}"#,
            holdAcknowledgement: true)
        if !saving {
            daemon.dropNextHello = true
            model.toggleConnection()
            try await waitUntil { model.pendingChange == nil }
            #expect(daemon.commands.isEmpty)
            #expect(model.connectionMessage == .unconfirmed(.connect("oslo")))
            return
        }
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["patch_settings"] }
        let count = daemon.statusReads
        model.panelClosed()
        model.panelOpened()
        try await waitUntil { daemon.statusReads > count }
        // The next event is delivered after the repeated snapshot on the new socket.
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.status.snapshot?.lastError == nil }
        #expect(model.pendingChange == .save("warsaw"))
        daemon.acknowledge()
        try await waitUntil { model.pendingChange == nil }
        #expect(model.catalog.list?.savedNodeID == "warsaw")
        #expect(model.connectionMessage == nil)
    }

    private func openPanel(
        _ daemon: TestDaemon, snapshot: String = #""stage":"disconnected""#,
        helper: TestService? = nil, timeout: Duration = .seconds(30),
        holdAcknowledgement: Bool = false
    ) async throws -> ConnectionModel {
        try await daemon.start(snapshot: snapshot, holdAcknowledgement: holdAcknowledgement)
        let model = ConnectionModel(
            client: daemon.client, agent: TestService(.enabled),
            helper: helper, confirmationTimeout: timeout)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list?.savedNodeID == "oslo" }
        return model
    }

    @Test func unrelatedNoticeCannotCancelApproval() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, helper: TestService(.requiresApproval))
        model.toggleConnection()
        try await waitUntil { model.awaitingHelperApproval }
        // A subsequent snapshot is a barrier for delivery of the previous notice.
        daemon.emit(
            #"""
            {"event":"notice","notice":{"severity":"error",\#
            "code":"conflict","message":"other command"}}
            """#
        )
        daemon.emit(
            #"""
            {"event":"state","view":{"stage":"disconnected","node_id":"oslo",\#
            "last_error":{"code":"conflict","message":"other command"}}}
            """#
        )
        try await waitUntil { model.status.snapshot?.nodeID == "oslo" }
        #expect(daemon.commands.isEmpty)
        #expect(model.awaitingHelperApproval)
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","node_id":"warsaw","mode":"tun"}}"#)
        try await waitUntil { model.status.stage == .connecting }
        #expect(model.pendingChange == nil)
        #expect(daemon.commands.isEmpty)
    }

    @Test func delayedFailureNoticeCannotEndARetry() async throws {
        let daemon = TestDaemon()
        let failure = #""code":"core_exited_early","message":"previous startup failed""#
        let model = try await openPanel(
            daemon, snapshot: #""stage":"disconnected","last_error":{\#(failure)}"#,
            holdAcknowledgement: true)
        let reads = daemon.statusReads
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }

        // The previous attempt's notice arrives while the retry is waiting for its reply.
        daemon.emit(#"{"event":"notice","notice":{"severity":"error",\#(failure)}}"#)
        try await waitUntil { daemon.statusReads > reads }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.isVPNConnected }
        #expect(model.pendingChange == .connect("oslo"))
        #expect(model.powerAction == nil)
        daemon.acknowledge()
        try await waitUntil { model.powerAction == .disconnect }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["connect"])
    }

    @Test(arguments: [true, false])
    func slowSwitchFollowsTheOutcomeOfCleanup(cancelled: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#,
            timeout: .milliseconds(300))
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","node_id":"oslo","mode":"tun"}}"#)
        try await waitUntil { model.connectionMessage != nil }
        #expect(model.pendingChange == .switchTo("warsaw"))
        if cancelled {
            daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
            daemon.savedDestination("oslo")
            try await waitUntil { model.pendingChange == nil && model.powerAction != nil }
            #expect(model.connectionMessage == .unconfirmed(.switchTo("warsaw")))
            #expect(model.powerAction == .connect("oslo"))
        } else {
            daemon.emit(
                #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"warsaw"}}"#)
            try await waitUntil { model.status.stage == .connecting }
            #expect(model.connectionMessage == nil)
            #expect(model.canCancelConnection)
            daemon.setSnapshot(#""stage":"connected","mode":"tun","node_id":"warsaw""#)
            try await waitUntil { model.status.isVPNConnected && model.pendingChange == nil }
            #expect(model.connectionMessage == nil)
        }
        #expect(daemon.commands == ["switch_node"])
    }

    @Test func switchIgnoresADisconnectReceivedBeforeAcknowledgement() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#,
            holdAcknowledgement: true)
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#, completesChange: false)
        daemon.savedDestination("warsaw")
        try await waitUntil { model.status.stage == .disconnected }
        #expect(model.pendingChange == .switchTo("warsaw"))
        daemon.acknowledge()
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"warsaw"}}"#)
        try await waitUntil { model.status.stage == .connecting }
        #expect(model.canCancelConnection)
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"warsaw"}}"#)
        try await waitUntil { model.powerAction == .disconnect && model.status.isVPNConnected }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["switch_node"])
    }

    @Test func reopeningPanelRecoversAMissedStateWithoutReplayingACommand() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#)
        model.panelClosed()
        daemon.setSnapshot(#""stage":"disconnected""#)
        daemon.savedDestination("warsaw")
        model.panelOpened()
        try await waitUntil { model.powerAction == .connect("warsaw") }
        #expect(!model.status.isVPNConnected)
        #expect(daemon.commands.isEmpty)

        // The replacement subscription must continue delivering live events.
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"warsaw"}}"#)
        try await waitUntil { model.status.connectedVPNNodeID == "warsaw" }
    }

    @Test(arguments: [true, false])
    func timeoutRecoversAMissedDisconnect(sawTeardown: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#,
            timeout: .milliseconds(250))
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["disconnect"] }
        if sawTeardown {
            daemon.emit(
                #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#
            )
            try await waitUntil { model.status.stage == .disconnecting }
        }
        daemon.setSnapshot(#""stage":"disconnected""#)
        daemon.savedDestination("oslo")
        try await waitUntil { model.powerAction == .connect("oslo") }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["disconnect"])
    }

    @Test(arguments: [true, false])
    func slowStartupCanFinishOrBeCancelledOnce(cancel: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, timeout: .milliseconds(200))
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.stage == .connecting }
        #expect(model.powerAction == .disconnect)
        try await waitUntil { model.connectionMessage != nil }
        #expect(daemon.statusReads >= 2)
        #expect(model.pendingChange == .connect("oslo"))
        #expect(model.powerAction == .disconnect)
        if cancel {
            model.toggleConnection()
            model.toggleConnection()
            try await waitUntil { daemon.commands == ["connect", "disconnect"] }
            #expect(model.powerAction == nil)
            daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
            daemon.savedDestination("oslo")
            try await waitUntil { model.powerAction == .connect("oslo") }
        } else {
            daemon.emit(
                #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"oslo"}}"#)
            try await waitUntil { model.status.isVPNConnected && model.pendingChange == nil }
            #expect(daemon.commands == ["connect"])
        }
        #expect(model.connectionMessage == nil)
    }

    @Test(arguments: [true, false])
    func cancelSwitchDuringTeardownStopsTheReplacement(loseReply: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#,
            holdAcknowledgement: loseReply)
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        if loseReply { daemon.acknowledge() }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["switch_node", "disconnect"] }
        if loseReply {
            daemon.setSnapshot(#""stage":"disconnected""#)
            daemon.dropAcknowledgement()
        } else {
            // Only the event-first ordering avoids a status recheck. The reply
            // and the observation normally race over independent sockets.
            daemon.emit(
                #"{"event":"state","view":{"stage":"disconnected"}}"#, completesChange: false)
            try await waitUntil { model.status.stage == .disconnected }
            daemon.finishChange(
                #"{"status":"ok","response":{"result":"status","stage":"disconnected"}}"#)
        }
        daemon.savedDestination("warsaw")
        try await waitUntil { model.powerAction == .connect("warsaw") }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["switch_node", "disconnect"])
        #expect(daemon.statusReads == (loseReply ? 2 : 1))
    }

    @Test(arguments: [true, false])
    func failedCancelDuringSwitchKeepsTheUserInControl(retry: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#)
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.canCancelConnection }

        daemon.dropNextHello = true
        model.toggleConnection()
        #expect(model.powerAction == nil)
        try await waitUntil { model.connectionMessage != nil }
        #expect(daemon.commands == ["switch_node"])
        #expect(model.pendingChange == .switchTo("warsaw"))
        #expect(model.canCancelConnection)
        let warning = try #require(model.connectionMessage)
        #expect(warning.text.contains("cancel"))

        if retry {
            model.toggleConnection()
            try await waitUntil { daemon.commands == ["switch_node", "disconnect"] }
            daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
            daemon.savedDestination("warsaw")
            try await waitUntil { model.powerAction == .connect("warsaw") }
            #expect(model.connectionMessage == nil)
        } else {
            daemon.emit(
                #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"warsaw"}}"#)
            try await waitUntil { model.canCancelConnection }
            #expect(model.connectionMessage == warning)
            daemon.emit(
                #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"warsaw"}}"#)
            try await waitUntil { model.powerAction == .disconnect && model.status.isVPNConnected }
            #expect(model.connectionMessage != nil)
            #expect(daemon.commands == ["switch_node"])
        }
    }

    @Test(arguments: [true, false])
    func switchSurvivesSocketLossDuringTeardown(loseReply: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","mode":"tun","node_id":"oslo""#,
            timeout: .milliseconds(350), holdAcknowledgement: loseReply)
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands == ["switch_node"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.canCancelConnection }
        if loseReply {
            daemon.dropAcknowledgement()
        } else {
            daemon.dropObservation()
            daemon.savedDestination("warsaw")
        }
        try await waitUntil { daemon.statusReads >= 2 && model.status.stage == .disconnecting }
        #expect(model.pendingChange == .switchTo("warsaw"))
        #expect(model.canCancelConnection)
        daemon.setSnapshot(#""stage":"connected","mode":"tun","node_id":"warsaw""#)
        try await waitUntil { model.status.connectedVPNNodeID == "warsaw" }
        #expect(model.pendingChange == nil)
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["switch_node"])
    }

    @Test func errorNoticeRecoversMissedFailureAfterSlowStartup() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, timeout: .milliseconds(300))
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.connectionMessage?.text.contains("cancel") == true }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        #expect(model.canCancelConnection == false)
        #expect(model.connectionMessage?.text.contains("cancel") != true)

        let failure = #""code":"not_found","message":"missing node""#
        daemon.setSnapshot(#""stage":"disconnected","last_error":{\#(failure)}"#)
        daemon.savedDestination("oslo")
        daemon.emit(#"{"event":"notice","notice":{"severity":"error",\#(failure)}}"#)
        try await waitUntil { model.powerAction == .connect("oslo") }
        #expect(model.status.snapshot?.lastError?.code == .notFound)
        #expect(
            model.connectionMessage == .text("That destination is unavailable. Choose another."))
        #expect(daemon.commands == ["connect"])
    }

    @Test func cancellationSupersedesALateConnectAcknowledgement() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#, holdAcknowledgement: true)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("oslo")
        try await waitUntil { model.powerAction == .connect("oslo") }
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.canCancelConnection }
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect", "disconnect"] }
        daemon.acknowledge()
        daemon.acknowledge()
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        #expect(model.pendingChange == .disconnect)
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        daemon.savedDestination("oslo")
        try await waitUntil { model.powerAction == .connect("oslo") }
        #expect(model.connectionMessage == nil)
    }

    @Test(arguments: [true, false])
    func lostCancelReplyDuringStartupFollowsActualTeardown(stateFirst: Bool) async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, holdAcknowledgement: true)
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.acknowledge()
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.canCancelConnection }
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect", "disconnect"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        if stateFirst {
            daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
            try await waitUntil { model.status.stage == .disconnected }
        }
        daemon.dropAcknowledgement()
        try await waitUntil { daemon.statusReads >= 2 }
        if !stateFirst {
            daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        }
        daemon.savedDestination("oslo")
        try await waitUntil { model.powerAction == .connect("oslo") }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["connect", "disconnect"])
    }

    @Test func observationReconnectsDoNotExtendTheCommandDeadline() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, timeout: .milliseconds(650))
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"oslo"}}"#)
        try await waitUntil { model.canCancelConnection }

        // Another client cancelled startup. Only snapshots reveal the missed disconnect.
        daemon.setSnapshot(#""stage":"disconnected""#)
        for _ in 0..<5 {
            let reads = daemon.statusReads
            daemon.dropObservation()
            daemon.savedDestination("oslo")
            try await waitUntil {
                daemon.statusReads > reads && model.status.stage == .disconnected
            }
            if model.pendingChange == nil { break }
        }
        #expect(model.pendingChange == nil)
        #expect(model.connectionMessage == .unconfirmed(.connect("oslo")))
        #expect(daemon.commands == ["connect"])
    }

    @Test func slowStartupRechecksUntilItFindsTheMissedCompletion() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon, timeout: .milliseconds(200))
        model.toggleConnection()
        try await waitUntil { daemon.commands == ["connect"] }
        daemon.setSnapshot(#""stage":"connecting","mode":"tun","node_id":"oslo""#)
        try await waitUntil { model.canCancelConnection && model.connectionMessage != nil }
        daemon.setSnapshot(#""stage":"connected","mode":"tun","node_id":"oslo""#)
        try await waitUntil { model.status.isVPNConnected && model.pendingChange == nil }
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands == ["connect"])
    }

    @Test func cancellingHelperApprovalLeavesTheDestinationReady() async throws {
        let daemon = TestDaemon()
        let helper = TestService(.requiresApproval)
        let model = try await openPanel(daemon, helper: helper)
        model.toggleConnection()
        try await waitUntil { model.awaitingHelperApproval }
        model.cancelHelperApproval()
        await helper.approve()
        await model.services.refreshHelperStatus()
        #expect(model.powerAction == .connect("oslo"))
        #expect(model.connectionMessage == nil)
        #expect(daemon.commands.isEmpty)
    }

    @Test func interruptedSessionKeepsItsDestinationForReconnect() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"connected","node_id":"warsaw","mode":"tun""#)
        let model = ConnectionModel(client: daemon.client)
        model.panelOpened()
        daemon.savedDestination("warsaw")
        try await waitUntil {
            model.status.isVPNConnected && model.catalog.list?.savedNodeID == "warsaw"
        }

        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"warsaw"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        #expect(model.connectionMessage == nil)
        #expect(model.powerAction == nil)

        let interrupted =
            #"""
            {"code":"core_exited_early","message":"process exited",\#
            "detail":{"reason":"connection_interrupted"}}
            """#
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnected","last_error":\#(interrupted)}}"#)
        daemon.savedDestination("warsaw")
        try await waitUntil { model.powerAction == .connect("warsaw") }
        #expect(model.statusTitle == "Disconnected")
        #expect(model.connectionMessage == .text("The connection ended unexpectedly."))

        // The same daemon error code also covers processes that never reached Connected.
        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"warsaw"}}"#)
        daemon.emit(
            #"""
            {"event":"state","view":{"stage":"disconnected",\#
            "last_error":{"code":"core_exited_early","message":"process exited"}}}
            """#
        )
        try await waitUntil {
            model.connectionMessage == .text("Try connecting again or choose another destination.")
        }
    }

    @Test(arguments: [AgentState.enabled, .requiresApproval, .failed, nil])
    func reportedHelperFailureUsesRegistrationStatus(state: AgentState?) async throws {
        let daemon = TestDaemon()
        let snapshot =
            #"""
            "stage":"disconnected","datapath":{},"last_error":{"code":"helper_unavailable",\#
            "message":"connect /var/run/teleport-helper.sock: Connection refused (os error 61)"}
            """#
        try await daemon.start(snapshot: snapshot)
        let model = ConnectionModel(
            client: daemon.client, agent: TestService(.enabled),
            helper: TestService(state))
        await model.services.refreshHelperStatus()
        try await waitUntil { model.status.stage == .disconnected }
        let message = try #require(model.connectionMessage)
        switch state {
        case .enabled:
            #expect(message == .helperUnavailable)
            #expect(
                message.text == "Teleport couldn’t use its network helper. Try connecting again.")
        case .requiresApproval:
            #expect(message == .backgroundApproval)
            #expect(message.text.contains("General › Login Items & Extensions"))
            #expect(message.text.contains("turn on Teleport under Background App Activity"))
        case .failed:
            #expect(message == .retryHelperSetup)
        case nil:
            #expect(message == .setUpHelper)
        }
        guard state == .enabled else { return }
        // A permission error from a peer check can occur for an approved helper.
        daemon.emit(
            #"""
            {"event":"state","view":{"stage":"disconnected",\#
            "last_error":{"code":"permission_denied","message":"peer signature rejected"}}}
            """#
        )
        try await waitUntil { model.status.snapshot?.lastError?.code == .permissionDenied }
        #expect(model.connectionMessage == message)
    }

    @Test func xrayRepairGuidanceDependsOnTheDaemonAndFailureReason() throws {
        let json = #"""
            {"code":"datapath_unavailable","message":"failed","detail":{"reason":"xray_unavailable"}}
            """#
        let failure = try JSONDecoder().decode(DaemonFailure.self, from: Data(json.utf8))
        #expect(
            ConnectionMessage.failure(for: .connect("oslo"), failure, managedHelper: true)
                == .text(
                    "Teleport couldn’t run its copy of Xray. Reinstall Teleport and try again."))
        #expect(
            ConnectionMessage.failure(for: nil, failure, managedHelper: false)
                == .text("The daemon couldn’t run Xray. Check its Xray installation and path."))
        #expect(
            ConnectionMessage.failure(for: .disconnect, failure, managedHelper: true)
                == .unconfirmed(.disconnect))

        let dns =
            #"{"code":"datapath_unavailable","message":"Could not resolve any proxy endpoint"}"#
        let network = try JSONDecoder().decode(DaemonFailure.self, from: Data(dns.utf8))
        #expect(
            ConnectionMessage.failure(for: .connect("oslo"), network, managedHelper: true)
                == .text("Couldn’t connect. Try again or choose another destination."))
    }

    @Test func missingRouteDuringRecoveryDoesNotBlameTheDestination() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"reconnecting","mode":"tun","node_id":"oslo""#)
        let model = ConnectionModel(client: daemon.client)
        try await waitUntil { model.status.stage == .reconnecting }
        daemon.emit(
            #"""
            {"event":"state","view":{"stage":"disconnected","last_error":{"code":"not_found",\#
            "message":"Missing default route","detail":{"reason":"route_unavailable"}}}}
            """#
        )
        try await waitUntil { model.status.stage == .disconnected }
        #expect(
            model.connectionMessage
                == .text(
                    "Teleport couldn’t find a network route. Check your connection and try again."))
    }

    @Test func routeConflictGuidanceCoversExistingAndUpdatedHelpers() async throws {
        let daemon = TestDaemon()
        let snapshot =
            #"""
            "stage":"disconnected","last_error":{"code":"conflict",\#
            "message":"A different route already exists for 0.0.0.0/1"}
            """#
        try await daemon.start(snapshot: snapshot)
        let model = ConnectionModel(client: daemon.client)
        let guidance =
            """
            A network route Teleport needs is already in use. \
            If another VPN is connected, disconnect it and try again.
            """
        try await waitUntil { model.status.stage == .disconnected }
        #expect(model.connectionMessage == .text(guidance))

        model.dismissMessage()
        let structured =
            #"{"code":"conflict","message":"changed wording","detail":{"reason":"route_conflict"}}"#
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnected","last_error":\#(structured)}}"#)
        try await waitUntil { model.connectionMessage == .text(guidance) }
        daemon.emit(
            #"""
            {"event":"state","view":{"stage":"disconnected",\#
            "last_error":{"code":"conflict","message":"Switch already in progress"}}}
            """#
        )
        try await waitUntil {
            model.connectionMessage == .text("Try connecting again or choose another destination.")
        }
    }

    @Test func proxySessionEndsPendingSwitchAndCanStillDisconnect() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","node_id":"oslo","mode":"tun""#)
        #expect(model.statusTitle == "Connected")
        #expect(model.status.isVPNConnected)
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands.count == 1 }
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","node_id":"warsaw","mode":"proxy"}}"#)
        try await waitUntil { model.pendingChange == nil }
        #expect(
            model.connectionMessage
                == .text("Disconnect this session and reconnect to start the VPN."))
        #expect(!model.status.isVPNConnected)
        #expect(model.statusTitle == "Proxy only")
        #expect(!ConnectionChange.connect("warsaw").isConfirmed(by: model.status))
        #expect(!ConnectionChange.switchTo("warsaw").isConfirmed(by: model.status))
        model.chooseDestination("oslo")
        #expect(model.pendingChange == nil)

        #expect(model.powerAction == .disconnect)
        model.toggleConnection()
        try await waitUntil { daemon.commands.count == 2 }
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.pendingChange == nil && model.statusTitle == "Disconnected" }
    }

    @Test func mismatchSnapshotAfterNoticeShowsRestartInstructionsInTheMenu() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(
            daemon, snapshot: #""stage":"connected","node_id":"oslo","mode":"tun""#,
            helper: TestService(.enabled))
        model.chooseDestination("warsaw")
        try await waitUntil { daemon.commands.count == 1 }
        // The daemon has already published its failure when it broadcasts the notice.
        daemon.setSnapshot(
            #"""
            "stage":"disconnected","last_error":{"code":"helper_unavailable",\#
            "message":"helper service error"}
            """#)
        daemon.emit(
            #"""
            {"event":"notice","notice":{"severity":"error",\#
            "code":"helper_unavailable","message":"helper service error"}}
            """#
        )
        try await waitUntil { model.status.stage == .disconnected }
        #expect(model.pendingChange == .switchTo("warsaw"))
        daemon.finishChange(
            #"{"status":"error","error":{"code":"helper_unavailable","message":"helper service error"}}"#
        )
        try await waitUntil { model.pendingChange == nil }
        #expect(model.connectionMessage == .helperUnavailable)

        let mismatch =
            #"""
            {"code":"helper_unavailable","message":"helper service error",\#
            "detail":{"reason":"helper_version_mismatch"}}
            """#
        daemon.emit(#"{"event":"state","view":{"stage":"disconnected","last_error":\#(mismatch)}}"#)
        try await waitUntil { model.connectionMessage == .updateHelper }
        #expect(model.connectionMessage?.text.contains("Restart your Mac") == true)
        daemon.dropObservation()
        try await waitUntil { model.canRecoverAgent }
        #expect(model.connectionMessage == .updateHelper)
        model.dismissMessage()
        #expect(model.connectionMessage == nil)
    }

    @Test(arguments: [true, false])
    func technicalCommandErrorsStayOutOfTheMenu(rejected: Bool) async throws {
        let daemon = TestDaemon()
        let snapshot =
            #""stage":"connected","node_id":"warsaw","mode":"tun","datapath":{"pid":1032}"#
        try await daemon.start(snapshot: snapshot, reject: rejected)
        let model = ConnectionModel(client: daemon.client, confirmationTimeout: .milliseconds(250))
        try await waitUntil { model.status.stage == .connected }
        model.toggleConnection()
        try await waitUntil { daemon.commands.count == 1 }
        if !rejected {
            daemon.emit(
                #"""
                {"event":"notice","notice":{"severity":"error","code":"internal",\#
                "message":"session_gate closed during teardown","at_ms":1000}}
                """#
            )
        }
        try await waitUntil { model.pendingChange == nil }
        #expect(model.connectionMessage == .text("Your connection may still be on."))
    }

    @Test func menuCanApproveHelperBeforeDaemonSocketExists() async throws {
        let daemon = TestDaemon()
        let helper = TestService(nil)
        let model = ConnectionModel(
            client: daemon.client, agent: TestService(.enabled), helper: helper)
        try await waitUntil { model.status == .unavailable }
        await model.services.refreshHelperStatus()
        #expect(model.services.helperState == nil)
        #expect(model.connectionMessage == .setUpHelper)
        #expect(await helper.checks.isEmpty)

        model.services.setUpHelper()
        model.services.setUpHelper()
        try await waitUntil {
            await helper.checks.contains(true) && model.services.helperState == .requiresApproval
        }
        #expect(model.connectionMessage == .backgroundApproval)
        await helper.approve()
        await model.services.refreshHelperStatus()
        try await waitUntil { model.services.helperState == .enabled }
        #expect(model.connectionMessage == nil)
        #expect(await helper.checks.filter { $0 }.count == 1)
        #expect(model.pendingChange == nil)
    }

    @Test func portalChangeDuringSelectionReloadsAfterAcknowledgement() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon)
        model.chooseDestination("warsaw")
        #expect(model.pendingChange == .save("warsaw"))
        model.portalsChanged()
        daemon.savedDestination("removed")
        try await waitUntil { model.catalog.list?.savedNodeID == "removed" }
        #expect(model.powerAction == nil)
    }

    @Test func pickerKeepsNamesWhileRefreshingAndUsesTheNewSettingsReply() async throws {
        let daemon = TestDaemon()
        let model = try await openPanel(daemon)
        model.chooseDestination("warsaw")
        try await waitUntil {
            model.pendingChange == nil && model.catalog.list?.savedNodeID == "warsaw"
        }
        // patch_settings already confirmed this choice. No second read is needed.
        #expect(model.powerAction == .connect("warsaw"))
        #expect(model.catalog.list?.nodes.map(\.name) == ["Oslo", "Warsaw"])

        daemon.emit(
            #"{"event":"state","view":{"stage":"connecting","mode":"tun","node_id":"warsaw"}}"#)
        daemon.emit(
            #"{"event":"state","view":{"stage":"connected","mode":"tun","node_id":"warsaw"}}"#)
        daemon.emit(
            #"{"event":"state","view":{"stage":"disconnecting","mode":"tun","node_id":"warsaw"}}"#)
        try await waitUntil { model.status.stage == .disconnecting }
        model.panelClosed()
        model.panelOpened()
        #expect(model.catalog.list?.selectedID(for: model.status) == "warsaw")
        daemon.savedDestination("oslo")
        try await waitUntil { model.catalog.list?.savedNodeID == "oslo" }
        #expect(model.catalog.list?.selectedID(for: model.status) == "warsaw")

        daemon.emit(#"{"event":"state","view":{"stage":"disconnected"}}"#)
        try await waitUntil { model.status.stage == .disconnected }
        #expect(model.catalog.list?.selectedID(for: model.status) == "oslo")
        #expect(model.powerAction == nil)
        daemon.replyToSettings(
            #"{"status":"error","error":{"code":"io","message":"Could not read settings"}}"#)
        let cached = model.catalog.list
        try await waitUntil { model.catalog == .failed(cached) }
        #expect(model.catalog.list?.selectedID(for: model.status) == "oslo")
        #expect(model.powerAction == nil)
    }
}

private actor TestService: UserAgent {
    private var state: AgentState?
    private(set) var checks: [Bool] = []
    private(set) var restarts = 0

    init(_ state: AgentState?) { self.state = state }
    func approve() { state = .enabled }
    func inspect() -> AgentState? { state }
    func check(retry: Bool) -> AgentState {
        checks.append(retry)
        let result = state ?? .requiresApproval
        state = result
        return result
    }
    func reregister() -> AgentState {
        restarts += 1
        return .enabled
    }
}
