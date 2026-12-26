import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct AppUpdatesTests {
    @Test func standaloneBuildDoesNotStartTheUpdater() {
        let updates = AppUpdates()
        updates.start(model: ConnectionModel(client: nil))
        #expect(!updates.available)
        #expect(!updates.automatic)
        #expect(!updates.failedToStart)
        #expect(!updates.approvedRelaunch)
    }

    #if TP_ENABLE_SPARKLE
        @Test func sparkleCanDispatchItsOptionalDelegateCallbacks() {
            for name in [
                "updater:shouldProceedWithUpdate:updateCheck:error:",
                "updater:didFinishUpdateCycleForUpdateCheck:error:",
            ] {
                #expect(UpdateDriver.instancesRespond(to: NSSelectorFromString(name)))
            }
        }

        @Test func onlySignedFullDiskImagesAreEligible() {
            func accepts(
                _ file: String = "https://example.invalid/Teleport.dmg", application: Bool = true,
                signed: Bool = true, delta: Bool = false, information: Bool = false
            ) -> Bool {
                UpdateDriver.accepts(
                    file: URL(string: file), application: application, signed: signed, delta: delta,
                    informationOnly: information)
            }
            #expect(accepts())
            #expect(!accepts(signed: false))
            #expect(!accepts(application: false))
            #expect(!accepts(delta: true))
            #expect(!accepts(information: true))
            #expect(!accepts("https://example.invalid/Teleport.zip"))
            #expect(!accepts("http://example.invalid/Teleport.dmg"))
            #expect(!accepts("file:///tmp/Teleport.dmg"))
        }
    #endif
}
