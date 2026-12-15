import CoreImage.CIFilterBuiltins
import DaemonClient
import SwiftUI

struct SharePopover: View {
    let store: PortalStore
    let target: PortalTarget
    let name: String
    @Environment(\.displayScale) private var displayScale
    @State private var content: Content = .loading
    @State private var copyFailed = false

    private enum Content {
        case loading
        case ready(link: String, code: CGImage?)
        case failed
    }

    var body: some View {
        VStack(spacing: 12) {
            Text(verbatim: name)
                .font(.title2.weight(.semibold))
                .lineLimit(1).truncationMode(.middle)
            switch content {
            case .loading:
                ProgressView().controlSize(.small)
                    .task {
                        do {
                            let link = try await store.shareLink(target)
                            guard !Task.isCancelled else { return }
                            content = .ready(link: link, code: Self.qrCode(for: link))
                        } catch {
                            if !Task.isCancelled { content = .failed }
                        }
                    }
            case .failed:
                Text("Couldn’t share this item.").foregroundStyle(.secondary)
                Button("Try Again") { content = .loading }
            case .ready(let link, let code):
                if let code {
                    // Fractional scaling below two pixels per module can make dense codes unreadable.
                    let width = CGFloat(code.width) / displayScale
                    let side = width * 2 > 188 ? width : 188
                    let label = target.kind == .portal ? "Portal QR code" : "Subscription QR code"
                    Image(code, scale: 1, label: Text(label))
                        .resizable().interpolation(.none)
                        .frame(width: side, height: side)
                        .frame(width: 188, height: 188)
                        .padding(16)
                        .background(.white, in: .rect(cornerRadius: 12))
                } else {
                    Text("This link is too long for a QR code. You can still copy it.")
                }
                PortalActionButton(title: "Copy Link", icon: "doc.on.doc", successTitle: "Copied") {
                    copyFailed = !Self.copy(link, to: .general)
                    return !copyFailed
                }
                .frame(height: 26)
                if copyFailed {
                    Text("Couldn’t copy the link. Try again.").font(.callout)
                }
            }
        }
        .multilineTextAlignment(.center)
        .portalPopoverLayout(contentWidth: 220)
    }

    static func copy(_ link: String, to pasteboard: NSPasteboard) -> Bool {
        // Let clipboard managers that recognize this marker skip saving credentials.
        let item = NSPasteboardItem()
        guard item.setString(link, forType: .string),
            item.setData(Data(), forType: .init("org.nspasteboard.ConcealedType"))
        else { return false }
        pasteboard.clearContents()
        return pasteboard.writeObjects([item])
    }

    static func qrCode(for link: String) -> CGImage? {
        // A version 40 QR code at correction level L holds at most 2,953 bytes.
        guard link.utf8.count <= 2953 else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(link.utf8)
        filter.correctionLevel = "L"
        guard let image = filter.outputImage else { return nil }
        return CIContext().createCGImage(image, from: image.extent)
    }
}
