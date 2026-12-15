import CoreImage.CIFilterBuiltins
import DaemonClient
import SwiftUI

struct SharePopover: View {
    let store: PortalStore
    let target: PortalTarget
    let name: String
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.displayScale) private var displayScale
    @State private var link: String?
    @State private var code: CGImage?
    @State private var failed = false
    @State private var copied: Bool?
    @State private var copyCount = 0

    var body: some View {
        VStack(spacing: 12) {
            Text(verbatim: name)
                .font(.title2.weight(.semibold))
                .lineLimit(1).truncationMode(.middle)
            if let link {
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
                if link.hasPrefix("teleport://") {
                    Text("Import this link in Teleport.").font(.callout)
                }
                Button {
                    copied = Self.copy(link, to: .general)
                    copyCount += 1
                } label: {
                    Label {
                        Text(copied == true ? "Copied" : "Copy Link")
                            .contentTransition(.opacity)
                    } icon: {
                        Image(systemName: copied == true ? "checkmark" : "doc.on.doc")
                            .contentTransition(reduceMotion ? .identity : .symbolEffect(.replace))
                    }
                }
                .labelStyle(.titleAndIcon)
                .frame(height: 26)
                .buttonStyle(.glass).buttonBorderShape(.capsule)
                .animation(reduceMotion ? nil : .smooth(duration: 0.22), value: copied == true)
                .task(id: copyCount) {
                    guard copied == true else { return }
                    try? await Task.sleep(for: .seconds(2))
                    if !Task.isCancelled { copied = nil }
                }
                if copied == false {
                    Text("Couldn’t copy the link. Try again.").font(.callout)
                }
            } else if failed {
                Text("Couldn’t share this item.").foregroundStyle(.secondary)
                Button("Try Again") { failed = false }
            } else {
                ProgressView().controlSize(.small)
                    .task {
                        do {
                            let value = try await store.shareLink(target)
                            guard !Task.isCancelled else { return }
                            code = Self.qrCode(for: value)
                            link = value
                        } catch {
                            if !Task.isCancelled { failed = true }
                        }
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
