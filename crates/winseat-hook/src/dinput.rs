//! DirectInput device hooks (dinput.dll and dinput8.dll).
//!
//! Throw-away mouse and keyboard devices are created to read the device vtable; the method code
//! is detoured, so every device instance of that DLL is affected (wrapper DLLs that call the real
//! devices underneath). Vtable indices below follow IDirectInputDevice2A/7A/8A (stdcall, `this`
//! first).

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HMODULE, HWND};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::hooks::{self, MultiSlot, guard, orig};
use crate::state;

const DI_OK: i32 = 0;
const DIERR_INVALIDPARAM: i32 = 0x8007_0057_u32 as i32;
const DIGDD_PEEK: u32 = 0x0000_0001;
const INFINITE: u32 = 0xFFFF_FFFF;

const DISCL_EXCLUSIVE: u32 = 0x01;
const DISCL_NONEXCLUSIVE: u32 = 0x02;
const DISCL_FOREGROUND: u32 = 0x04;
const DISCL_BACKGROUND: u32 = 0x08;
const DISCL_NOWINKEY: u32 = 0x10;

const IDX_QUERY_INTERFACE: usize = 0;
const IDX_RELEASE: usize = 2;
const IDX_GET_CAPABILITIES: usize = 3;
const IDX_ACQUIRE: usize = 7;
const IDX_GET_DEVICE_STATE: usize = 9;
const IDX_GET_DEVICE_DATA: usize = 10;
const IDX_SET_COOPERATIVE_LEVEL: usize = 13;
const IDX_POLL: usize = 25;
/// IDirectInput*::CreateDevice.
const IDX_CREATE_DEVICE: usize = 3;

#[repr(C)]
#[allow(dead_code)]
pub struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    Guid { d1, d2, d3, d4 }
}

const GUID_SYS_MOUSE: Guid =
    guid(0x6F1D2B60, 0xD5A0, 0x11CF, [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00]);
const GUID_SYS_KEYBOARD: Guid =
    guid(0x6F1D2B61, 0xD5A0, 0x11CF, [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00]);
const IID_IDIRECTINPUTDEVICE2A: Guid =
    guid(0x5944E682, 0xC92E, 0x11CF, [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00]);
const IID_IDIRECTINPUTDEVICE2W: Guid =
    guid(0x5944E683, 0xC92E, 0x11CF, [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00]);
const IID_IDIRECTINPUT8A: Guid =
    guid(0xBF798030, 0x483A, 0x4DA2, [0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00]);
const IID_IDIRECTINPUT8W: Guid =
    guid(0xBF798031, 0x483A, 0x4DA2, [0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00]);

type DirectInputCreateFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut c_void) -> i32;
type DirectInput8CreateFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const Guid,
    *mut *mut c_void,
    *mut c_void,
) -> i32;
type CreateDeviceFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void, *mut c_void) -> i32;
type QueryInterfaceFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
type GetCapsFn = unsafe extern "system" fn(*mut c_void, *mut DiDevCaps) -> i32;

type ThisFn = unsafe extern "system" fn(*mut c_void) -> i32;
type GetDeviceStateFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
type GetDeviceDataFn = unsafe extern "system" fn(*mut c_void, u32, *mut u8, *mut u32, u32) -> i32;
type SetCoopFn = unsafe extern "system" fn(*mut c_void, HWND, u32) -> i32;

/// DIDEVCAPS (DirectX 5+ layout, 44 bytes; the DX3 layout is the first 24 bytes).
#[repr(C)]
#[allow(dead_code)]
struct DiDevCaps {
    size: u32,
    flags: u32,
    dev_type: u32,
    axes: u32,
    buttons: u32,
    povs: u32,
    ff_sample_period: u32,
    ff_min_time_resolution: u32,
    firmware_revision: u32,
    hardware_revision: u32,
    ff_driver_version: u32,
}

static ACQUIRE: MultiSlot = MultiSlot::new();
static GET_DEVICE_STATE: MultiSlot = MultiSlot::new();
static GET_DEVICE_DATA: MultiSlot = MultiSlot::new();
static SET_COOPERATIVE_LEVEL: MultiSlot = MultiSlot::new();
static POLL: MultiSlot = MultiSlot::new();

static DINPUT_DONE: AtomicBool = AtomicBool::new(false);
static DINPUT8_DONE: AtomicBool = AtomicBool::new(false);

// --- vtable helpers ----------------------------------------------------------------------------

unsafe fn method(obj: *mut c_void, idx: usize) -> usize {
    unsafe {
        let vtbl = *(obj as *const *const usize);
        *vtbl.add(idx)
    }
}

unsafe fn call_release(obj: *mut c_void) {
    if !obj.is_null() {
        unsafe {
            let f: ReleaseFn = std::mem::transmute::<usize, ReleaseFn>(method(obj, IDX_RELEASE));
            f(obj);
        }
    }
}

// --- device kind cache -------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DevKind {
    Mouse,
    Keyboard,
    Other,
}

static KINDS: Mutex<Vec<(usize, DevKind)>> = Mutex::new(Vec::new());

/// Mouse / keyboard / other, from GetCapabilities().dwDevType (cached per device pointer).
unsafe fn device_kind(this: *mut c_void) -> DevKind {
    let key = this as usize;
    if let Some(k) = KINDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|e| e.0 == key)
        .map(|e| e.1)
    {
        return k;
    }
    let kind = unsafe {
        let f: GetCapsFn = std::mem::transmute::<usize, GetCapsFn>(method(this, IDX_GET_CAPABILITIES));
        let mut caps: DiDevCaps = std::mem::zeroed();
        caps.size = std::mem::size_of::<DiDevCaps>() as u32;
        let mut hr = f(this, &mut caps);
        if hr < 0 {
            caps = std::mem::zeroed();
            caps.size = 24;
            hr = f(this, &mut caps);
        }
        if hr < 0 {
            DevKind::Other
        } else {
            match caps.dev_type & 0xFF {
                0x02 | 0x12 => DevKind::Mouse,    // DIDEVTYPE_MOUSE / DI8DEVTYPE_MOUSE
                0x03 | 0x13 => DevKind::Keyboard, // DIDEVTYPE_KEYBOARD / DI8DEVTYPE_KEYBOARD
                _ => DevKind::Other,
            }
        }
    };
    let mut kinds = KINDS.lock().unwrap_or_else(|e| e.into_inner());
    if kinds.len() >= 64 {
        kinds.remove(0);
    }
    kinds.push((key, kind));
    log::info!("dinput: device {key:#x} is {kind:?}");
    kind
}

// --- installation ------------------------------------------------------------------------------

/// Loads dinput.dll and dinput8.dll (early injection, before the app does). A DLL that is
/// missing is skipped; the app then cannot use it either.
pub fn preload() {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryA;
    for dll in [&b"dinput.dll\0"[..], &b"dinput8.dll\0"[..]] {
        let m = unsafe { LoadLibraryA(dll.as_ptr()) };
        let name = String::from_utf8_lossy(&dll[..dll.len() - 1]);
        if m.is_null() {
            log::warn!("early: {name} not loaded ({})", std::io::Error::last_os_error());
        } else {
            log::info!("early: {name} preloaded");
        }
    }
}

/// Hooks dinput.dll / dinput8.dll if they are loaded and not hooked yet. Cheap to call again.
pub fn install_loaded() {
    type HookFn = unsafe fn(HMODULE, bool) -> Result<(), String>;
    let dlls: [(&AtomicBool, &[u8], &str, HookFn); 2] = [
        (&DINPUT_DONE, b"dinput.dll\0", "dinput.dll", hook_dinput),
        (&DINPUT8_DONE, b"dinput8.dll\0", "dinput8.dll", hook_dinput8),
    ];
    for (done, file, dll, hook) in dlls {
        if done.load(Ordering::Acquire) {
            continue;
        }
        let m = hooks::loaded_module(file);
        if m.is_null() {
            continue;
        }
        done.store(true, Ordering::Release);
        for wide in [false, true] {
            let aw = if wide { "W" } else { "A" };
            match unsafe { hook(m, wide) } {
                Ok(()) => log::info!("{dll} ({aw}) hooked"),
                Err(e) => log::error!("{dll} ({aw}): {e}"),
            }
        }
    }
}

/// dinput.dll: DirectInputCreateA/W(…, 0x0700, …) → CreateDevice → QI IDirectInputDevice2.
unsafe fn hook_dinput(module: HMODULE, wide: bool) -> Result<(), String> {
    let name: &[u8] = if wide { b"DirectInputCreateW\0" } else { b"DirectInputCreateA\0" };
    let create = hooks::proc_addr(module, name);
    if create == 0 {
        return Err("DirectInputCreate not exported".into());
    }
    unsafe {
        let create: DirectInputCreateFn = std::mem::transmute::<usize, DirectInputCreateFn>(create);
        let mut di: *mut c_void = null_mut();
        let hr = create(GetModuleHandleW(null()) as *mut c_void, 0x0700, &mut di, null_mut());
        if hr < 0 || di.is_null() {
            return Err(format!("DirectInputCreate failed: {hr:#x}"));
        }
        let iid = if wide { &IID_IDIRECTINPUTDEVICE2W } else { &IID_IDIRECTINPUTDEVICE2A };
        let label = if wide { "dinput W" } else { "dinput A" };
        let r = hook_devices(di, Some(iid), label);
        call_release(di);
        r
    }
}

/// dinput8.dll: DirectInput8Create(…, 0x0800, IID_IDirectInput8A/W, …) → CreateDevice.
unsafe fn hook_dinput8(module: HMODULE, wide: bool) -> Result<(), String> {
    let create = hooks::proc_addr(module, b"DirectInput8Create\0");
    if create == 0 {
        return Err("DirectInput8Create not exported".into());
    }
    unsafe {
        let create: DirectInput8CreateFn =
            std::mem::transmute::<usize, DirectInput8CreateFn>(create);
        let iid = if wide { &IID_IDIRECTINPUT8W } else { &IID_IDIRECTINPUT8A };
        let mut di: *mut c_void = null_mut();
        let hr = create(GetModuleHandleW(null()) as *mut c_void, 0x0800, iid, &mut di, null_mut());
        if hr < 0 || di.is_null() {
            return Err(format!("DirectInput8Create failed: {hr:#x}"));
        }
        let label = if wide { "dinput8 W" } else { "dinput8 A" };
        let r = hook_devices(di, None, label);
        call_release(di);
        r
    }
}

/// Creates throw-away mouse + keyboard devices on `di` and hooks their methods.
/// `device2_iid`: interface to QI for (to reach Poll) — None when the device already is
/// IDirectInputDevice8.
unsafe fn hook_devices(di: *mut c_void, device2_iid: Option<&Guid>, label: &str) -> Result<(), String> {
    let mut hooked = 0;
    unsafe {
        let create_device: CreateDeviceFn =
            std::mem::transmute::<usize, CreateDeviceFn>(method(di, IDX_CREATE_DEVICE));
        for (gname, g) in [("mouse", &GUID_SYS_MOUSE), ("keyboard", &GUID_SYS_KEYBOARD)] {
            let mut dev: *mut c_void = null_mut();
            let hr = create_device(di, g, &mut dev, null_mut());
            if hr < 0 || dev.is_null() {
                log::warn!("{label}: CreateDevice({gname}) failed: {hr:#x}");
                continue;
            }
            let mut dev2: *mut c_void = null_mut();
            let with_poll = match device2_iid {
                None => true,
                Some(iid) => {
                    let qi: QueryInterfaceFn = std::mem::transmute::<usize, QueryInterfaceFn>(
                        method(dev, IDX_QUERY_INTERFACE),
                    );
                    qi(dev, iid, &mut dev2) >= 0 && !dev2.is_null()
                }
            };
            let target = if dev2.is_null() { dev } else { dev2 };
            hook_vtable(target, with_poll, &format!("{label} {gname}"));
            hooked += 1;
            call_release(dev2);
            call_release(dev);
        }
    }
    if hooked == 0 { Err("no device could be created".into()) } else { Ok(()) }
}

/// The four slot instances of a generic hook, as addresses for `MultiSlot::install`.
macro_rules! detours {
    ($f:ident) => {
        [
            $f::<0> as *const () as usize,
            $f::<1> as *const () as usize,
            $f::<2> as *const () as usize,
            $f::<3> as *const () as usize,
        ]
    };
}

unsafe fn hook_vtable(dev: *mut c_void, with_poll: bool, label: &str) {
    unsafe {
        ACQUIRE.install(&format!("{label} Acquire"), method(dev, IDX_ACQUIRE), detours!(hk_acquire));
        GET_DEVICE_STATE.install(
            &format!("{label} GetDeviceState"),
            method(dev, IDX_GET_DEVICE_STATE),
            detours!(hk_get_device_state),
        );
        GET_DEVICE_DATA.install(
            &format!("{label} GetDeviceData"),
            method(dev, IDX_GET_DEVICE_DATA),
            detours!(hk_get_device_data),
        );
        SET_COOPERATIVE_LEVEL.install(
            &format!("{label} SetCooperativeLevel"),
            method(dev, IDX_SET_COOPERATIVE_LEVEL),
            detours!(hk_set_cooperative_level),
        );
        if with_poll {
            POLL.install(&format!("{label} Poll"), method(dev, IDX_POLL), detours!(hk_poll));
        }
    }
}

// --- hooks -------------------------------------------------------------------------------------

/// Acquire / Poll body: in bot mode a failure is reported as success.
fn ok_in_bot(tramp: &AtomicUsize, this: *mut c_void) -> i32 {
    let real = move || unsafe { orig::<ThisFn>(tramp)(this) };
    guard(real, move || {
        let hr = real();
        if hr < 0 && state::bot_active() { DI_OK } else { hr }
    })
}

extern "system" fn hk_acquire<const N: usize>(this: *mut c_void) -> i32 {
    ok_in_bot(&ACQUIRE.tramp[N], this)
}

extern "system" fn hk_poll<const N: usize>(this: *mut c_void) -> i32 {
    ok_in_bot(&POLL.tramp[N], this)
}

extern "system" fn hk_set_cooperative_level<const N: usize>(
    this: *mut c_void,
    hwnd: HWND,
    flags: u32,
) -> i32 {
    let real = move |f: u32| unsafe { orig::<SetCoopFn>(&SET_COOPERATIVE_LEVEL.tramp[N])(this, hwnd, f) };
    guard(
        move || real(flags),
        move || {
            if !state::force_background() {
                return real(flags);
            }
            let forced = (flags & !(DISCL_EXCLUSIVE | DISCL_FOREGROUND | DISCL_NOWINKEY))
                | DISCL_NONEXCLUSIVE
                | DISCL_BACKGROUND;
            let hr = real(forced);
            log::info!("dinput: SetCooperativeLevel {flags:#x} -> {forced:#x}: {hr:#x}");
            if hr < 0 { real(flags) } else { hr }
        },
    )
}

extern "system" fn hk_get_device_state<const N: usize>(
    this: *mut c_void,
    cb: u32,
    data: *mut c_void,
) -> i32 {
    let real = move || unsafe { orig::<GetDeviceStateFn>(&GET_DEVICE_STATE.tramp[N])(this, cb, data) };
    guard(real, move || {
        if !state::bot_active() || data.is_null() || cb == 0 {
            let hr = real();
            // The person has the game: follow its cursor with their real motion, so the agent
            // later continues from where they left it.
            if hr >= 0 && !data.is_null() && cb >= 8 && unsafe { device_kind(this) } == DevKind::Mouse {
                let b = data as *mut u8;
                let (mut dx, mut dy) =
                    unsafe { ((b as *const i32).read_unaligned(), (b.add(4) as *const i32).read_unaligned()) };
                // With `map`, the game's cursor follows the person's real pointer exactly (one
                // cursor on screen), instead of the raw motion that drifts away from it.
                if let Some((x, y, cw, ch)) = crate::cursor::real_cursor_in_client() {
                    if let Some((fx, fy)) = state::lock().follow_motion(x, y, cw, ch) {
                        (dx, dy) = (fx, fy);
                        unsafe {
                            (b as *mut i32).write_unaligned(dx);
                            (b.add(4) as *mut i32).write_unaligned(dy);
                        }
                    }
                }
                if dx != 0 || dy != 0 {
                    state::lock().track_real(dx, dy);
                }
            }
            return hr;
        }
        let kind = unsafe { device_kind(this) };
        let buf = data as *mut u8;
        match kind {
            DevKind::Mouse => {
                // A relative mouse keeps adding up real motion until it is read. Read (and drop)
                // it here, or everything the person did while the agent had the game would
                // surface at once when they take it back, and the cursor would jump.
                let mut scratch = [0u8; 64];
                let n = (cb as usize).min(scratch.len()) as u32;
                let _ = unsafe { orig::<GetDeviceStateFn>(&GET_DEVICE_STATE.tramp[N])(this, n, scratch.as_mut_ptr().cast()) };
                let (dx, dy, dz, buttons) = {
                    let mut s = state::lock();
                    s.di_reads = s.di_reads.wrapping_add(1);
                    let (dx, dy) = s.take_di_delta();
                    let dz = s.take_di_wheel();
                    (dx, dy, dz, s.buttons)
                };
                unsafe {
                    std::ptr::write_bytes(buf, 0, cb as usize);
                    // DIMOUSESTATE(2): lX, lY, lZ, rgbButtons[4 or 8]
                    if cb >= 8 {
                        (buf as *mut i32).write_unaligned(dx);
                        (buf.add(4) as *mut i32).write_unaligned(dy);
                    }
                    if cb >= 12 {
                        (buf.add(8) as *mut i32).write_unaligned(dz);
                    }
                    for i in 0..3usize {
                        if 12 + i < cb as usize && buttons & (1 << i) != 0 {
                            *buf.add(12 + i) = 0x80;
                        }
                    }
                }
                DI_OK
            }
            DevKind::Keyboard => {
                let table = state::lock().dik;
                unsafe {
                    std::ptr::write_bytes(buf, 0, cb as usize);
                    let n = (cb as usize).min(256);
                    std::ptr::copy_nonoverlapping(table.as_ptr(), buf, n);
                }
                DI_OK
            }
            DevKind::Other => real(),
        }
    })
}

extern "system" fn hk_get_device_data<const N: usize>(
    this: *mut c_void,
    cb_object: u32,
    rgdod: *mut u8,
    in_out: *mut u32,
    flags: u32,
) -> i32 {
    let tramp = &GET_DEVICE_DATA.tramp[N];
    let real = move || unsafe { orig::<GetDeviceDataFn>(tramp)(this, cb_object, rgdod, in_out, flags) };
    guard(real, move || {
        if !state::bot_active() || in_out.is_null() {
            let hr = real();
            if hr >= 0 && flags & DIGDD_PEEK == 0 && !rgdod.is_null() && !in_out.is_null() && cb_object >= 16
                && unsafe { device_kind(this) } == DevKind::Mouse
            {
                // Same as GetDeviceState: follow the person's pointer (with `map`) or their motion.
                let follow = crate::cursor::real_cursor_in_client()
                    .and_then(|(x, y, cw, ch)| state::lock().follow_motion(x, y, cw, ch));
                let (mut dx, mut dy) = (0i32, 0i32);
                let (mut put_x, mut put_y) = (false, false);
                unsafe {
                    for i in 0..*in_out as usize {
                        let rec = rgdod.add(i * cb_object as usize) as *mut u32;
                        let (ofs, data) = (rec.read_unaligned(), rec.add(1).read_unaligned() as i32);
                        let (axis_dx, put, want) = match ofs {
                            state::DIMOFS_X => (&mut dx, &mut put_x, follow.map(|f| f.0)),
                            state::DIMOFS_Y => (&mut dy, &mut put_y, follow.map(|f| f.1)),
                            _ => continue,
                        };
                        match want {
                            // The whole follow motion rides on the first record of each axis.
                            Some(w) => {
                                let v = if *put { 0 } else { w };
                                *put = true;
                                rec.add(1).write_unaligned(v as u32);
                                *axis_dx = axis_dx.saturating_add(v);
                            }
                            None => *axis_dx = axis_dx.saturating_add(data),
                        }
                    }
                }
                if dx != 0 || dy != 0 {
                    state::lock().track_real(dx, dy);
                }
            }
            return hr;
        }
        let kind = unsafe { device_kind(this) };
        if kind == DevKind::Other {
            return real();
        }
        let peek = flags & DIGDD_PEEK != 0;
        if kind == DevKind::Mouse && !peek {
            let mut s = state::lock();
            s.di_reads = s.di_reads.wrapping_add(1);
        }
        unsafe {
            if !rgdod.is_null() && (cb_object as usize) < 16 {
                return DIERR_INVALIDPARAM;
            }
            // Drain the real buffer so stale real input does not surface later.
            if !peek {
                let mut n = INFINITE;
                let _ = orig::<GetDeviceDataFn>(tramp)(this, cb_object, null_mut(), &mut n, 0);
            }
            let want = *in_out;
            let max = if want == INFINITE { usize::MAX } else { want as usize };
            let events = state::lock().take_di_events(kind == DevKind::Mouse, max, peek);
            if !rgdod.is_null() {
                for (i, e) in events.iter().enumerate() {
                    let rec = rgdod.add(i * cb_object as usize);
                    std::ptr::write_bytes(rec, 0, cb_object as usize);
                    let p = rec as *mut u32;
                    p.write_unaligned(e.ofs);
                    p.add(1).write_unaligned(e.data);
                    p.add(2).write_unaligned(e.time);
                    p.add(3).write_unaligned(e.seq);
                }
            }
            *in_out = events.len() as u32;
        }
        DI_OK
    })
}
