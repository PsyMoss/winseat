//! Deny-list name rules, shared by `winseat.exe` (inject, launch) and winseatd (attach, launch;
//! Windows, Linux and macOS). One implementation: winseatd's `deny` module builds its
//! platform-specific checks on top of these.
//!
//! On Windows [`check_process`] is the full check of a live process: built-in exe names,
//! anti-cheat exe or module names, elevation, unlistable modules, ourselves, the user list.

/// Where the user deny-list lives, for messages.
#[cfg(windows)]
pub const USER_LIST: &str = "%LOCALAPPDATA%\\Winseat\\deny.txt";
#[cfg(not(windows))]
pub const USER_LIST: &str = "$XDG_STATE_HOME/winseat/deny.txt";

/// Built-in exe names (lowercase), matched exactly against the target's file name.
pub const DENY_EXES: &[(&str, &str)] = &[
    ("wow.exe", "World of Warcraft (Warden anti-cheat)"),
    ("wowclassic.exe", "World of Warcraft Classic (Warden anti-cheat)"),
    ("wow-64.exe", "World of Warcraft (Warden anti-cheat)"),
    ("wowt.exe", "World of Warcraft PTR (Warden anti-cheat)"),
    ("consent.exe", "the UAC elevation prompt"),
    ("credentialuibroker.exe", "the Windows credential prompt"),
    ("logonui.exe", "the Windows logon screen"),
    ("lockapp.exe", "the Windows lock screen"),
    ("winseatd.exe", "winseatd itself"),
];

/// Anti-cheat name patterns (lowercase; a trailing `*` = prefix, otherwise exact), matched
/// against the target's exe name and every loaded module name.
pub const ANTI_CHEAT: &[(&str, &str)] = &[
    ("easyanticheat*", "Easy Anti-Cheat"),
    ("beclient*", "BattlEye"),
    ("beservice*", "BattlEye"),
    ("bedaisy*", "BattlEye"),
    ("vgk.*", "Riot Vanguard"),
    ("vgc.*", "Riot Vanguard"),
    ("ace-*", "Tencent ACE"),
    ("sguard*", "Tencent ACE"),
    ("eaanticheat*", "EA anti-cheat"),
    ("faceit*", "FACEIT"),
    ("mhyprot*", "miHoYo mhyprot"),
    ("xhunter*", "XIGNCODE3"),
    ("npgg*", "nProtect GameGuard"),
    ("gamemon*", "nProtect GameGuard"),
    ("nprotect*", "nProtect GameGuard"),
    ("gameguard*", "nProtect GameGuard"),
];

/// Last component of a Windows or Unix path.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Last component of a path, lowercase.
pub fn base_lower(path: &str) -> String {
    file_name(path.trim()).to_lowercase()
}

/// Pattern match on lowercase names: trailing `*` = prefix, otherwise equality.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

fn anti_cheat(name: &str) -> Option<&'static str> {
    ANTI_CHEAT.iter().find(|(p, _)| glob_match(p, name)).map(|(_, label)| *label)
}

/// Entries of a user deny.txt: one exe name (or path) per line, `#` starts a comment.
/// Returned lowercase, file names only.
pub fn parse_user_deny(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().trim_matches('"'))
        .filter(|l| !l.is_empty())
        .map(base_lower)
        .filter(|l| !l.is_empty())
        .collect()
}

/// Pure deny decision on names. `exe` = path or file name of the target, `modules` = names (or
/// paths) of its loaded modules, `user` = parsed deny.txt. Returns the reason to deny.
pub fn deny_reason(exe: &str, modules: &[String], user: &[String]) -> Option<String> {
    let name = base_lower(exe);
    if let Some((_, what)) = DENY_EXES.iter().find(|(n, _)| *n == name) {
        return Some(format!("{name} is {what}; winseat never attaches to it (built-in deny-list)"));
    }
    if let Some(label) = anti_cheat(&name) {
        return Some(format!("{name} is part of {label}; winseat never attaches to anti-cheat software"));
    }
    for m in modules {
        let m = base_lower(m);
        if let Some(label) = anti_cheat(&m) {
            return Some(format!(
                "{name} has {m} loaded ({label} anti-cheat); winseat never attaches to anti-cheat protected processes"
            ));
        }
    }
    if user.iter().any(|u| glob_match(u, &name)) {
        return Some(format!("{name} is listed in {USER_LIST}"));
    }
    None
}

/// Deny decision for a live process whose module list may be unavailable. `modules` = the
/// module names, or Err(why they cannot be listed). Unlistable modules deny (anti-cheat cannot
/// be ruled out), with the name-only reason when the names alone already deny.
pub fn process_deny_reason(
    exe: &str,
    modules: std::result::Result<&[String], &str>,
    user: &[String],
) -> Option<String> {
    match modules {
        Ok(mods) => deny_reason(exe, mods, user),
        Err(why) => Some(deny_reason(exe, &[], user).unwrap_or_else(|| {
            format!(
                "the modules of {} cannot be listed ({why}), so anti-cheat cannot be ruled out",
                base_lower(exe)
            )
        })),
    }
}

/// Windows `launch`: deny decision on the exe; a name without extension gets `.exe` (as
/// CreateProcessW does). The process found afterwards gets the full process check too.
pub fn win_launch_deny_reason(exe: &str, user: &[String]) -> Option<String> {
    let name = base_lower(exe);
    if name.contains('.') { deny_reason(exe, &[], user) } else { deny_reason(&format!("{name}.exe"), &[], user) }
}

#[cfg(windows)]
pub use sys::*;

#[cfg(windows)]
mod sys {
    use std::fmt;
    use std::path::{Path, PathBuf};

    use super::{file_name, parse_user_deny, process_deny_reason};
    use crate::win::{Process, self_elevated};

    /// Why a process may not be driven.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Refusal {
        /// On the deny-list; the text is the reason.
        Denied(String),
        /// The process cannot be queried (gone?).
        NotFound(String),
    }

    impl fmt::Display for Refusal {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Refusal::Denied(r) | Refusal::NotFound(r) => f.write_str(r),
            }
        }
    }

    impl std::error::Error for Refusal {}

    /// `%LOCALAPPDATA%\Winseat\deny.txt`.
    pub fn user_deny_path() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("Winseat").join("deny.txt"))
    }

    /// The parsed user deny-list (empty when missing). Re-read on every call.
    pub fn user_deny_list() -> Vec<String> {
        user_deny_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| parse_user_deny(&t))
            .unwrap_or_default()
    }

    /// Name check before starting `exe` (`.exe` added when missing). Returns the reason.
    pub fn launch_reason(exe: &str) -> Option<String> {
        super::win_launch_deny_reason(exe, &user_deny_list())
    }

    /// Full check of a live process, through its open handle (so a pid reused meanwhile cannot
    /// slip through). Returns the exe file name for messages.
    pub fn check_process(p: &Process) -> std::result::Result<String, Refusal> {
        let pid = p.pid();
        if pid == std::process::id() {
            return Err(Refusal::Denied("that is the running winseat process itself".into()));
        }
        let Some(path) = p.exe_path() else {
            return Err(Refusal::NotFound(format!("cannot query process {pid} (does it exist?)")));
        };
        let exe = file_name(&path).to_string();
        let user = user_deny_list();
        // Names first: they give the clearest reason.
        if let Some(r) = super::deny_reason(&path, &[], &user) {
            return Err(Refusal::Denied(r));
        }
        if !self_elevated() && p.is_elevated() != Some(false) {
            return Err(Refusal::Denied(format!(
                "{exe} runs elevated (administrator) or its token cannot be read, and winseat does not"
            )));
        }
        let mods = p.modules();
        match process_deny_reason(&path, mods.as_deref().map_err(String::as_str), &user) {
            Some(r) => Err(Refusal::Denied(r)),
            None => Ok(exe),
        }
    }

    /// [`check_process`] for a process that was just created suspended (early injection): its
    /// modules cannot be listed yet, so only the names and elevation are checked here. The caller
    /// runs the full check again once the process runs.
    pub fn check_process_early(p: &Process) -> std::result::Result<String, Refusal> {
        let pid = p.pid();
        if pid == std::process::id() {
            return Err(Refusal::Denied("that is the running winseat process itself".into()));
        }
        let Some(path) = p.exe_path() else {
            return Err(Refusal::NotFound(format!("cannot query process {pid} (does it exist?)")));
        };
        if let Some(r) = super::deny_reason(&path, &[], &user_deny_list()) {
            return Err(Refusal::Denied(r));
        }
        // No module is loaded yet, so look at what ships with the exe instead: anti-cheat
        // runtimes sit next to the game or one folder below (EasyAntiCheat\, BattlEye\).
        if let Some((file, label)) = bundled_anti_cheat(Path::new(&path)) {
            return Err(Refusal::Denied(format!(
                "{} ships {file} ({label} anti-cheat); winseat never attaches to anti-cheat protected games",
                file_name(&path)
            )));
        }
        if !self_elevated() && p.is_elevated() != Some(false) {
            return Err(Refusal::Denied(format!(
                "{} runs elevated (administrator) or its token cannot be read, and winseat does not",
                file_name(&path)
            )));
        }
        Ok(file_name(&path).to_string())
    }

    /// An anti-cheat file in the exe's folder or one level below it: (file name, product).
    pub(super) fn bundled_anti_cheat(exe: &Path) -> Option<(String, &'static str)> {
        let dir = exe.parent()?;
        let mut dirs = vec![dir.to_path_buf()];
        if let Ok(entries) = std::fs::read_dir(dir) {
            dirs.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).take(200));
        }
        for d in dirs {
            let Ok(entries) = std::fs::read_dir(&d) else { continue };
            for e in entries.flatten().take(2000) {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if let Some(label) = super::anti_cheat(&name) {
                    return Some((name, label));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn bundled_anti_cheat_next_to_the_exe() {
        let root = std::env::temp_dir().join(format!("winseat-deny-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("game.exe"), b"").unwrap();
        std::fs::write(root.join("data").join("sound.dll"), b"").unwrap();
        assert!(sys::bundled_anti_cheat(&root.join("game.exe")).is_none());
        std::fs::create_dir_all(root.join("EasyAntiCheat")).unwrap();
        std::fs::write(root.join("EasyAntiCheat").join("EasyAntiCheat_x64.dll"), b"").unwrap();
        let (_, label) = sys::bundled_anti_cheat(&root.join("game.exe")).unwrap();
        assert_eq!(label, "Easy Anti-Cheat");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn builtin_exes() {
        for exe in ["Wow.exe", r"C:\Games\World of Warcraft\_retail_\Wow.exe", "WowClassic.exe", "WOW-64.EXE", "WowT.exe"] {
            assert!(deny_reason(exe, &[], &[]).unwrap().contains("Warden"), "{exe}");
        }
        for exe in ["consent.exe", "CredentialUIBroker.exe", "LogonUI.exe", r"C:\Windows\SystemApps\X\LockApp.exe", "winseatd.exe"] {
            assert!(deny_reason(exe, &[], &[]).is_some(), "{exe}");
        }
        assert!(deny_reason("notepad.exe", &[], &[]).is_none());
        assert!(deny_reason("game.exe", &v(&["ddraw.dll", "winseat_hook.dll"]), &[]).is_none());
        // Not a prefix match: WowUp (an addon manager) is not WoW.
        assert!(deny_reason("WowUp.exe", &[], &[]).is_none());
    }

    #[test]
    fn anti_cheat_modules_and_exes() {
        let cases = [
            ("EasyAntiCheat_x64.dll", "Easy Anti-Cheat"),
            ("EasyAntiCheat_EOS.dll", "Easy Anti-Cheat"),
            ("BEClient_x64.dll", "BattlEye"),
            (r"C:\Program Files (x86)\Common Files\BattlEye\BEService.exe", "BattlEye"),
            ("vgk.sys", "Vanguard"),
            ("vgc.exe", "Vanguard"),
            ("ACE-Base64.dll", "ACE"),
            ("SGuard64.exe", "ACE"),
            ("EAAntiCheat.GameServiceLauncher.dll", "EA"),
            ("FACEITClient.dll", "FACEIT"),
            ("mhyprot3.sys", "mhyprot"),
            ("xhunter1.sys", "XIGNCODE3"),
            ("npggNT.des", "GameGuard"),
            ("GameMon.des", "GameGuard"),
        ];
        for (m, label) in cases {
            let r = deny_reason("game.exe", &v(&["kernel32.dll", m]), &[]).unwrap_or_default();
            assert!(r.contains(label), "{m}: {r}");
            assert!(r.contains("game.exe"), "{r}");
            // The exe itself.
            assert!(deny_reason(m, &[], &[]).is_some(), "{m} as exe");
        }
        // Near misses.
        for m in ["vgcore.dll", "aced.dll", "space-ace.dll", "facebook.dll", "gamemode.dll"] {
            let hit = deny_reason("game.exe", &v(&[m]), &[]);
            assert!(hit.is_none(), "{m}: {hit:?}");
        }
    }

    #[test]
    fn unlistable_modules_deny() {
        let mods = v(&["kernel32.dll"]);
        // Listed and clean: allowed.
        assert!(process_deny_reason(r"C:\Games\game.exe", Ok(&mods), &[]).is_none());
        // Listed with anti-cheat: the module reason.
        let ac = v(&["BEClient_x64.dll"]);
        assert!(process_deny_reason("game.exe", Ok(&ac), &[]).unwrap().contains("BattlEye"));
        // Not listed: denied, saying why.
        let r = process_deny_reason(r"C:\Games\game.exe", Err("other bitness"), &[]).unwrap();
        assert!(r.contains("game.exe") && r.contains("cannot be listed") && r.contains("other bitness"), "{r}");
        // Not listed, but the name alone denies: the name reason wins.
        let r = process_deny_reason("Wow.exe", Err("access denied"), &[]).unwrap();
        assert!(r.contains("Warden"), "{r}");
        let u = parse_user_deny("game.exe\n");
        let r = process_deny_reason("game.exe", Err("access denied"), &u).unwrap();
        assert!(r.contains("deny.txt"), "{r}");
    }

    #[test]
    fn user_list() {
        let text = "# My assistant\nMyAssistant.exe\n  \"C:\\Apps\\Helper.exe\"  # its helper\n\n#gone.exe\nprefix*\n";
        let u = parse_user_deny(text);
        assert_eq!(u, v(&["myassistant.exe", "helper.exe", "prefix*"]));
        assert!(deny_reason(r"D:\apps\MYASSISTANT.EXE", &[], &u).unwrap().contains("deny.txt"));
        assert!(deny_reason("helper.exe", &[], &u).is_some());
        assert!(deny_reason("prefix-tool.exe", &[], &u).is_some());
        assert!(deny_reason("gone.exe", &[], &u).is_none());
        assert!(deny_reason("notepad.exe", &[], &u).is_none());
    }

    #[test]
    fn windows_launch_names() {
        assert!(win_launch_deny_reason(r"C:\Games\WoW\Wow.exe", &[]).unwrap().contains("Warden"));
        assert!(win_launch_deny_reason("wow", &[]).is_some());
        assert!(win_launch_deny_reason("consent", &[]).is_some());
        assert!(win_launch_deny_reason("EasyAntiCheat_EOS.exe", &[]).is_some());
        assert!(win_launch_deny_reason("notepad", &[]).is_none());
        assert!(win_launch_deny_reason("msedge.exe", &[]).is_none());
        let u = parse_user_deny("Helper.exe\n");
        assert!(win_launch_deny_reason(r"D:\apps\helper", &u).unwrap().contains("deny.txt"));
    }

    #[test]
    fn glob() {
        assert!(glob_match("abc*", "abcdef"));
        assert!(glob_match("abc", "abc"));
        assert!(!glob_match("abc", "abcd"));
        assert!(glob_match("vgk.*", "vgk.sys"));
        assert!(!glob_match("vgk.*", "vgkx.sys"));
    }
}
