//! Deny-list, always on (there is no switch to disable it). `attach` refuses, with code
//! `denied` and the reason in `error`:
//!
//! * World of Warcraft executables (Warden): Wow.exe, WowClassic.exe, Wow-64.exe, WowT.exe;
//! * processes of a known anti-cheat — the exe itself or any loaded module matching
//!   [`ANTI_CHEAT`](winseat_core::deny::ANTI_CHEAT) (Easy Anti-Cheat, BattlEye, Vanguard,
//!   Tencent ACE, EA anti-cheat, FACEIT, mhyprot, XIGNCODE3 xhunter, nProtect GameGuard);
//! * credential/elevation UIs: consent.exe, CredentialUIBroker.exe, LogonUI.exe, LockApp.exe;
//! * any process running elevated when winseatd is not (or whose token cannot be read);
//! * a process whose modules cannot be listed (access denied: protected process; or a 64-bit
//!   target seen from a 32-bit winseatd), since anti-cheat cannot be ruled out then;
//! * winseatd itself (its own pid and any winseatd.exe);
//! * every exe named in `%LOCALAPPDATA%\Winseat\deny.txt` (one name per line, `#` comments,
//!   re-read on every attach).
//!
//! The name rules and the Windows process check live in `winseat_core::deny`, shared with
//! `winseat.exe inject/launch`; this module adds the Linux and macOS checks and the error codes.
//!
//! On Linux (`launch`) the names are checked against the basename of `argv[0]`: the same
//! built-in and anti-cheat names, privilege tools ([`DENY_LINUX`]: sudo, su, pkexec, doas, …),
//! winseatd itself, and `$XDG_STATE_HOME/winseat/deny.txt` (default `~/.local/state/winseat`).
//! On Windows `launch` checks the exe name first (`.exe` added when missing), then the process
//! it attaches to gets the full attach check.
//!
//! Limits: anti-cheat drivers/services are recognised only by the exe or module names of the
//! TARGET process (e.g. `vgc.exe`, `BEService.exe`, `EasyAntiCheat_EOS.exe`, `BEClient_x64.dll`
//! loaded in the game). A resident driver such as `vgk.sys` is not checked system-wide: it stays
//! loaded for every app, and denying everything while it is installed would make winseatd useless.

use winseat_core::deny as core_deny;

use crate::error::{Code, coded};
use crate::winutil;

/// Extra names refused by `launch` on Linux (privilege / credential tools, ourselves).
#[cfg(any(target_os = "linux", test))]
pub const DENY_LINUX: &[(&str, &str)] = &[
    ("winseatd", "winseatd itself"),
    ("sudo", "a privilege-elevation tool"),
    ("su", "a privilege-elevation tool"),
    ("pkexec", "a privilege-elevation tool (polkit)"),
    ("doas", "a privilege-elevation tool"),
    ("run0", "a privilege-elevation tool (systemd)"),
    ("gksu", "a privilege-elevation tool"),
    ("gksudo", "a privilege-elevation tool"),
    ("kdesu", "a privilege-elevation tool"),
    ("passwd", "the password changer"),
];

/// Extra names refused on macOS (`attach` and `launch`): credential/privilege UIs, the places
/// where permissions are granted, ourselves. Matched against the executable's file name and the
/// `.app` bundle name (without `.app`), lowercase.
#[cfg(any(target_os = "macos", test))]
pub const DENY_MACOS: &[(&str, &str)] = &[
    ("winseatd", "winseatd itself"),
    ("winseat", "the Winseat permission launcher"),
    ("world of warcraft", "World of Warcraft (Warden anti-cheat)"),
    ("securityagent", "the macOS password / authorization prompt"),
    ("coreautha", "the macOS Touch ID / password prompt"),
    ("loginwindow", "the macOS login and lock screen"),
    ("system settings", "System Settings (where permissions are granted)"),
    ("system preferences", "System Preferences (where permissions are granted)"),
    ("keychain access", "the keychain"),
    ("passwords", "the Passwords app"),
    ("sudo", "a privilege-elevation tool"),
    ("su", "a privilege-elevation tool"),
    ("osascript", "a script runner that can drive other apps"),
];

/// Linux `launch`: deny decision on `argv[0]` (path or name). Everything
/// `winseat_core::deny::deny_reason` checks, plus [`DENY_LINUX`].
#[cfg(any(target_os = "linux", test))]
pub fn launch_deny_reason(argv0: &str, user: &[String]) -> Option<String> {
    let name = core_deny::base_lower(argv0);
    if let Some((_, what)) = DENY_LINUX.iter().find(|(n, _)| *n == name) {
        return Some(format!("{name} is {what}; winseat never launches it (built-in deny-list)"));
    }
    core_deny::deny_reason(argv0, &[], user)
}

/// The innermost `.app` bundle in `path`: `/A/Foo.app/Contents/MacOS/foo` →
/// `/A/Foo.app`, `Foo.app/` → `Foo.app`. None when no component ends in `.app`.
#[cfg(any(target_os = "macos", test))]
pub fn bundle_path(path: &str) -> Option<&str> {
    // ASCII lowercase keeps byte offsets, so `i` indexes `path` too.
    let lower = path.to_ascii_lowercase();
    let mut end = None;
    let mut from = 0;
    while let Some(i) = lower[from..].find(".app") {
        let e = from + i + 4;
        if e == lower.len() || lower.as_bytes()[e] == b'/' {
            end = Some(e);
        }
        from = from + i + 1;
    }
    end.map(|e| &path[..e])
}

/// macOS: deny decision on an executable path, an app bundle path or an app name. Checks the
/// file name and, for paths inside or of a bundle, the bundle name (`X.app` → `x`) against
/// [`DENY_MACOS`], the anti-cheat names and the user list.
#[cfg(any(target_os = "macos", test))]
pub fn mac_deny_reason(path: &str, user: &[String]) -> Option<String> {
    let mut names = vec![core_deny::base_lower(path.trim_end_matches('/'))];
    if let Some(bundle) = bundle_path(path) {
        let b = core_deny::base_lower(bundle);
        if !names.contains(&b) {
            names.push(b);
        }
    }
    for name in &names {
        let plain = name.strip_suffix(".app").unwrap_or(name);
        if let Some((_, what)) = DENY_MACOS.iter().find(|(n, _)| *n == plain) {
            return Some(format!("{plain} is {what}; winseat never drives it (built-in deny-list)"));
        }
        if let Some(r) = core_deny::deny_reason(plain, &[], user).or_else(|| core_deny::deny_reason(name, &[], user)) {
            return Some(r);
        }
    }
    None
}

/// Name check before `launch`. Err has code `denied`.
pub fn check_launch(argv0: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    let reason = launch_deny_reason(argv0, &user_deny_list());
    #[cfg(windows)]
    let reason = core_deny::launch_reason(argv0);
    #[cfg(target_os = "macos")]
    let reason = mac_deny_reason(argv0, &user_deny_list());
    match reason {
        None => Ok(()),
        Some(reason) => {
            eprintln!("winseatd: denied launch exe={} reason={reason}", winutil::isolate(argv0));
            Err(coded(Code::Denied, format!("launch of {argv0:?} denied: {reason}")))
        }
    }
}

#[cfg(not(windows))]
fn user_deny_list() -> Vec<String> {
    let Some(path) = crate::startup::data_dir().map(|d| d.join("deny.txt")) else {
        return Vec::new();
    };
    std::fs::read_to_string(path).map(|t| core_deny::parse_user_deny(&t)).unwrap_or_default()
}

#[cfg(any(windows, target_os = "macos"))]
fn denied(pid: u32, exe: &str, reason: String) -> anyhow::Error {
    eprintln!("winseatd: denied pid={pid} exe={exe} reason={reason}");
    coded(Code::Denied, format!("attach to pid {pid} denied: {reason}"))
}

/// macOS check of a live process before attaching: names ([`mac_deny_reason`] on the executable
/// path), winseatd itself, and processes of another user (root). Err has code `denied` (or
/// `not_found` when the process cannot be queried).
#[cfg(target_os = "macos")]
pub fn check(pid: u32) -> anyhow::Result<()> {
    if pid == std::process::id() {
        return Err(denied(pid, "winseatd", "that is winseatd itself".into()));
    }
    let Some(path) = winutil::process_exe(pid) else {
        return Err(coded(Code::NotFound, format!("cannot query process {pid} (does it exist?)")));
    };
    let exe = winutil::file_name(&path).to_string();
    if let Some(r) = mac_deny_reason(&path, &user_deny_list()) {
        return Err(denied(pid, &exe, r));
    }
    if !winutil::same_user(pid) {
        return Err(denied(pid, &exe, format!("{exe} runs as another user (root?) and winseatd does not")));
    }
    Ok(())
}

/// Full check of a live process before attaching, through its open handle
/// (`winseat_core::deny::check_process`). Err has code `denied` (or `not_found` when the
/// process cannot be queried at all).
#[cfg(windows)]
pub fn check(p: &winseat_core::win::Process) -> anyhow::Result<()> {
    use winseat_core::deny::Refusal;
    match core_deny::check_process(p) {
        Ok(_) => Ok(()),
        Err(Refusal::Denied(r)) => {
            let path = p.exe_path().unwrap_or_default();
            Err(denied(p.pid(), winutil::file_name(&path), r))
        }
        Err(Refusal::NotFound(r)) => Err(coded(Code::NotFound, r)),
    }
}

/// Check of a process created suspended for `launch {early: true}`: names and elevation only,
/// since no module is loaded yet; the full [`check`] runs on attach once the app runs.
#[cfg(windows)]
pub fn check_early(p: &winseat_core::win::Process) -> anyhow::Result<()> {
    match core_deny::check_process_early(p) {
        Ok(_) => Ok(()),
        Err(winseat_core::deny::Refusal::Denied(r)) => {
            let path = p.exe_path().unwrap_or_default();
            Err(denied(p.pid(), winutil::file_name(&path), r))
        }
        Err(winseat_core::deny::Refusal::NotFound(r)) => Err(coded(Code::NotFound, r)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_launch_names() {
        assert!(launch_deny_reason("/usr/bin/sudo", &[]).unwrap().contains("privilege"));
        assert!(launch_deny_reason("pkexec", &[]).is_some());
        assert!(launch_deny_reason("./winseatd", &[]).unwrap().contains("itself"));
        assert!(launch_deny_reason("/opt/game/EasyAntiCheat_launcher", &[]).unwrap().contains("Easy Anti-Cheat"));
        assert!(launch_deny_reason("foot", &[]).is_none());
        assert!(launch_deny_reason("/usr/bin/sudoku", &[]).is_none());
        let u = core_deny::parse_user_deny("firefox\n");
        assert!(launch_deny_reason("/usr/bin/firefox", &u).unwrap().contains("deny.txt"));
    }

    #[test]
    fn mac_names() {
        assert_eq!(bundle_path("/Applications/Foo.app/Contents/MacOS/foo"), Some("/Applications/Foo.app"));
        assert_eq!(bundle_path("/Applications/Foo.APP"), Some("/Applications/Foo.APP"));
        assert_eq!(bundle_path("/X.app/Contents/Applications/Y.app/Contents/MacOS/y"), Some("/X.app/Contents/Applications/Y.app"));
        assert_eq!(bundle_path("/usr/bin/apple.application"), None);
        assert_eq!(bundle_path("/opt/my.apple/bin/x"), None);
        assert_eq!(bundle_path("TextEdit"), None);
        let r = |p: &str| mac_deny_reason(p, &[]);
        assert!(r("/System/Applications/System Settings.app").unwrap().contains("permissions"));
        assert!(r("System Settings").is_some());
        assert!(r("/System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent").is_some());
        assert!(r("/Applications/World of Warcraft/_retail_/World of Warcraft.app/Contents/MacOS/World of Warcraft").unwrap().contains("Warden"));
        assert!(r("/usr/local/bin/winseatd").unwrap().contains("itself"));
        assert!(r("/Applications/Winseat.app").is_some());
        assert!(r("/Applications/Game.app/Contents/MacOS/EasyAntiCheat_launcher").unwrap().contains("Easy Anti-Cheat"));
        assert!(r("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit").is_none());
        assert!(r("TextEdit").is_none());
        assert!(r("/usr/bin/sudoku").is_none());
        let u = core_deny::parse_user_deny("Safari\nמחשבון\n");
        assert!(mac_deny_reason("/Applications/Safari.app/Contents/MacOS/Safari", &u).unwrap().contains("deny.txt"));
        assert!(mac_deny_reason("/Applications/מחשבון.app", &u).is_some());
    }
}
