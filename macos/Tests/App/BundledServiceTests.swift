import Darwin
import Foundation
import ServiceManagement
import Testing

@testable import TeleportMenuBar

struct BundledServiceTests {
    @Test func explicitSocketBypassesManagedEndpoint() throws {
        #expect(
            try DaemonEndpoint(environment: ["TP_SOCKET": "/tmp/teleport.sock"])
                == .external("/tmp/teleport.sock"))
        #expect(throws: (any Error).self) { try DaemonEndpoint(environment: ["TP_SOCKET": ""]) }
    }

    @Test func managedSocketUsesDarwinUserTemporaryDirectory() throws {
        var path = [CChar](repeating: 0, count: Int(PATH_MAX))
        #expect(confstr(_CS_DARWIN_USER_TEMP_DIR, &path, path.count) > 1)
        let directory = URL(
            fileURLWithFileSystemRepresentation: path, isDirectory: true, relativeTo: nil)
        let expected = directory.appending(path: "dev.bespoke.teleport.sock").path
        #expect(
            try DaemonEndpoint(environment: ["TMPDIR": "/tmp/another-directory"])
                == .managed(expected))
    }

    @Test(arguments: [SMAppService.Status.notRegistered, .notFound])
    func registersOnceAndRecognizesApprovalAndRevocation(initialStatus: SMAppService.Status) {
        var registration = AgentRegistration()
        var status = initialStatus
        let expected: AgentState = initialStatus == .notFound ? .enabled : .requiresApproval
        var attempts = 0
        func check(retry: Bool = false) -> AgentState {
            registration.check(
                retry: retry, status: { status },
                register: {
                    attempts += 1
                    status = initialStatus == .notFound ? .enabled : .requiresApproval
                })
        }
        #expect(check() == expected)
        #expect(check(retry: true) == expected)
        status = .enabled
        #expect(check() == .enabled)
        status = .requiresApproval
        #expect(check() == .requiresApproval)
        status = .notRegistered
        guard case .failed = check() else {
            Issue.record("An externally unregistered service should stay unregistered")
            return
        }
        #expect(attempts == 1)
    }

    @Test(arguments: [SMAppService.Status.notRegistered, .notFound])
    func failedRegistrationWaitsForExplicitRetry(initialStatus: SMAppService.Status) {
        var registration = AgentRegistration()
        var status = initialStatus
        var attempts = 0
        func check(retry: Bool = false) -> AgentState {
            registration.check(
                retry: retry, status: { status },
                register: {
                    attempts += 1
                    if attempts == 1 {
                        throw NSError(
                            domain: SMAppServiceErrorDomain, code: Int(kSMErrorInvalidSignature),
                            userInfo: [NSLocalizedDescriptionKey: "Invalid signature"])
                    }
                    status = .enabled
                })
        }
        #expect(check() == .failed)
        #expect(check() == .failed)
        #expect(attempts == 1)
        #expect(check(retry: true) == .enabled)
        #expect(attempts == 2)
    }

    @Test func onlyRegisterAfterBothPreviousJobsAreGone() throws {
        let agent = "gui/\(getuid())/dev.bespoke.teleport.daemon"
        let helper = "system/dev.bespoke.teleport.helper"
        var checked: [String] = []
        try BundledService.requirePreviousServicesRemoved { job in
            checked.append(job)
            return 113
        }
        #expect(checked == [agent, helper])
        for blocking in [agent, helper] {
            for status: Int32 in [0, 1] {
                #expect(throws: (any Error).self) {
                    try BundledService.requirePreviousServicesRemoved {
                        $0 == blocking ? status : 113
                    }
                }
            }
        }
    }

    @Test func ordinaryApprovalDoesNotHideExternalUnregistration() {
        var registration = AgentRegistration()
        let first = registration.check(
            retry: true, status: { .requiresApproval }, register: { Issue.record("Registered") })
        #expect(first == .requiresApproval)
        #expect(
            registration.check(
                retry: false, status: { .notRegistered }, register: { Issue.record("Retried") })
                == .failed)
    }

    @Test func approvalDuringUpdateInspectionSurvivesADisappearingJob() {
        var registration = AgentRegistration(forUpdate: true)
        #expect(registration.inspect(.enabled) == .enabled)
        #expect(registration.inspect(.requiresApproval) == .requiresApproval)
        #expect(registration.inspect(.notRegistered) == .requiresApproval)
        #expect(registration.inspect(.enabled) == .enabled)
        #expect(registration.inspect(.notRegistered) == nil)
    }

    @Test(arguments: [SMAppService.Status.requiresApproval, .notRegistered])
    func approvalDuringRestoreBlocksAutomaticRegistration(initial: SMAppService.Status) {
        var registration = AgentRegistration(forUpdate: true)
        var status = initial
        let state = registration.check(
            retry: true, status: { status }, register: { status = .requiresApproval })
        #expect(state == .requiresApproval)
        status = .notRegistered
        #expect(registration.inspect(status) == .requiresApproval)
        #expect(
            registration.check(
                retry: false, status: { status },
                register: {
                    Issue.record("Retried without approval")
                }) == .requiresApproval)
        #expect(
            registration.check(
                retry: true, status: { status },
                register: {
                    status = .enabled
                }) == .enabled)
    }

    @Test func userDenialShowsApprovalAction() {
        var registration = AgentRegistration()
        let result = registration.check(
            retry: false, status: { .notRegistered },
            register: {
                throw NSError(
                    domain: SMAppServiceErrorDomain, code: Int(kSMErrorLaunchDeniedByUser))
            })
        #expect(result == .requiresApproval)
        #expect(registration.inspect(.notRegistered) == .requiresApproval)
        #expect(registration.inspect(.enabled) == .enabled)
        #expect(registration.inspect(.notRegistered) == nil)
    }
}
