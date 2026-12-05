//! Shared by `winseat.exe` and `winseatd`: the deny-list rules (all platforms) and, on Windows,
//! window search, bitness checks, DLL resolution, injection and the pipe client. Never prints;
//! callers decide what to tell the user.

pub mod deny;
#[cfg(windows)]
pub mod win;

#[cfg(windows)]
pub use sys::*;

#[cfg(windows)]
mod sys {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use anyhow::{Context, Result, bail};

    use crate::win::{self, Process, SELF_IS_64, bits, target_for};

    /// Hook DLL file name looked up next to the running executable.
    pub const DEFAULT_DLL: &str = "winseat_hook.dll";
    /// How long to wait for the hook's pipe after injecting.
    pub const PIPE_TIMEOUT: Duration = Duration::from_secs(5);

    /// File name of the running executable (`winseat.exe`, `winseatd.exe`), for messages.
    pub fn self_exe_name() -> String {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "winseat.exe".to_string())
    }

    /// Absolute DLL path (the target resolves relative paths against its own cwd), checked for
    /// our bitness. `None` = `winseat_hook.dll` next to the running executable.
    pub fn resolve_dll(dll: Option<PathBuf>) -> Result<PathBuf> {
        let me = self_exe_name();
        let path = match dll {
            Some(p) => std::path::absolute(&p)
                .with_context(|| format!("bad --dll path {}", p.display()))?,
            None => std::env::current_exe()
                .with_context(|| format!("cannot locate {me}"))?
                .with_file_name(DEFAULT_DLL),
        };
        if !path.is_file() {
            bail!("DLL not found: {} (build winseat-hook for the same target, or pass --dll)", path.display());
        }
        match win::machine_is_64(win::pe_machine(&path)?) {
            Some(is64) if is64 == SELF_IS_64 => Ok(path),
            Some(is64) => bail!(
                "{} is a {}-bit DLL but this {me} is {}-bit; use matching builds (--target {})",
                path.display(),
                bits(is64),
                bits(SELF_IS_64),
                target_for(SELF_IS_64)
            ),
            None => bail!("{} has an unsupported machine type", path.display()),
        }
    }

    /// Refuse pid 0, our own pid and processes of the other bitness (injection needs a match).
    pub fn check_inject_target(p: &Process) -> Result<()> {
        let pid = p.pid();
        if pid == 0 || pid == std::process::id() {
            bail!("refusing to inject into pid {pid}");
        }
        let target64 = p.is_64()?;
        if target64 != SELF_IS_64 {
            let me = self_exe_name();
            bail!(
                "process {pid} is {}-bit but this {me} is {}-bit; build and use the {}-bit \
                 {me} + winseat_hook.dll (cargo build --release --target {})",
                bits(target64),
                bits(SELF_IS_64),
                bits(target64),
                target_for(target64)
            );
        }
        Ok(())
    }

    /// Visible top-level windows of other processes whose title contains `substring`
    /// (case-insensitive). Titles mentioning "winseat" are skipped unless asked for: the console
    /// running `winseat ... --title X` usually has X in its own title.
    pub fn windows_matching_title(substring: &str) -> Vec<win::TopWindow> {
        let needle = substring.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let me = std::process::id();
        let skip_winseat = !needle.contains("winseat");
        win::top_level_windows()
            .into_iter()
            .filter(|w| {
                let t = w.title.to_lowercase();
                w.pid != me && t.contains(&needle) && !(skip_winseat && t.contains("winseat"))
            })
            .collect()
    }

    /// `winseat.exe` of the OTHER bitness, to inject where our own build cannot. Looked up in
    /// order: `explicit`; then [`helper_candidates`] of our folder.
    pub fn other_bitness_helper(explicit: Option<&Path>) -> Result<PathBuf> {
        if let Some(p) = explicit {
            let p = std::path::absolute(p).with_context(|| format!("bad helper path {}", p.display()))?;
            if p.is_file() {
                return Ok(p);
            }
            bail!("helper not found: {}", p.display());
        }
        let me = std::env::current_exe().context("cannot locate the running executable")?;
        let dir = me.parent().context("executable has no folder")?;
        let other64 = !SELF_IS_64;
        helper_candidates(dir, other64).into_iter().find(|p| p.is_file()).with_context(|| {
            format!(
                "no {}-bit winseat.exe found to inject into a {}-bit process: put it (with its \
                 winseat_hook.dll) in {}\\{} or pass --helper",
                bits(other64),
                bits(other64),
                dir.display(),
                if other64 { "x64" } else { "x86" }
            )
        })
    }

    /// Where the other-bitness `winseat.exe` may be, for our exe in `dir`, in order:
    /// `<dir>\x64|x86\winseat.exe` (release layout); `target\<other triple>\<profile>` for a
    /// build made with `--target` (`dir` = `target\<triple>\<profile>`); the same for a plain
    /// `cargo build` (`dir` = `target\<profile>`).
    pub fn helper_candidates(dir: &Path, other64: bool) -> Vec<PathBuf> {
        let mut out = vec![dir.join(if other64 { "x64" } else { "x86" }).join("winseat.exe")];
        // Only inside a real cargo `target` folder: elsewhere (an install in C:\Winseat) these
        // paths would land in folders any user can create, e.g. C:\i686-pc-windows-msvc.
        let is_target = |p: &Path| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target"));
        if let Some(profile) = dir.file_name() {
            let triple = target_for(other64);
            for target in [dir.parent().and_then(Path::parent), dir.parent()].into_iter().flatten() {
                if is_target(target) {
                    out.push(target.join(triple).join(profile).join("winseat.exe"));
                }
            }
        }
        out
    }

    /// Inject into `pid` (of the other bitness) by running `helper inject --pid <pid>` without
    /// a console window, then wait for the hook's pipe. The helper runs the deny check again.
    pub fn inject_via_helper(pid: u32, helper: &Path) -> Result<()> {
        run_helper(pid, helper, false)
    }

    /// [`inject_via_helper`] for a process created suspended (`inject --early`).
    pub fn inject_via_helper_early(pid: u32, helper: &Path) -> Result<()> {
        run_helper(pid, helper, true)
    }

    fn run_helper(pid: u32, helper: &Path, early: bool) -> Result<()> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let pid_s = pid.to_string();
        let mut args = vec!["inject", "--pid", pid_s.as_str()];
        if early {
            args.push("--early");
        }
        let out = std::process::Command::new(helper)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .with_context(|| format!("cannot run {}", helper.display()))?;
        if !out.status.success() {
            bail!(
                "{} inject --pid {pid} failed: {}",
                helper.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        if win::live_pipe_name(pid).is_none() && !win::wait_for_pipe(&win::pipe_name(pid), PIPE_TIMEOUT) {
            bail!("helper injected pid {pid} but its pipe did not appear; see %TEMP%\\winseat-{pid}.log");
        }
        Ok(())
    }

    /// Inject `dll` into the process and wait up to [`PIPE_TIMEOUT`] for the hook's pipe.
    pub fn inject_and_wait(p: &Process, dll: &Path) -> Result<()> {
        let pid = p.pid();
        let name = win::pipe_name(pid);
        p.inject(dll)
            .with_context(|| format!("injecting {} into pid {pid} failed", dll.display()))?;
        if !win::wait_for_pipe(&name, PIPE_TIMEOUT) {
            bail!(
                "DLL loaded but {name} did not appear within {} s; see %TEMP%\\winseat-{pid}.log",
                PIPE_TIMEOUT.as_secs()
            );
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn helper_in_release_and_cargo_layouts() {
            let exe = |dir: &Path| -> Vec<PathBuf> { helper_candidates(dir, false) };
            // Release zip: next to us in x86\.
            let rel = Path::new(r"C:\Winseat");
            assert_eq!(exe(rel)[0], PathBuf::from(r"C:\Winseat\x86\winseat.exe"));
            assert_eq!(helper_candidates(rel, true)[0], PathBuf::from(r"C:\Winseat\x64\winseat.exe"));
            // Plain `cargo build --release`: target\release → target\i686-pc-windows-msvc\release.
            let plain = exe(Path::new(r"C:\repo\target\release"));
            assert!(
                plain.contains(&PathBuf::from(r"C:\repo\target\i686-pc-windows-msvc\release\winseat.exe")),
                "{plain:?}"
            );
            // Built with --target: target\x86_64-pc-windows-msvc\debug → target\i686-...\debug.
            let triple = exe(Path::new(r"C:\repo\target\x86_64-pc-windows-msvc\debug"));
            assert!(
                triple.contains(&PathBuf::from(r"C:\repo\target\i686-pc-windows-msvc\debug\winseat.exe")),
                "{triple:?}"
            );
            let other = helper_candidates(Path::new(r"C:\repo\target\i686-pc-windows-msvc\release"), true);
            assert!(
                other.contains(&PathBuf::from(r"C:\repo\target\x86_64-pc-windows-msvc\release\winseat.exe")),
                "{other:?}"
            );
            // Outside a cargo `target` folder: only the release layout, never C:\<triple>\...
            assert_eq!(exe(Path::new(r"C:\")), vec![PathBuf::from(r"C:\x86\winseat.exe")]);
            assert_eq!(exe(Path::new(r"C:\Winseat")), vec![PathBuf::from(r"C:\Winseat\x86\winseat.exe")]);
            assert_eq!(exe(Path::new(r"C:\Tools\Winseat")), vec![PathBuf::from(r"C:\Tools\Winseat\x86\winseat.exe")]);
        }
    }
}
