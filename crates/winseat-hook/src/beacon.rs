//! The beacon: Winseat does not hide. A small named shared-memory block says, once a second,
//! "this process is driven by Winseat; its input may be synthetic". A game, a launcher or an
//! anti-cheat can open it (read only) and decide what to do; nothing is sent to the app's windows,
//! so the beacon cannot disturb it. Format in SPEC.md ("Beacon").
//!
//! `Local\WinseatSynthetic-<pid>`, 32 bytes, little endian:
//!   0  u32  magic "WSYN"
//!   4  u32  version (1)
//!   8  u32  flags: bit 0 = the agent drives the app right now (virtual input), bit 1 = the
//!           hook is attached (0 after `detach`)
//!  12  u32  pid of the app
//!  16  u64  GetTickCount64 at the last beat (ms)
//!  24  u64  number of beats since the hook loaded

use std::ptr::null;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

use crate::state;

const SIZE: usize = 32;
const MAGIC: u32 = u32::from_le_bytes(*b"WSYN");
const VERSION: u32 = 1;
pub const FLAG_AGENT: u32 = 1;
pub const FLAG_ATTACHED: u32 = 2;

/// The mapped block (0 until it exists); the mapping handle is kept open for the process's life.
static VIEW: AtomicUsize = AtomicUsize::new(0);
static BEATS: AtomicUsize = AtomicUsize::new(0);

/// `Local\WinseatSynthetic-<pid>` as UTF-16.
fn name(pid: u32) -> Vec<u16> {
    format!("Local\\WinseatSynthetic-{pid}").encode_utf16().chain(std::iter::once(0)).collect()
}

/// Creates the block (once). A failure is logged and the beacon stays off: it is a courtesy,
/// never a reason to disturb the app.
fn open() -> usize {
    let v = VIEW.load(Ordering::Acquire);
    if v != 0 {
        return v;
    }
    let pid = std::process::id();
    unsafe {
        let h = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, SIZE as u32, name(pid).as_ptr());
        if h.is_null() {
            log::warn!("beacon: CreateFileMappingW failed: {}", std::io::Error::last_os_error());
            return 0;
        }
        let p = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
        if p == 0 {
            log::warn!("beacon: MapViewOfFile failed: {}", std::io::Error::last_os_error());
            return 0;
        }
        let b = p as *mut u8;
        (b as *mut u32).write_unaligned(MAGIC);
        (b.add(4) as *mut u32).write_unaligned(VERSION);
        (b.add(12) as *mut u32).write_unaligned(pid);
        VIEW.store(p, Ordering::Release);
        log::info!("beacon: Local\\WinseatSynthetic-{pid} ready");
        p
    }
}

/// One heartbeat: refresh flags, time and counter.
pub fn beat() {
    let p = open();
    if p == 0 {
        return;
    }
    let (agent, attached) = {
        let s = state::lock();
        (s.is_bot(), !s.detached)
    };
    let flags = if agent { FLAG_AGENT } else { 0 } | if attached { FLAG_ATTACHED } else { 0 };
    let n = BEATS.fetch_add(1, Ordering::AcqRel) as u64 + 1;
    unsafe {
        let b = p as *mut u8;
        (b.add(8) as *mut u32).write_unaligned(flags);
        (b.add(16) as *mut u64).write_unaligned(GetTickCount64());
        (b.add(24) as *mut u64).write_unaligned(n);
    }
}
