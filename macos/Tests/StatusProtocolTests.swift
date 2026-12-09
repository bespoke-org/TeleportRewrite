import Foundation
import Testing
@testable import DaemonClient

struct StatusProtocolTests {
    @Test func requestLengthAndOperations() throws {
        for (request, op) in [(StatusRequest.hello, "hello"), (.subscribe, "subscribe"), (.status, "status"), (.listNodes, "list_nodes")] {
            let frame = try request.frame(clientVersion: "1.2.7")
            #expect(try StatusProtocol.payloadLength(frame.prefix(4)) == frame.count - 4)
            let json = try #require(JSONSerialization.jsonObject(with: frame.dropFirst(4)) as? [String: Any])
            let body = try #require(json["request"] as? [String: Any])
            #expect(json["id"] as? UInt64 == request.rawValue)
            #expect(body["op"] as? String == op)
            if request == .hello {
                #expect(body["protocol_version"] as? Int == 1)
                #expect(body["client_version"] as? String == "1.2.7")
            } else if request == .subscribe {
                #expect(body["topics"] as? [String] == ["state"])
            }
        }
    }

    @Test func boundedLength() throws {
        #expect(try StatusProtocol.payloadLength(Data([0, 16, 0, 0])) == 1_048_576)
        for prefix: [UInt8] in [[0, 0], [0, 0, 0, 0], [0, 16, 0, 1], [255, 255, 255, 255]] {
            #expect(throws: StatusProtocolError.self) { try StatusProtocol.payloadLength(Data(prefix)) }
        }
    }

    @Test(arguments: ["disconnected", "connecting", "connected", "disconnecting"])
    func stateEvents(stage: String) throws {
        let json = #"{"kind":"event","seq":7,"event":{"event":"state","view":{"stage":"\#(stage)","node_id":"node-a","last_error":{"message":"reported failure"}}}}"#
        let frame = try JSONDecoder().decode(IncomingFrame.self, from: Data(json.utf8))
        let snapshot = try #require(try frame.stateEvent())
        #expect(snapshot.stage.rawValue == stage)
        #expect(snapshot.lastError == "reported failure")
        #expect(DaemonStatus.reported(snapshot).isConnected == (stage == "connected"))
        #expect(DaemonStatus.reported(snapshot).connectedNodeID == (stage == "connected" ? "node-a" : nil))
    }

    @Test func connectedWithoutNodeID() throws {
        let view = try JSONDecoder().decode(ConnectionSnapshot.self, from: Data(#"{"stage":"connected"}"#.utf8))
        #expect(DaemonStatus.reported(view).isConnected)
        #expect(DaemonStatus.reported(view).connectedNodeID == nil)
    }

    @Test func invalidHandshake() throws {
        for body in [#"{"result":"hello","protocol_version":2}"#, #"{"result":"subscribed","topics":["log"]}"#] {
            let frame = #"{"kind":"response","id":1,"outcome":{"status":"ok","response":\#(body)}}"#
            #expect(throws: StatusProtocolError.self) {
                try JSONDecoder().decode(IncomingFrame.self, from: Data(frame.utf8))
            }
        }
    }
}
