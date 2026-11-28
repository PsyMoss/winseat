//! DirectInput 8 keyboard + mouse, the way an old game uses it: foreground/non-exclusive
//! cooperative level (the Winseat hook is expected to force background), buffered data
//! (DIPROP_BUFFERSIZE 64) and GetDeviceState, polled from the 60 Hz timer.
//!
//! dinput8.dll is loaded at run time and driven through hand-written COM vtables; the data
//! formats (c_dfDIKeyboard / c_dfDIMouse live in dinput8.lib, not in the DLL) are built here.
//!
//! IDirectInput8W vtable: 0 QueryInterface, 1 AddRef, 2 Release, 3 CreateDevice, ...
//! IDirectInputDevice8W vtable: 0 QueryInterface, 1 AddRef, 2 Release, 3 GetCapabilities,
//! 4 EnumObjects, 5 GetProperty, 6 SetProperty, 7 Acquire, 8 Unacquire, 9 GetDeviceState,
//! 10 GetDeviceData, 11 SetDataFormat, 12 SetEventNotification, 13 SetCooperativeLevel, ...

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

use crate::out::{Rec, hr};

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

const DI_SUFFIX: [u8; 8] = [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00];

static IID_IDIRECTINPUT8W: Guid =
    guid(0xBF798031, 0x483A, 0x4DA2, [0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00]);
static GUID_SYS_MOUSE: Guid = guid(0x6F1D2B60, 0xD5A0, 0x11CF, DI_SUFFIX);
static GUID_SYS_KEYBOARD: Guid = guid(0x6F1D2B61, 0xD5A0, 0x11CF, DI_SUFFIX);
static GUID_X_AXIS: Guid = guid(0xA36D02E0, 0xC9F3, 0x11CF, DI_SUFFIX);
static GUID_Y_AXIS: Guid = guid(0xA36D02E1, 0xC9F3, 0x11CF, DI_SUFFIX);
static GUID_Z_AXIS: Guid = guid(0xA36D02E2, 0xC9F3, 0x11CF, DI_SUFFIX);
static GUID_KEY: Guid = guid(0x55728220, 0xD33C, 0x11CF, DI_SUFFIX);

const DIRECTINPUT_VERSION: u32 = 0x0800;
const DISCL_NONEXCLUSIVE: u32 = 0x02;
const DISCL_FOREGROUND: u32 = 0x04;
const DIDF_RELAXIS: u32 = 0x02;
const DIDFT_AXIS: u32 = 0x03;
const DIDFT_BUTTON: u32 = 0x0C;
const DIDFT_ANYINSTANCE: u32 = 0x00FF_FF00;
const DIDFT_OPTIONAL: u32 = 0x8000_0000;
const DIPH_DEVICE: u32 = 0;
/// DIPROP_BUFFERSIZE = MAKEDIPROP(1): the "GUID pointer" is the integer 1.
const DIPROP_BUFFERSIZE: usize = 1;
const BUFFER_SIZE: u32 = 64;

const IDX_CREATE_DEVICE: usize = 3;
const IDX_SET_PROPERTY: usize = 6;
const IDX_ACQUIRE: usize = 7;
const IDX_UNACQUIRE: usize = 8;
const IDX_GET_DEVICE_STATE: usize = 9;
const IDX_GET_DEVICE_DATA: usize = 10;
const IDX_SET_DATA_FORMAT: usize = 11;
const IDX_SET_COOPERATIVE_LEVEL: usize = 13;

/// DIOBJECTDATAFORMAT.
#[repr(C)]
#[allow(dead_code)]
struct ObjFmt {
    guid: *const Guid,
    ofs: u32,
    ty: u32,
    flags: u32,
}

/// DIDATAFORMAT.
#[repr(C)]
#[allow(dead_code)]
struct DataFmt {
    size: u32,
    obj_size: u32,
    flags: u32,
    data_size: u32,
    num_objs: u32,
    objs: *const ObjFmt,
}

/// DIPROPDWORD (DIPROPHEADER + dwData).
#[repr(C)]
#[allow(dead_code)]
struct PropDword {
    size: u32,
    header_size: u32,
    obj: u32,
    how: u32,
    data: u32,
}

/// DIDEVICEOBJECTDATA (DirectInput 8 layout: uAppData is UINT_PTR).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct ObjData {
    ofs: u32,
    data: u32,
    time: u32,
    seq: u32,
    app: usize,
}

type Create8Fn =
    unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void, *mut c_void) -> i32;
type CreateDeviceFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void, *mut c_void) -> i32;
type ThisFn = unsafe extern "system" fn(*mut c_void) -> i32;
type SetPropertyFn = unsafe extern "system" fn(*mut c_void, *const Guid, *const PropDword) -> i32;
type SetDataFormatFn = unsafe extern "system" fn(*mut c_void, *const DataFmt) -> i32;
type SetCoopFn = unsafe extern "system" fn(*mut c_void, HWND, u32) -> i32;
type GetDeviceStateFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
type GetDeviceDataFn = unsafe extern "system" fn(*mut c_void, u32, *mut ObjData, *mut u32, u32) -> i32;

/// Method `idx` of COM object `obj` as fn pointer type `F`.
///
/// # Safety
/// `obj` must be a live COM object whose vtable has a method of type `F` at `idx`.
unsafe fn method<F: Copy>(obj: *mut c_void, idx: usize) -> F {
    unsafe {
        let vtbl = *(obj as *const *const usize);
        let addr = *vtbl.add(idx);
        std::mem::transmute_copy::<usize, F>(&addr)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Keyboard,
    Mouse,
}

struct Device {
    kind: Kind,
    ptr: *mut c_void,
    /// Kept alive for the device's lifetime (DirectInput reads it in SetDataFormat).
    _objs: Vec<ObjFmt>,
    keys: [u8; 256],
    buttons: [u8; 4],
    /// Last failing HRESULT per call (0 = last call succeeded), to log changes only.
    err_state: i32,
    err_data: i32,
    last_acquire_try: Option<Instant>,
    last_coop_try: Option<Instant>,
    last_fix: (i32, i32, i32),
}

pub struct DInput {
    _di: *mut c_void,
    devices: Vec<Device>,
}

fn data_format(kind: Kind) -> (Vec<ObjFmt>, u32) {
    match kind {
        // c_dfDIKeyboard: 256 optional buttons, one byte each.
        Kind::Keyboard => {
            let objs = (0..256u32)
                .map(|i| ObjFmt {
                    guid: &GUID_KEY,
                    ofs: i,
                    ty: DIDFT_OPTIONAL | DIDFT_BUTTON | (i << 8),
                    flags: 0,
                })
                .collect();
            (objs, 256)
        }
        // c_dfDIMouse: DIMOUSESTATE {lX, lY, lZ, rgbButtons[4]}.
        Kind::Mouse => {
            let axis = |g: &'static Guid, ofs: u32, opt: u32| ObjFmt {
                guid: g,
                ofs,
                ty: DIDFT_AXIS | DIDFT_ANYINSTANCE | opt,
                flags: 0,
            };
            let button = |ofs: u32, opt: u32| ObjFmt {
                guid: null(),
                ofs,
                ty: DIDFT_BUTTON | DIDFT_ANYINSTANCE | opt,
                flags: 0,
            };
            let objs = vec![
                axis(&GUID_X_AXIS, 0, 0),
                axis(&GUID_Y_AXIS, 4, 0),
                axis(&GUID_Z_AXIS, 8, DIDFT_OPTIONAL),
                button(12, 0),
                button(13, 0),
                button(14, DIDFT_OPTIONAL),
                button(15, DIDFT_OPTIONAL),
            ];
            (objs, 16)
        }
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Keyboard => "kbd",
        Kind::Mouse => "mouse",
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Creates DirectInput 8 and both devices; every step is logged. None if dinput8 is missing.
pub fn init(hwnd: HWND) -> Option<DInput> {
    let name = wide("dinput8.dll");
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        Rec::new("di").str("what", "init").str("error", "dinput8.dll not loaded").emit();
        return None;
    }
    let Some(create) = (unsafe { GetProcAddress(module, b"DirectInput8Create\0".as_ptr()) }) else {
        Rec::new("di").str("what", "init").str("error", "DirectInput8Create not exported").emit();
        return None;
    };
    let create: Create8Fn = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Create8Fn>(create) };
    let mut di: *mut c_void = null_mut();
    let h = unsafe {
        create(GetModuleHandleW(null()) as *mut c_void, DIRECTINPUT_VERSION, &IID_IDIRECTINPUT8W, &mut di, null_mut())
    };
    Rec::new("di").str("what", "init").str("step", "DirectInput8Create").str("hr", &hr(h)).emit();
    if h < 0 || di.is_null() {
        return None;
    }
    let mut devices = Vec::new();
    for kind in [Kind::Keyboard, Kind::Mouse] {
        if let Some(d) = unsafe { create_device(di, hwnd, kind) } {
            devices.push(d);
        }
    }
    Some(DInput { _di: di, devices })
}

/// # Safety
/// `di` must be a live IDirectInput8W.
unsafe fn create_device(di: *mut c_void, hwnd: HWND, kind: Kind) -> Option<Device> {
    unsafe {
        let g = if kind == Kind::Keyboard { &GUID_SYS_KEYBOARD } else { &GUID_SYS_MOUSE };
        let mut dev: *mut c_void = null_mut();
        let h_create = method::<CreateDeviceFn>(di, IDX_CREATE_DEVICE)(di, g, &mut dev, null_mut());
        if h_create < 0 || dev.is_null() {
            Rec::new("di")
                .str("what", "init")
                .str("dev", kind_name(kind))
                .str("create", &hr(h_create))
                .emit();
            return None;
        }
        let (objs, data_size) = data_format(kind);
        let fmt = DataFmt {
            size: size_of::<DataFmt>() as u32,
            obj_size: size_of::<ObjFmt>() as u32,
            flags: DIDF_RELAXIS,
            data_size,
            num_objs: objs.len() as u32,
            objs: objs.as_ptr(),
        };
        let h_format = method::<SetDataFormatFn>(dev, IDX_SET_DATA_FORMAT)(dev, &fmt);
        let h_coop =
            method::<SetCoopFn>(dev, IDX_SET_COOPERATIVE_LEVEL)(dev, hwnd, DISCL_FOREGROUND | DISCL_NONEXCLUSIVE);
        let prop = PropDword {
            size: size_of::<PropDword>() as u32,
            header_size: 16,
            obj: 0,
            how: DIPH_DEVICE,
            data: BUFFER_SIZE,
        };
        let h_buf = method::<SetPropertyFn>(dev, IDX_SET_PROPERTY)(dev, DIPROP_BUFFERSIZE as *const Guid, &prop);
        let h_acq = method::<ThisFn>(dev, IDX_ACQUIRE)(dev);
        Rec::new("di")
            .str("what", "init")
            .str("dev", kind_name(kind))
            .str("create", &hr(h_create))
            .str("format", &hr(h_format))
            .str("coop", &hr(h_coop))
            .str("coop_flags", "foreground|nonexclusive")
            .str("bufsize", &hr(h_buf))
            .str("acquire", &hr(h_acq))
            .emit();
        Some(Device {
            kind,
            ptr: dev,
            _objs: objs,
            keys: [0; 256],
            buttons: [0; 4],
            err_state: 0,
            err_data: 0,
            last_acquire_try: None,
            last_coop_try: None,
            last_fix: (0, 0, 0),
        })
    }
}

impl DInput {
    /// One timer tick: drain buffered data, read the state, log changes, recover on errors.
    pub fn poll(&mut self, hwnd: HWND) {
        for d in &mut self.devices {
            d.poll(hwnd);
        }
    }
}

impl Device {
    fn poll(&mut self, hwnd: HWND) {
        let name = kind_name(self.kind);
        let h_data = self.read_data(name);
        let h_state = self.read_state(name);
        if h_data < 0 || h_state < 0 {
            self.recover(hwnd, name);
        }
    }

    fn log_err(name: &str, call: &str, last: &mut i32, h: i32) {
        let now = if h < 0 { h } else { 0 };
        if now != *last {
            if now < 0 {
                Rec::new("di").str("dev", name).str("what", "error").str("call", call).str("hr", &hr(h)).emit();
            } else {
                Rec::new("di").str("dev", name).str("what", "recovered").str("call", call).str("hr", &hr(h)).emit();
            }
            *last = now;
        }
    }

    /// GetDeviceData until the buffer is empty.
    fn read_data(&mut self, name: &str) -> i32 {
        let f: GetDeviceDataFn = unsafe { method(self.ptr, IDX_GET_DEVICE_DATA) };
        let mut buf = [ObjData { ofs: 0, data: 0, time: 0, seq: 0, app: 0 }; BUFFER_SIZE as usize];
        let mut h = 0;
        for _ in 0..8 {
            let mut n: u32 = BUFFER_SIZE;
            h = unsafe { f(self.ptr, size_of::<ObjData>() as u32, buf.as_mut_ptr(), &mut n, 0) };
            if h < 0 {
                break;
            }
            if h == 1 {
                // DI_BUFFEROVERFLOW
                Rec::new("di").str("dev", name).str("what", "overflow").emit();
            }
            let n = (n as usize).min(buf.len());
            for e in &buf[..n] {
                Rec::new("di")
                    .str("dev", name)
                    .str("what", "data")
                    .uint("ofs", e.ofs as u64)
                    .uint("data", e.data as u64)
                    .int("data_i", e.data as i32 as i64)
                    .uint("seq", e.seq as u64)
                    .uint("time", e.time as u64)
                    .emit();
            }
            if n < buf.len() {
                break;
            }
        }
        Self::log_err(name, "GetDeviceData", &mut self.err_data, h);
        h
    }

    fn read_state(&mut self, name: &str) -> i32 {
        let f: GetDeviceStateFn = unsafe { method(self.ptr, IDX_GET_DEVICE_STATE) };
        let h = match self.kind {
            Kind::Keyboard => {
                let mut keys = [0u8; 256];
                let h = unsafe { f(self.ptr, 256, keys.as_mut_ptr() as *mut c_void) };
                if h >= 0 {
                    for (i, (&now, prev)) in keys.iter().zip(self.keys.iter_mut()).enumerate() {
                        if (now & 0x80) != (*prev & 0x80) {
                            Rec::new("di")
                                .str("dev", name)
                                .str("what", "state")
                                .uint("dik", i as u64)
                                .boolean("down", now & 0x80 != 0)
                                .emit();
                        }
                        *prev = now;
                    }
                }
                h
            }
            Kind::Mouse => {
                // DIMOUSESTATE: lX, lY, lZ (i32), rgbButtons[4].
                let mut st = [0u8; 16];
                let h = unsafe { f(self.ptr, 16, st.as_mut_ptr() as *mut c_void) };
                if h >= 0 {
                    let rd = |o: usize| i32::from_le_bytes([st[o], st[o + 1], st[o + 2], st[o + 3]]);
                    let (lx, ly, lz) = (rd(0), rd(4), rd(8));
                    let mut buttons = [0u8; 4];
                    for (i, b) in buttons.iter_mut().enumerate() {
                        *b = st[12 + i] & 0x80;
                    }
                    if lx != 0 || ly != 0 || lz != 0 || buttons != self.buttons {
                        let b: Vec<u64> = buttons.iter().map(|&b| (b != 0) as u64).collect();
                        Rec::new("di")
                            .str("dev", name)
                            .str("what", "state")
                            .int("lx", lx as i64)
                            .int("ly", ly as i64)
                            .int("lz", lz as i64)
                            .uints("buttons", &b)
                            .emit();
                        self.buttons = buttons;
                    }
                }
                h
            }
        };
        Self::log_err(name, "GetDeviceState", &mut self.err_state, h);
        h
    }

    /// Not acquired / input lost: Acquire again (4x per second). If that keeps failing
    /// (foreground level while not foreground), redo SetCooperativeLevel once per second with
    /// the original foreground flags — after injection the hook turns it into background.
    fn recover(&mut self, hwnd: HWND, name: &str) {
        let now = Instant::now();
        let due = |t: Option<Instant>, every: Duration| t.is_none_or(|t| now.duration_since(t) >= every);
        if !due(self.last_acquire_try, Duration::from_millis(250)) {
            return;
        }
        self.last_acquire_try = Some(now);
        let h_acq = unsafe { method::<ThisFn>(self.ptr, IDX_ACQUIRE)(self.ptr) };
        if h_acq >= 0 || !due(self.last_coop_try, Duration::from_secs(1)) {
            return;
        }
        self.last_coop_try = Some(now);
        let fix = unsafe {
            method::<ThisFn>(self.ptr, IDX_UNACQUIRE)(self.ptr);
            let h_coop = method::<SetCoopFn>(self.ptr, IDX_SET_COOPERATIVE_LEVEL)(
                self.ptr,
                hwnd,
                DISCL_FOREGROUND | DISCL_NONEXCLUSIVE,
            );
            let h_acq2 = method::<ThisFn>(self.ptr, IDX_ACQUIRE)(self.ptr);
            (h_acq, h_coop, h_acq2)
        };
        if fix != self.last_fix {
            Rec::new("di")
                .str("dev", name)
                .str("what", "reacquire")
                .str("acquire", &hr(fix.0))
                .str("coop", &hr(fix.1))
                .str("acquire_after_coop", &hr(fix.2))
                .emit();
            self.last_fix = fix;
        }
    }
}
