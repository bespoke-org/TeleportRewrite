import Foundation
import Testing

@testable import TeleportMenuBar

#if TP_ENABLE_SPARKLE
    import Sparkle
#endif

@MainActor
struct AppUpdatesTests {
    @Test func standaloneBuildDoesNotStartTheUpdater() {
        let updates = AppUpdates()
        updates.start(model: ConnectionModel(client: nil))
        #expect(updates.availability == .manual)
        #expect(!updates.automatic)
        #expect(updates.shouldTerminate() == .terminateNow)
    }

    #if TP_ENABLE_SPARKLE
        @Test func updaterAndDriverShareTheHostBundle() {
            #expect(Bundle(for: SPUUpdater.self) == Bundle(for: UpdateDriver.self))
        }

        @Test func sparkleCanDispatchItsOptionalDelegateCallbacks() {
            for name in [
                "updater:shouldProceedWithUpdate:updateCheck:error:",
                "updater:didFinishUpdateCycleForUpdateCheck:error:",
            ] {
                #expect(UpdateDriver.instancesRespond(to: NSSelectorFromString(name)))
            }
        }

        @Test func aFinishedUpdateCycleDoesNotGuaranteeInstallerExit() {
            typealias Phase = UpdateDriver.Phase
            func failure(_ code: SUError) -> NSError {
                NSError(domain: SUSparkleErrorDomain, code: Int(code.rawValue))
            }
            #expect(Phase.downloading.canRestore(after: nil))
            #expect(Phase.downloading.canRestore(after: failure(.downloadError)))
            #expect(Phase.installer.canRestore(after: failure(.installationCanceledError)))
            #expect(Phase.installer.canRestore(after: failure(.unarchivingError)))
            #expect(!Phase.installer.canRestore(after: nil))
            #expect(!Phase.installer.canRestore(after: failure(.installationError)))
            #expect(!Phase.relaunch.canRestore(after: nil))
        }

        @Test func onlyConfirmedArchiveRejectionAllowsRollbackAfterInstallerHandoff() {
            func wrap(_ cause: NSError) -> NSError {
                NSError(
                    domain: SUSparkleErrorDomain, code: Int(SUError.installationError.rawValue),
                    userInfo: [NSUnderlyingErrorKey: cause])
            }
            let rejected = NSError(
                domain: SUSparkleErrorDomain, code: Int(SUError.validationError.rawValue))
            let foreign = NSError(domain: NSCocoaErrorDomain, code: rejected.code)
            let phase = UpdateDriver.Phase.installer
            #expect(phase.canRestore(after: wrap(wrap(rejected))))
            #expect(!phase.canRestore(after: wrap(wrap(foreign))))
            #expect(
                !phase.canRestore(
                    after: wrap(NSError(domain: NSURLErrorDomain, code: NSURLErrorTimedOut))))
            #expect(!UpdateDriver.Phase.relaunch.canRestore(after: wrap(wrap(rejected))))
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
