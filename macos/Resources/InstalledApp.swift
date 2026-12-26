import Darwin

// Called by install.sh to snapshot the installed directory, then exchange it under
// the same lock used by Sparkle and the bundled services. Both paths are on one volume.
func fail(_ message: String) -> Never {
    fputs(message + "\n", stderr)
    exit(EXIT_FAILURE)
}

let args = CommandLine.arguments
guard args.count == 3 || args.count == 5 else {
    fail("Expected app, receipt and optionally identity and replacement.")
}
let app = args[1]
let replacing = args.count == 5
let fd = open(app, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
guard fd >= 0, flock(fd, (replacing ? LOCK_EX : LOCK_SH) | LOCK_NB) == 0 else {
    fail("Could not lock Teleport. Finish any update and disconnect before retrying.")
}
defer { close(fd) }

// A different login has its own receipt. The marker survives the updater's exit.
var info = stat()
guard fgetxattr(fd, "dev.bespoke.teleport.updating", nil, 0, 0, 0) == -1, errno == ENOATTR,
    lstat(args[2], &info) == -1, errno == ENOENT
else { fail("Finish the in-app update or reopen Teleport to restore services first.") }

guard fstat(fd, &info) == 0 else { fail("Could not identify the installed app.") }
let identity = "\(info.st_dev):\(info.st_ino)"
if replacing {
    var current = stat()
    guard identity == args[3], lstat(app, &current) == 0,
        current.st_dev == info.st_dev, current.st_ino == info.st_ino
    else { fail("The installed copy changed. Retry just reinstall.") }
    guard renamex_np(app, args[4], UInt32(RENAME_SWAP)) == 0 else {
        fail("Could not replace Teleport: \(String(cString: strerror(errno)))")
    }
} else {
    print(identity)
}
