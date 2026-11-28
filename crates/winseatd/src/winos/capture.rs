//! Window pictures without focusing the window: `PrintWindow(PW_RENDERFULLCONTENT)` renders the
//! whole window into our own memory DIB, then the client area is cut out. Nothing here calls
//! SetForegroundWindow, ShowWindow, SetWindowPos or anything else that changes focus/z-order.

use std::ffi::c_void;
use std::ptr::null_mut;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HGDIOBJ, SelectObject,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, IsIconic};

use crate::capture::RgbImage;
use crate::error::{Code, coded};
use crate::winutil::{as_hwnd, is_window};

/// Ask DWM for the composed content (works for DirectX/OpenGL windows too). Not in older SDK
/// headers, hence the literal.
const PW_RENDERFULLCONTENT: u32 = 2;
/// Refuse absurd sizes instead of allocating gigabytes.
const MAX_SIDE: i32 = 16_384;

/// Picture of the client area of `hwnd`, without focusing or moving the window.
pub fn capture_client(hwnd: usize) -> Result<RgbImage> {
    if !is_window(hwnd) {
        return Err(coded(Code::NoWindow, format!("window {hwnd:#x} no longer exists")));
    }
    let h = as_hwnd(hwnd);
    unsafe {
        if IsIconic(h) != 0 {
            return Err(coded(
                Code::Unsupported,
                format!("window {hwnd:#x} is minimized; PrintWindow cannot render it (restore it, focus is not needed)"),
            ));
        }
        let mut wr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut cr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        if GetWindowRect(h, &mut wr) == 0 || GetClientRect(h, &mut cr) == 0 || ClientToScreen(h, &mut origin) == 0 {
            bail!("cannot read the geometry of window {hwnd:#x}: {}", std::io::Error::last_os_error());
        }
        let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
        let (cw, ch) = (cr.right - cr.left, cr.bottom - cr.top);
        if ww <= 0 || wh <= 0 || cw <= 0 || ch <= 0 {
            bail!("window {hwnd:#x} has an empty client area ({cw}x{ch})");
        }
        if ww > MAX_SIDE || wh > MAX_SIDE {
            bail!("window {hwnd:#x} is too large ({ww}x{wh})");
        }
        // Client-area origin inside the window bitmap.
        let (ox, oy) = (origin.x - wr.left, origin.y - wr.top);

        let hdc = CreateCompatibleDC(null_mut());
        if hdc as usize == 0 {
            bail!("CreateCompatibleDC failed");
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = ww;
        bmi.bmiHeader.biHeight = -wh; // top-down rows
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = 0; // BI_RGB
        let mut bits: *mut c_void = null_mut();
        let hbm = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if hbm as usize == 0 || bits.is_null() {
            DeleteDC(hdc);
            bail!("CreateDIBSection {ww}x{wh} failed");
        }
        let old = SelectObject(hdc, hbm as HGDIOBJ);
        let printed = PrintWindow(h, hdc, PW_RENDERFULLCONTENT) != 0;
        GdiFlush();
        let result: Result<RgbImage> = if printed {
            // SAFETY: the DIB section holds ww*wh 32-bit pixels and stays alive until DeleteObject.
            let src = std::slice::from_raw_parts(bits as *const u8, (ww as usize) * (wh as usize) * 4);
            Ok(crop_bgra(src, ww as u32, wh as u32, ox, oy, cw as u32, ch as u32))
        } else {
            Err(std::io::Error::last_os_error()).context("PrintWindow failed")
        };
        SelectObject(hdc, old);
        DeleteObject(hbm as HGDIOBJ);
        DeleteDC(hdc);
        result
    }
}

/// Cut a `cw`x`ch` rectangle at (`ox`,`oy`) out of a top-down BGRA bitmap into RGB. Pixels
/// outside the source are black.
pub fn crop_bgra(src: &[u8], sw: u32, sh: u32, ox: i32, oy: i32, cw: u32, ch: u32) -> RgbImage {
    let mut data = vec![0u8; cw as usize * ch as usize * 3];
    for y in 0..ch as i64 {
        let sy = oy as i64 + y;
        if sy < 0 || sy >= sh as i64 {
            continue;
        }
        for x in 0..cw as i64 {
            let sx = ox as i64 + x;
            if sx < 0 || sx >= sw as i64 {
                continue;
            }
            let s = ((sy as usize) * sw as usize + sx as usize) * 4;
            let d = ((y as usize) * cw as usize + x as usize) * 3;
            data[d] = src[s + 2];
            data[d + 1] = src[s + 1];
            data[d + 2] = src[s];
        }
    }
    RgbImage { width: cw, height: ch, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_converts_bgra_and_pads_black() {
        // 2x1 source: blue, red (BGRA)
        let src = [255, 0, 0, 255, 0, 0, 255, 255];
        let img = crop_bgra(&src, 2, 1, 1, 0, 2, 1);
        assert_eq!(img.data, vec![255, 0, 0, 0, 0, 0]); // red, then outside => black
    }
}
