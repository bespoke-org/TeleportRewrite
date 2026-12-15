import AppKit
import CoreImage
import Testing

@testable import TeleportMenuBar

@MainActor
struct SharePopoverTests {
    @Test(arguments: [
        "https://northwind.example/sub?token=demo%2B123&v=1",
        "vless://test@oslo.example:443?security=tls&type=ws#Oslo",
    ])
    func qrAndClipboardCarryTheSameLink(_ link: String) throws {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        board.setString("Before", forType: .string)
        let code = try #require(SharePopover.qrCode(for: link))
        let image = CIImage(cgImage: code).transformed(by: .init(scaleX: 8, y: 8))
        let detector = try #require(CIDetector(ofType: CIDetectorTypeQRCode, context: nil))
        let qr = try #require(detector.features(in: image).first as? CIQRCodeFeature)
        #expect(qr.messageString == link)
        #expect(board.string(forType: .string) == "Before")
        #expect(SharePopover.copy(link, to: board))
        #expect(board.string(forType: .string) == link)
        #expect(board.types?.contains(.init("org.nspasteboard.ConcealedType")) == true)
    }

    @Test func oversizedLinkCanStillBeCopied() {
        let link = "https://northwind.example/" + String(repeating: "a", count: 3000)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        #expect(SharePopover.qrCode(for: link) == nil)
        #expect(SharePopover.copy(link, to: board))
        #expect(board.string(forType: .string) == link)
    }
}
