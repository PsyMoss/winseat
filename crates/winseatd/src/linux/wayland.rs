//! A tiny std-only Wayland client owning one persistent `zwlr_virtual_pointer_v1` per seat.
//! Persistent (unlike `wlrctl`, one device per run) so drags and held buttons work and the seat
//! keeps its pointer capability. Wire format: wayland.freedesktop.org/docs/html/ch04.html;
//! no file descriptors are ever passed.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MANAGER_IFACE: &str = "zwlr_virtual_pointer_manager_v1";

const DISPLAY: u32 = 1;
// wl_display
const DISPLAY_SYNC: u16 = 0;
const DISPLAY_GET_REGISTRY: u16 = 1;
const DISPLAY_ERROR: u16 = 0;
// wl_registry
const REGISTRY_BIND: u16 = 0;
const REGISTRY_GLOBAL: u16 = 0;
// wl_callback
const CALLBACK_DONE: u16 = 0;
// zwlr_virtual_pointer_manager_v1
const MANAGER_CREATE_VIRTUAL_POINTER: u16 = 0;
// zwlr_virtual_pointer_v1 (all version 1)
const PTR_MOTION_ABSOLUTE: u16 = 1;
const PTR_BUTTON: u16 = 2;
const PTR_FRAME: u16 = 4;
const PTR_AXIS_SOURCE: u16 = 5;
const PTR_AXIS_DISCRETE: u16 = 7;
const PTR_DESTROY: u16 = 8;

/// wl_pointer.axis_source.wheel
const AXIS_SOURCE_WHEEL: u32 = 0;
/// Axis units per wheel notch (what libinput reports for one click of a mouse wheel).
const AXIS_PER_NOTCH: f64 = 15.0;

/// Linux input event codes (linux/input-event-codes.h).
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

/// Arguments of one request.
#[derive(Default)]
pub struct Msg(Vec<u8>);

impl Msg {
    pub fn uint(mut self, v: u32) -> Msg {
        self.0.extend_from_slice(&v.to_ne_bytes());
        self
    }

    pub fn int(self, v: i32) -> Msg {
        self.uint(v as u32)
    }

    /// 24.8 fixed point.
    pub fn fixed(self, v: f64) -> Msg {
        self.int((v * 256.0).round() as i32)
    }

    pub fn string(mut self, s: &str) -> Msg {
        self = self.uint(s.len() as u32 + 1);
        self.0.extend_from_slice(s.as_bytes());
        self.0.push(0);
        while self.0.len() % 4 != 0 {
            self.0.push(0);
        }
        self
    }

    /// The whole message: header + arguments.
    pub fn encode(&self, object: u32, opcode: u16) -> Vec<u8> {
        let size = 8 + self.0.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&object.to_ne_bytes());
        out.extend_from_slice(&(((size as u32) << 16) | opcode as u32).to_ne_bytes());
        out.extend_from_slice(&self.0);
        out
    }
}

/// Reader over an event's arguments.
pub struct Body<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Body<'a> {
    pub fn new(data: &'a [u8]) -> Body<'a> {
        Body { data, pos: 0 }
    }

    pub fn uint(&mut self) -> Result<u32> {
        let b = self.data.get(self.pos..self.pos + 4).ok_or_else(|| anyhow!("short Wayland event"))?;
        self.pos += 4;
        Ok(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn string(&mut self) -> Result<String> {
        let len = self.uint()? as usize;
        if len == 0 {
            return Ok(String::new());
        }
        let b = self.data.get(self.pos..self.pos + len).ok_or_else(|| anyhow!("short Wayland string"))?;
        self.pos += len.div_ceil(4) * 4;
        let b = b.strip_suffix(&[0u8]).unwrap_or(b);
        Ok(String::from_utf8_lossy(b).into_owned())
    }
}

/// One persistent virtual pointer on a seat. Coordinates are output pixels; the seat has one
/// output of `width` x `height` at 0,0 (the app, fullscreen).
pub struct VPointer {
    sock: UnixStream,
    next_id: u32,
    pointer: u32,
    start: Instant,
    width: u32,
    height: u32,
}

impl VPointer {
    /// Connect to the compositor socket at `socket` and create the virtual pointer.
    pub fn connect(socket: &Path, width: u32, height: u32) -> Result<VPointer> {
        let sock = UnixStream::connect(socket).with_context(|| format!("cannot connect to {}", socket.display()))?;
        sock.set_read_timeout(Some(IO_TIMEOUT))?;
        sock.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut vp = VPointer { sock, next_id: 2, pointer: 0, start: Instant::now(), width, height };
        let registry = vp.alloc();
        vp.send(DISPLAY, DISPLAY_GET_REGISTRY, Msg::default().uint(registry))?;
        let mut manager_name = None;
        vp.roundtrip(|object, opcode, body| {
            if object == registry && opcode == REGISTRY_GLOBAL {
                let name = body.uint()?;
                let iface = body.string()?;
                if iface == MANAGER_IFACE {
                    manager_name = Some(name);
                }
            }
            Ok(())
        })?;
        let name = manager_name
            .ok_or_else(|| anyhow!("the compositor does not offer {MANAGER_IFACE} (sway/wlroots is needed)"))?;
        let manager = vp.alloc();
        vp.send(registry, REGISTRY_BIND, Msg::default().uint(name).string(MANAGER_IFACE).uint(1).uint(manager))?;
        let pointer = vp.alloc();
        // seat = null: the compositor's default seat (a headless sway has exactly one).
        vp.send(manager, MANAGER_CREATE_VIRTUAL_POINTER, Msg::default().uint(0).uint(pointer))?;
        vp.pointer = pointer;
        vp.roundtrip(|_, _, _| Ok(()))?;
        Ok(vp)
    }

    fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn time(&self) -> u32 {
        self.start.elapsed().as_millis() as u32
    }

    fn send(&mut self, object: u32, opcode: u16, msg: Msg) -> Result<()> {
        self.sock.write_all(&msg.encode(object, opcode)).context("writing to the seat's compositor")
    }

    /// `wl_display.sync` and read events until its callback is done; every other event goes to
    /// `on_event` (`wl_display.error` fails).
    fn roundtrip(&mut self, mut on_event: impl FnMut(u32, u16, &mut Body<'_>) -> Result<()>) -> Result<()> {
        let callback = self.alloc();
        self.send(DISPLAY, DISPLAY_SYNC, Msg::default().uint(callback))?;
        loop {
            let mut head = [0u8; 8];
            self.sock.read_exact(&mut head).context("reading from the seat's compositor")?;
            let object = u32::from_ne_bytes([head[0], head[1], head[2], head[3]]);
            let word = u32::from_ne_bytes([head[4], head[5], head[6], head[7]]);
            let (size, opcode) = ((word >> 16) as usize, (word & 0xffff) as u16);
            if size < 8 {
                bail!("bad Wayland message size {size}");
            }
            let mut data = vec![0u8; size - 8];
            self.sock.read_exact(&mut data).context("reading from the seat's compositor")?;
            let mut body = Body::new(&data);
            if object == DISPLAY && opcode == DISPLAY_ERROR {
                let id = body.uint()?;
                let code = body.uint()?;
                let message = body.string()?;
                bail!("compositor error on object {id} (code {code}): {message}");
            }
            if object == callback && opcode == CALLBACK_DONE {
                return Ok(());
            }
            on_event(object, opcode, &mut body)?;
        }
    }

    /// End a pointer frame and wait until the compositor has processed it.
    fn frame(&mut self) -> Result<()> {
        let p = self.pointer;
        self.send(p, PTR_FRAME, Msg::default())?;
        self.roundtrip(|_, _, _| Ok(()))
    }

    /// Absolute move to output pixel (x, y), clamped to the output.
    pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        let (x, y) = clamp_point(x, y, self.width, self.height);
        let (p, t, w, h) = (self.pointer, self.time(), self.width, self.height);
        self.send(p, PTR_MOTION_ABSOLUTE, Msg::default().uint(t).uint(x).uint(y).uint(w).uint(h))?;
        self.frame()
    }

    /// Press (`down`) or release a button (BTN_* code).
    pub fn button(&mut self, code: u32, down: bool) -> Result<()> {
        let (p, t) = (self.pointer, self.time());
        self.send(p, PTR_BUTTON, Msg::default().uint(t).uint(code).uint(down as u32))?;
        self.frame()
    }

    /// Wheel `notches` in Wayland's direction: positive = down (vertical) or right (horizontal).
    pub fn scroll(&mut self, notches: i32, horizontal: bool) -> Result<()> {
        let (p, t) = (self.pointer, self.time());
        let axis = horizontal as u32;
        self.send(p, PTR_AXIS_SOURCE, Msg::default().uint(AXIS_SOURCE_WHEEL))?;
        self.send(
            p,
            PTR_AXIS_DISCRETE,
            Msg::default().uint(t).uint(axis).fixed(AXIS_PER_NOTCH * notches as f64).int(notches),
        )?;
        self.frame()
    }
}

impl Drop for VPointer {
    fn drop(&mut self) {
        let p = self.pointer;
        if p != 0 {
            let _ = self.send(p, PTR_DESTROY, Msg::default());
        }
    }
}

/// Clamp a pixel to the output (absolute motion takes unsigned coordinates).
pub fn clamp_point(x: i32, y: i32, width: u32, height: u32) -> (u32, u32) {
    let cx = x.clamp(0, width.saturating_sub(1).min(i32::MAX as u32) as i32) as u32;
    let cy = y.clamp(0, height.saturating_sub(1).min(i32::MAX as u32) as i32) as u32;
    (cx, cy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_messages() {
        // wl_display.get_registry(new_id 2): header 1, (12 << 16) | 1, arg 2.
        let m = Msg::default().uint(2).encode(1, 1);
        assert_eq!(m.len(), 12);
        assert_eq!(u32::from_ne_bytes(m[0..4].try_into().unwrap()), 1);
        assert_eq!(u32::from_ne_bytes(m[4..8].try_into().unwrap()), (12 << 16) | 1);
        assert_eq!(u32::from_ne_bytes(m[8..12].try_into().unwrap()), 2);
        // Strings: length incl. NUL, padded to 4.
        let s = Msg::default().string("abc").encode(3, 0);
        assert_eq!(s.len(), 8 + 4 + 4);
        assert_eq!(&s[12..16], b"abc\0");
        let s = Msg::default().string(MANAGER_IFACE).0;
        assert_eq!(s.len() % 4, 0);
        assert_eq!(u32::from_ne_bytes(s[0..4].try_into().unwrap()) as usize, MANAGER_IFACE.len() + 1);
        // Fixed 24.8.
        let f = Msg::default().fixed(-15.0).0;
        assert_eq!(i32::from_ne_bytes(f[..].try_into().unwrap()), -15 * 256);
    }

    #[test]
    fn decode_body() {
        let data = Msg::default().uint(7).string(MANAGER_IFACE).uint(2).0;
        let mut b = Body::new(&data);
        assert_eq!(b.uint().unwrap(), 7);
        assert_eq!(b.string().unwrap(), MANAGER_IFACE);
        assert_eq!(b.uint().unwrap(), 2);
        assert!(b.uint().is_err());
    }

    #[test]
    fn clamping() {
        assert_eq!(clamp_point(10, 20, 100, 50), (10, 20));
        assert_eq!(clamp_point(-5, 99, 100, 50), (0, 49));
        assert_eq!(clamp_point(1000, -1, 100, 50), (99, 0));
        assert_eq!(clamp_point(3, 3, 0, 0), (0, 0));
    }
}
