//! Detour registry (MinHook), trampoline slots and the panic guard.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use minhook_sys::{MH_CreateHook, MH_DisableHook, MH_EnableHook, MH_Initialize, MH_ERROR_ALREADY_INITIALIZED, MH_OK};
use std::ffi::c_void;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

/// Runs `f`; if it panics, runs `fallback` instead (normally: call the original function).
/// Every extern "system" entry point of the DLL goes through this.
pub fn guard<R>(fallback: impl FnOnce() -> R, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => fallback(),
    }
}

/// Reads a trampoline slot as a function pointer of type `F`.
///
/// # Safety
/// `F` must be a pointer-sized fn pointer type matching the hooked function, and the slot must
/// be non-zero (it is filled before the detour is enabled).
pub unsafe fn orig<F: Copy>(slot: &AtomicUsize) -> F {
    let addr = slot.load(Ordering::Acquire);
    debug_assert!(addr != 0);
    unsafe { std::mem::transmute_copy::<usize, F>(&addr) }
}

/// Address of an export, 0 if missing. `name` must be NUL-terminated.
pub fn proc_addr(module: HMODULE, name: &[u8]) -> usize {
    debug_assert!(name.ends_with(&[0]));
    if module.is_null() {
        return 0;
    }
    unsafe { GetProcAddress(module, name.as_ptr()) }.map_or(0, |f| f as usize)
}

/// Handle of an already loaded module (no loading). `name` must be NUL-terminated.
pub fn loaded_module(name: &[u8]) -> HMODULE {
    debug_assert!(name.ends_with(&[0]));
    unsafe { GetModuleHandleA(name.as_ptr()) }
}

struct Installed {
    name: String,
    target: usize,
    enabled: bool,
}

// Plain addresses; only touched under the INSTALLED mutex.
unsafe impl Send for Installed {}

static INSTALLED: Mutex<Vec<Installed>> = Mutex::new(Vec::new());

fn installed() -> MutexGuard<'static, Vec<Installed>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner())
}

/// While a batch is open, `install` only creates hooks; `end_batch` enables them all at once.
/// MinHook freezes every thread on each enable (about a second per hook in a busy app like Edge).
static BATCH: AtomicBool = AtomicBool::new(false);

pub fn begin_batch() {
    BATCH.store(true, Ordering::Release);
}

pub fn end_batch() {
    BATCH.store(false, Ordering::Release);
    let st = unsafe { MH_EnableHook(std::ptr::null_mut()) }; // MH_ALL_HOOKS
    let mut list = installed();
    if st == MH_OK {
        for h in list.iter_mut() {
            h.enabled = true;
        }
        log::info!("hooks: {} enabled", list.len());
    } else {
        log::error!("hooks: enabling all failed: {st}");
    }
}

/// Detours `target` to `detour`; the trampoline goes into `slot` before the detour is enabled.
/// Returns false (and logs) on failure, the game then keeps the original. Re-installing is a no-op.
///
/// # Safety
/// `detour` must have exactly the signature/ABI of `target`.
pub unsafe fn install(name: &str, target: usize, detour: usize, slot: &AtomicUsize) -> bool {
    if target == 0 {
        log::warn!("hook {name}: target not found");
        return false;
    }
    let mut list = installed();
    if list.iter().any(|h| h.target == target) {
        log::info!("hook {name}: {target:#x} already hooked");
        return true;
    }
    unsafe {
        let st = MH_Initialize();
        if st != MH_OK && st != MH_ERROR_ALREADY_INITIALIZED {
            log::error!("hook {name}: MH_Initialize failed: {st}");
            return false;
        }
        let mut tramp: *mut c_void = std::ptr::null_mut();
        let st = MH_CreateHook(target as *mut c_void, detour as *mut c_void, &mut tramp);
        if st != MH_OK {
            log::error!("hook {name}: create at {target:#x} failed: {st}");
            return false;
        }
        slot.store(tramp as usize, Ordering::Release);
    }
    let enabled = !BATCH.load(Ordering::Acquire);
    if enabled {
        let st = unsafe { MH_EnableHook(target as *mut c_void) };
        if st != MH_OK {
            log::error!("hook {name}: enable at {target:#x} failed: {st}");
            return false;
        }
    }
    log::info!("hook {name}: {} at {target:#x}", if enabled { "installed" } else { "created" });
    list.push(Installed { name: name.to_string(), target, enabled });
    true
}

/// Detours exports of `module`: (export name, detour, trampoline slot) each (see `install`).
///
/// # Safety
/// Each detour must have exactly the signature/ABI of its export.
pub unsafe fn install_exports(module: HMODULE, exports: &[(&str, *const (), &AtomicUsize)]) {
    for &(name, detour, slot) in exports {
        let target = proc_addr(module, format!("{name}\0").as_bytes());
        unsafe { install(name, target, detour as usize, slot) };
    }
}

pub fn is_hooked(target: usize) -> bool {
    installed().iter().any(|h| h.target == target)
}

/// Up to four distinct targets sharing one hook body (e.g. DirectInput A/W/8A/8W vtables).
/// Hook functions are generic over the slot index `N`, so each target has its own trampoline.
pub struct MultiSlot {
    pub tramp: [AtomicUsize; 4],
    target: [AtomicUsize; 4],
}

impl MultiSlot {
    pub const fn new() -> Self {
        MultiSlot {
            tramp: [const { AtomicUsize::new(0) }; 4],
            target: [const { AtomicUsize::new(0) }; 4],
        }
    }

    /// # Safety
    /// `detours[i]` must match the signature of `target` and read `self.tramp[i]`.
    pub unsafe fn install(&self, name: &str, target: usize, detours: [usize; 4]) -> bool {
        if target == 0 {
            log::warn!("hook {name}: target not found");
            return false;
        }
        if self.target.iter().any(|t| t.load(Ordering::Acquire) == target) || is_hooked(target)
        {
            return true;
        }
        for i in 0..4 {
            if self.target[i].load(Ordering::Acquire) == 0 {
                let ok = unsafe { install(name, target, detours[i], &self.tramp[i]) };
                if ok {
                    self.target[i].store(target, Ordering::Release);
                }
                return ok;
            }
        }
        log::warn!("hook {name}: no free slot for {target:#x}");
        false
    }
}

/// Enables or disables every detour. Disabling never removes hooks: a game thread may still be
/// inside one, so trampolines must stay valid (MinHook keeps them until MH_RemoveHook).
pub fn set_all_enabled(enable: bool) {
    let what = if enable { "enable" } else { "disable" };
    for h in installed().iter_mut() {
        if h.enabled != enable {
            let target = h.target as *mut c_void;
            let st = unsafe { if enable { MH_EnableHook(target) } else { MH_DisableHook(target) } };
            if st == MH_OK {
                h.enabled = enable;
                log::info!("hook {}: {what}d", h.name);
            } else {
                log::error!("hook {}: {what} failed: {st}", h.name);
            }
        }
    }
}
