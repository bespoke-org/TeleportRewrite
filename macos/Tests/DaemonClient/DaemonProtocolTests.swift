import Foundation
import Testing

@testable import DaemonClient

struct DaemonProtocolTests {
    @Test func requestFramesMatchTheWireProtocol() throws {
        let source = RoutingSource(id: "a", fetchedAtMs: 1_700_000_000_123, policy: 2)
        let sourceJSON: [String: Any] = [
            "id": "a", "fetched_at_ms": 1_700_000_000_123, "policy": 2,
        ]
        let rule = LocalRule(kind: .subdomains, target: "example.test", route: .selectedProxy)
        let ruleJSON: [String: Any] = [
            "kind": "subdomains", "target": "example.test", "route": "selected_proxy",
        ]
        let requests: [(DaemonRequest, UInt64, [String: Any])] = [
            (.hello("test"), 1, ["op": "hello", "client_version": "test", "protocol_version": 19]),
            (.subscribe, 2, ["op": "subscribe", "topics": ["state", "notice"]]),
            (.probeNodes(["a", "b"]), 20, ["op": "probe_nodes", "node_ids": ["a", "b"]]),
            (.cachedProbes(["a"]), 17, ["op": "cached_probes", "node_ids": ["a"]]),
            (.status, 3, ["op": "status"]),
            (.listNodes(), 4, ["op": "list_nodes"]),
            (.listNodes(source: .manual), 4, ["op": "list_nodes", "source": ["kind": "manual"]]),
            (
                .listNodes(source: .subscription("sub-2")), 4,
                ["op": "list_nodes", "source": ["kind": "subscription", "id": "sub-2"]]
            ),
            (.killSwitch(true), 21, ["op": "patch_settings", "patch": ["kill_switch": true]]),
            (.getSettings, 5, ["op": "get_settings"]),
            (.listSubscriptions, 10, ["op": "list_subscriptions"]),
            (.portal(.importNode("link")), 11, ["op": "import_nodes", "payload": "link"]),
            (.importLegacyPortal("link"), 29, ["op": "import_legacy_portal", "payload": "link"]),
            (.portal(.addSubscription("url")), 12, ["op": "add_subscription", "url": "url"]),
            (
                .importSubscriptionIfMissing("url"), 28,
                ["op": "import_subscription_if_missing", "url": "url"]
            ),
            (
                .importLinkIfMissing("link", kind: .portal), 30,
                ["op": "import_link_if_missing", "kind": "portal", "link": "link"]
            ),
            (
                .importLinkIfMissing("url", kind: .subscription), 30,
                ["op": "import_link_if_missing", "kind": "subscription", "link": "url"]
            ),
            (
                .portal(.refreshSubscription("sub-1")), 13,
                ["op": "refresh_subscription", "id": "sub-1"]
            ),
            (.getRouting, 22, ["op": "get_routing"]),
            (.setRoutingSource(source), 23, ["op": "set_routing_source", "source": sourceJSON]),
            (.setRoutingSource(nil), 23, ["op": "set_routing_source", "source": NSNull()]),
            (
                .listProviderRules(source: source, offset: 27), 24,
                ["op": "list_provider_rules", "source": sourceJSON, "offset": 27]
            ),
            (.addLocalRule(rule), 25, ["op": "add_local_rule", "rule": ruleJSON]),
            (.removeLocalRules([rule]), 26, ["op": "remove_local_rules", "rules": [ruleJSON]]),
            (
                .checkDomain("example.test", mode: .proxy), 27,
                ["op": "check_domain", "mode": "proxy", "domain": "example.test"]
            ),
            (
                .checkDomain("example.test", mode: .tun), 27,
                ["op": "check_domain", "mode": "tun", "domain": "example.test"]
            ),
            (.portal(.deleteNode("a")), 14, ["op": "delete_node", "node_id": "a"]),
            (
                .portal(.deleteSubscription("sub-1")), 15,
                ["op": "delete_subscription", "id": "sub-1"]
            ),
            (.change(.save("b")), 6, ["op": "patch_settings", "patch": ["selected_node": "b"]]),
            (.change(.switchTo("b")), 7, ["op": "switch_node", "node_id": "b", "mode": "tun"]),
            (.change(.connect("a")), 8, ["op": "connect", "node_id": "a", "mode": "tun"]),
            (.change(.disconnect), 9, ["op": "disconnect"]),
        ]
        for (request, id, expected) in requests {
            let frame = try request.frame()
            #expect(try DaemonProtocol.payloadLength(frame.prefix(4)) == frame.count - 4)
            let json = try #require(
                JSONSerialization.jsonObject(with: frame.dropFirst(4)) as? NSDictionary)
            #expect(json == ["kind": "request", "id": id, "request": expected] as NSDictionary)
        }
    }

    @Test(arguments: [
        #"{"result":"routing","sources":[{"source":{"id":"a","policy":1},"selected":true}],"local_rules":[]}"#,
        #"{"result":"routing","sources":[],"local_rules":[{"kind":"contains","target":"test","route":"block"}]}"#,
        #"{"result":"provider_rules","rules":[{"kind":"exact","target":"test","route":"future"}],"total":1}"#,
        #"{"result":"domain_check","decision":{"origin":"provider","route":"direct"}}"#,
    ])
    func rejectsIncompleteOrUnrecognizedRoutingReplies(json: String) {
        #expect(throws: DecodingError.self) {
            try JSONDecoder().decode(IncomingFrame.Reply.self, from: Data(json.utf8))
        }
    }

    @Test func providerLinksStayWithTheirSubscriptionAndRejectUnsafeDestinations() throws {
        let data = Data(
            #"""
            [
              {"id":"a","url":"https://example.invalid/a","node_count":1,
               "support_url":"https://help.invalid/a","profile_web_page_url":"https://example.invalid/me?t=a%2Fb"},
              {"id":"b","url":"https://example.invalid/b","node_count":1,
               "support_url":"file:///tmp/help","profile_web_page_url":"http://example.invalid/b"},
              {"id":"c","url":"https://example.invalid/c","node_count":1,
               "support_url":"https://name:pass@example.invalid","profile_web_page_url":"https:///missing"},
              {"id":"local","url":"/tmp/local","node_count":1}
            ]
            """#.utf8)
        let sources = try JSONDecoder().decode([PortalSubscription].self, from: data)
        #expect(
            sources.map(\.supportURL?.absoluteString) == ["https://help.invalid/a", nil, nil, nil])
        #expect(
            sources.map(\.accountURL?.absoluteString) == [
                "https://example.invalid/me?t=a%2Fb", "http://example.invalid/b", nil, nil,
            ])
    }

    @Test func portalRepliesDistinguishImportsFromSubscriptions() throws {
        func decode(_ json: String) throws -> IncomingFrame.Reply {
            try JSONDecoder().decode(IncomingFrame.Reply.self, from: Data(json.utf8))
        }
        guard
            case .nodesImported(let ids, false) = try decode(
                #"{"result":"nodes_imported","ids":["b","a"]}"#),
            case .subscriptionAdded(let id, false) = try decode(
                #"{"result":"subscription_added","id":"sub-2"}"#)
        else {
            Issue.record("Expected distinct portal replies")
            return
        }
        #expect(ids == ["b", "a"])
        #expect(id == "sub-2")
        #expect(throws: DecodingError.self) { try decode(#"{"result":"nodes_imported"}"#) }
        #expect(throws: DecodingError.self) { try decode(#"{"result":"subscription_added"}"#) }
    }

    @Test func mutationErrorsPreserveDaemonMessage() throws {
        let json =
            #"""
            {"kind":"response","id":7,"outcome":{"status":"error",\#
            "error":{"code":"conflict","message":"Switch already in progress"}}}
            """#
        let frame = try JSONDecoder().decode(IncomingFrame.self, from: Data(json.utf8))
        do {
            _ = try frame.reply(to: .change(.switchTo("a")))
            Issue.record("A rejected switch must fail")
        } catch {
            #expect(error.localizedDescription == "Switch already in progress")
        }
    }

    @Test func boundedLength() throws {
        #expect(try DaemonProtocol.payloadLength(Data([0, 16, 0, 0])) == 1_048_576)
        for prefix: [UInt8] in [[0, 0], [0, 0, 0, 0], [0, 16, 0, 1], [255, 255, 255, 255]] {
            #expect(throws: DaemonProtocolError.self) {
                try DaemonProtocol.payloadLength(Data(prefix))
            }
        }
    }

    @Test(arguments: [
        "disconnected", "connecting", "connected", "disconnecting", "waiting_for_network",
        "reconnecting",
    ])
    func stateEvents(stage: String) throws {
        let json =
            #"""
            {"kind":"event","seq":7,"event":{"event":"state","view":{"stage":"\#(stage)",\#
            "node_id":"node-a","mode":"tun","last_error":{"message":"reported failure"}}}}
            """#
        let frame = try JSONDecoder().decode(IncomingFrame.self, from: Data(json.utf8))
        guard case .state(let snapshot) = try frame.subscriptionEvent() else {
            Issue.record("Expected a state event")
            return
        }
        #expect(snapshot.stage.rawValue == stage)
        #expect(snapshot.lastError?.message == "reported failure")
        #expect(DaemonStatus.reported(snapshot).isVPNConnected == (stage == "connected"))
        #expect(
            DaemonStatus.reported(snapshot).connectedVPNNodeID
                == (stage == "connected" ? "node-a" : nil))
    }

    @Test func recognizesStructuredAndLegacyHelperMismatch() throws {
        func isMismatch(_ body: String) throws -> Bool {
            try JSONDecoder().decode(DaemonFailure.self, from: Data(body.utf8))
                .isHelperVersionMismatch
        }
        #expect(
            try isMismatch(
                #"""
                {"code":"helper_unavailable","message":"updated wording",\#
                "detail":{"reason":"helper_version_mismatch"}}
                """#
            ))
        #expect(
            try isMismatch(
                #"""
                {"code":"helper_unavailable",\#
                "message":"Helper protocol version mismatch: helper=2, daemon=3"}
                """#
            ))
        #expect(
            try !isMismatch(
                #"""
                {"code":"helper_unavailable",\#
                "message":"Helper protocol version mismatch: helper=2, daemon=3 (example)"}
                """#
            ))
        #expect(
            try !isMismatch(
                #"""
                {"code":"permission_denied","message":"unrelated",\#
                "detail":{"reason":"helper_version_mismatch"}}
                """#
            ))
        #expect(
            try !isMismatch(
                #"""
                {"code":"helper_unavailable",\#
                "message":"socket refused","detail":"other diagnostic"}
                """#
            ))
    }

    @Test func connectedWithoutNodeID() throws {
        let view = try JSONDecoder().decode(
            ConnectionSnapshot.self, from: Data(#"{"stage":"connected","mode":"tun"}"#.utf8))
        #expect(DaemonStatus.reported(view).isVPNConnected)
        #expect(DaemonStatus.reported(view).connectedVPNNodeID == nil)
    }

    @Test(arguments: [
        #"{"kind":"request","id":1}"#,
        #"{"kind":"response","id":1,"outcome":{"status":"pending"}}"#,
    ])
    func rejectsUnknownIncomingFrameTags(json: String) {
        #expect(throws: DecodingError.self) {
            try JSONDecoder().decode(IncomingFrame.self, from: Data(json.utf8))
        }
    }

    @Test func unfamiliarModeAndErrorStillDeliverStatus() throws {
        let json =
            #"""
            {"stage":"connected","mode":"future",\#
            "last_error":{"code":"future_error","message":"details"}}
            """#
        let snapshot = try JSONDecoder().decode(ConnectionSnapshot.self, from: Data(json.utf8))
        #expect(snapshot.mode == .unknown)
        #expect(!snapshot.isVPNConnected)
        #expect(snapshot.lastError?.message == "details")
    }

    @Test func invalidHandshake() throws {
        for body in [
            #"{"result":"hello","protocol_version":18,"capabilities":[]}"#,
            #"{"result":"hello","protocol_version":20,"capabilities":[]}"#,
            #"{"result":"subscribed","topics":["log"]}"#,
        ] {
            let frame = #"{"kind":"response","id":1,"outcome":{"status":"ok","response":\#(body)}}"#
            #expect(throws: DaemonProtocolError.self) {
                try JSONDecoder().decode(IncomingFrame.self, from: Data(frame.utf8))
            }
        }
    }
}
