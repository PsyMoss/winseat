// Winseat.app — holds the macOS permissions for winseatd.
//
// macOS grants Accessibility (send input) and Screen Recording (screenshots, window titles) to an
// app bundle, and a process started by that app is covered by the same grant. So:
//
//   open -a Winseat                       ask for both permissions (first run), then exit
//   open -a Winseat --args serve --port 0 --ready-file /tmp/winseatd.json --token T
//                                         ask if needed, then run winseatd with these arguments
//
// Winseat runs nothing but the winseatd sealed inside its own signed bundle
// (<bundle>/Contents/MacOS/winseatd): changing that file breaks the signature, and macOS then
// withholds the grants. Winseat refuses to start when DYLD_* / LD_* variables are set, refuses a
// first argument that looks like a path (no "run this program" mode), and removes those
// variables from winseatd's environment.
//
// The state goes to ~/.winseat-status (JSON: accessibility, screen_recording, pid, child_pid,
// time). SIGTERM/SIGINT/SIGHUP are passed on to the child; we exit with its exit status.
// No window, no Dock icon (LSUIElement).

import ApplicationServices
import Security
import CoreGraphics
import Foundation

let home = FileManager.default.homeDirectoryForCurrentUser
let statusURL = home.appendingPathComponent(".winseat-status")

func accessibility(prompt: Bool) -> Bool {
    // The value of kAXTrustedCheckOptionPrompt (its Swift import type differs between SDKs).
    let key = "AXTrustedCheckOptionPrompt"
    return AXIsProcessTrustedWithOptions([key: prompt] as CFDictionary)
}

func writeStatus(accessibility ax: Bool, screen: Bool, child: Int32?) {
    var s: [String: Any] = [
        "accessibility": ax,
        "screen_recording": screen,
        "pid": Int(getpid()),
        "bundle_id": Bundle.main.bundleIdentifier ?? "",
        "time": ISO8601DateFormatter().string(from: Date()),
    ]
    if let c = child {
        s["child_pid"] = Int(c)
    }
    if let data = try? JSONSerialization.data(withJSONObject: s, options: [.sortedKeys]) {
        try? data.write(to: statusURL, options: .atomic)
    }
}

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(("Winseat: " + message + "\n").data(using: .utf8)!)
    exit(127)
}

/// Why `path` may not be trusted (nil = fine): it must exist as a regular file (or a folder when
/// `folder`), not be a symlink, be owned by us (folders: or root) and not be group/world writable.
func untrusted(_ path: String, folder: Bool) -> String? {
    var st = stat()
    guard lstat(path, &st) == 0 else {
        return "\(path) does not exist"
    }
    let mode = UInt32(st.st_mode)
    let kind = mode & 0o170000
    if folder {
        guard kind == 0o040000 else { return "\(path) is not a folder" }
        guard st.st_uid == getuid() || st.st_uid == 0 else { return "\(path) is not owned by you" }
    } else {
        guard kind == 0o100000 else { return "\(path) is not a regular file (symlinks are refused)" }
        guard st.st_uid == getuid() else { return "\(path) is not owned by you" }
        guard mode & 0o100 != 0 else { return "\(path) is not executable" }
    }
    guard mode & 0o022 == 0 else {
        return "\(path) is writable by group or others (chmod go-w)"
    }
    return nil
}

/// The whole bundle (winseatd included) must still match its signature: a swapped winseatd
/// would otherwise run with the grants macOS gave to this launcher.
func bundleIntact() -> Bool {
    var code: SecStaticCode?
    guard SecStaticCodeCreateWithPath(Bundle.main.bundleURL as CFURL, [], &code) == errSecSuccess, let code else {
        return false
    }
    let flags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSStrictValidate | kSecCSCheckNestedCode)
    return SecStaticCodeCheckValidity(code, flags, nil) == errSecSuccess
}

/// The one program Winseat runs: the winseatd inside this signed bundle.
func winseatdPath() -> String {
    if !bundleIntact() {
        fail("refusing to run winseatd: Winseat.app does not match its signature (was it modified?)")
    }
    let path = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/winseatd").path
    for (p, folder) in [(path, false), ((path as NSString).deletingLastPathComponent, true)] {
        if let why = untrusted(p, folder: folder) {
            fail("refusing to run winseatd: \(why). Install it with packaging/macos/build.sh")
        }
    }
    return path
}

// A library injected into this process would inherit the user's grants: refuse to run at all.
if ProcessInfo.processInfo.environment.keys.contains(where: { $0.hasPrefix("DYLD_") || $0.hasPrefix("LD_") }) {
    fail("refusing to run with DYLD_* / LD_* variables set")
}

// Old systems add -psn_… when started from Finder.
let args = Array(CommandLine.arguments.dropFirst()).filter { !$0.hasPrefix("-psn_") }

let ax = accessibility(prompt: true)
var screen = CGPreflightScreenCaptureAccess()
if !screen {
    // First call shows the system prompt; later calls only report.
    screen = CGRequestScreenCaptureAccess()
}
writeStatus(accessibility: ax, screen: screen, child: nil)

if args.isEmpty {
    // Setup run: give the user up to 3 minutes in System Settings, refreshing the status file.
    // (A new Screen Recording grant is only seen after a restart of the app.)
    var a = ax
    var s = screen
    let deadline = Date().addingTimeInterval(180)
    while !(a && s) && Date() < deadline {
        RunLoop.main.run(until: Date().addingTimeInterval(2))
        a = accessibility(prompt: false)
        s = CGPreflightScreenCaptureAccess()
        writeStatus(accessibility: a, screen: s, child: nil)
    }
    exit(a && s ? 0 : 1)
}

let first = args[0]
if first.contains("/") || first.hasPrefix(".") || first.hasPrefix("~") {
    fail("Winseat runs only its own winseatd; give winseatd's arguments, not a program: "
        + "open -a Winseat --args serve --port 0 --ready-file /tmp/winseatd.json")
}

let program = winseatdPath()

/// The running child must be exactly the winseatd this launcher was built with: build.sh
/// compiles its cdhash into the launcher (`expectedWinseatdCdhash`, cdhash.swift), and the
/// launcher's own signature protects that constant. The child's cdhash comes from the kernel
/// (dynamic signing information of the live process), so neither a file swap nor a look-alike
/// signature can pass.
func childIsWinseatd(_ pid: pid_t) -> Bool {
    var guest: SecCode?
    let attrs = [kSecGuestAttributePid: NSNumber(value: pid)] as CFDictionary
    guard SecCodeCopyGuestWithAttributes(nil, attrs, [], &guest) == errSecSuccess, let guest,
          SecCodeCheckValidity(guest, SecCSFlags(rawValue: kSecCSStrictValidate), nil) == errSecSuccess
    else { return false }
    var stat: SecStaticCode?
    var info: CFDictionary?
    guard SecCodeCopyStaticCode(guest, [], &stat) == errSecSuccess, let stat,
          SecCodeCopySigningInformation(stat, SecCSFlags(rawValue: kSecCSDynamicInformation), &info) == errSecSuccess,
          let dict = info as? [String: Any], let h = dict[kSecCodeInfoUnique as String] as? Data
    else { return false }
    return h.map { String(format: "%02x", $0) }.joined() == expectedWinseatdCdhash.lowercased()
}

// Start winseatd suspended, verify the running code, then let it go.
// No library injection into the process that inherits our permissions.
let env = ProcessInfo.processInfo.environment.filter { key, _ in
    !key.hasPrefix("DYLD_") && !key.hasPrefix("LD_")
}.map { "\($0.key)=\($0.value)" }
var cArgs = ([program] + args).map { strdup($0) } + [nil]
var cEnv = env.map { strdup($0) } + [nil]
var attr: posix_spawnattr_t?
posix_spawnattr_init(&attr)
posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_START_SUSPENDED))
var childPid: pid_t = 0
let rc = posix_spawn(&childPid, program, nil, &attr, &cArgs, &cEnv)
posix_spawnattr_destroy(&attr)
if rc != 0 {
    fail("cannot start \(program): \(String(cString: strerror(rc)))")
}
if !childIsWinseatd(childPid) {
    kill(childPid, SIGKILL)
    fail("refusing to run: the started program is not Winseat's signed winseatd")
}
kill(childPid, SIGCONT)
writeStatus(accessibility: ax, screen: screen, child: childPid)

// Pass exit signals on to the child.
var signalSources: [DispatchSourceSignal] = []
for sig in [SIGTERM, SIGINT, SIGHUP] {
    signal(sig, SIG_IGN)
    let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
    src.setEventHandler { kill(childPid, sig) }
    src.resume()
    signalSources.append(src)
}

// Exit with the child's status.
DispatchQueue.global().async {
    var status: Int32 = 0
    while waitpid(childPid, &status, 0) == -1 && errno == EINTR {}
    writeStatus(accessibility: accessibility(prompt: false), screen: CGPreflightScreenCaptureAccess(), child: nil)
    let code: Int32 = (status & 0x7f) == 0 ? (status >> 8) & 0xff : 128 + (status & 0x7f)
    exit(code)
}

dispatchMain()
