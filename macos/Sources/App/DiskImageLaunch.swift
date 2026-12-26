import AppKit
import Security

nonisolated struct DiskImageLaunch {
    let source: URL
    let applications: URL

    // Finder may translocate a downloaded app or mount the image outside /Volumes.
    static func requiresInstallation(
        at bundle: URL,
        isReadOnly: (URL) throws -> Bool? = {
            try $0.resourceValues(forKeys: [.volumeIsReadOnlyKey]).volumeIsReadOnly
        }
    ) -> Bool {
        bundle.pathExtension.lowercased() == "app" && (try? isReadOnly(bundle)) != false
    }

    private var destination: URL { applications.appending(path: "Teleport.app") }

    private var conflict: URL? {
        [destination, applications.appending(path: "TeleportRewrite.app")].first { url in
            // Include broken symlinks, which fileExists follows.
            (try? FileManager.default.attributesOfItem(atPath: url.path)) != nil
        }
    }

    @MainActor
    func prompt() async {
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        app.activate()
        let alert = NSAlert()
        if let conflict {
            alert.messageText = "Can’t move Teleport to Applications"
            alert.informativeText =
                "Teleport can’t run from a disk image. “\(conflict.lastPathComponent)” already exists in Applications and won’t be replaced."
            alert.addButton(withTitle: "Quit")
            alert.runModal()
            return
        }

        alert.messageText = "Move Teleport to Applications?"
        alert.informativeText =
            "Teleport can’t run from a disk image. Move it to Applications so it can manage its background services."
        alert.addButton(withTitle: "Move to Applications")
        alert.addButton(withTitle: "Quit").keyEquivalent = "\u{1b}"
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        do {
            try await install()
            NSWorkspace.shared.activateFileViewerSelecting([destination])
        } catch {
            let failure = NSAlert()
            failure.messageText = "Couldn’t install Teleport"
            if (error as? CocoaError)?.code == .fileReadCorruptFile {
                failure.informativeText =
                    "This copy failed verification. Download a new disk image and drag Teleport to Applications before opening it."
            } else {
                failure.informativeText = error.localizedDescription
            }
            failure.addButton(withTitle: "Quit")
            failure.runModal()
        }
    }

    @concurrent
    func install() async throws {
        guard conflict == nil else { throw CocoaError(.fileWriteFileExists) }
        let files = FileManager.default
        let staging = try files.url(
            for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: destination,
            create: true)
        defer { try? files.removeItem(at: staging) }
        let copy = staging.appending(path: "Teleport.app")
        try files.copyItem(at: source, to: copy)
        var code: SecStaticCode?
        let checks = SecCSFlags(rawValue: kSecCSCheckNestedCode | kSecCSStrictValidate)
        guard SecStaticCodeCreateWithPath(copy as CFURL, [], &code) == errSecSuccess,
            let code, SecStaticCodeCheckValidity(code, checks, nil) == errSecSuccess
        else { throw CocoaError(.fileReadCorruptFile) }

        // Publish only the verified bundle, never replacing a concurrent install.
        guard renamex_np(copy.path, destination.path, UInt32(RENAME_EXCL)) == 0 else {
            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
        }
    }
}
