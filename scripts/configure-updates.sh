#!/bin/sh
# Only public verification material belongs in the signed app.
set -eu
plist=$1
swift - <<'SWIFT'
import Foundation
let env = ProcessInfo.processInfo.environment
guard let feed = env["TP_UPDATE_FEED_URL"], let url = URL(string: feed, encodingInvalidCharacters: false),
    url.scheme == "https", let host = url.host, !host.isEmpty, url.user == nil, url.password == nil,
    url.fragment == nil, url.query == nil,
    let key = env["TP_UPDATE_PUBLIC_KEY"], let bytes = Data(base64Encoded: key), bytes.count == 32,
    bytes.base64EncodedString() == key
else {
    FileHandle.standardError.write(Data("Expected a public HTTPS feed URL and a base64-encoded Sparkle public key.\n".utf8))
    exit(1)
}
SWIFT
plutil -insert SUFeedURL -string "$TP_UPDATE_FEED_URL" "$plist"
plutil -insert SUPublicEDKey -string "$TP_UPDATE_PUBLIC_KEY" "$plist"
plutil -insert SURequireSignedFeed -bool YES "$plist"
# Do not fall back to a restricted unsigned feed after repeated validation failures.
plutil -insert SUSignedFeedFailureExpirationInterval -integer 0 "$plist"
plutil -insert SUAllowsPackageUpdates -bool NO "$plist"
plutil -insert SURequireFeedBundleIdentifier -bool YES "$plist"
plutil -insert SUVerifyUpdateBeforeExtraction -bool YES "$plist"
plutil -insert SUAllowsKeyRotationBeforeExtraction -bool NO "$plist"
plutil -insert SUEnableAutomaticChecks -bool NO "$plist"
plutil -insert SUAllowsAutomaticUpdates -bool NO "$plist"
