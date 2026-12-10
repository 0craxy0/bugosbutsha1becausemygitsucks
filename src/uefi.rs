//! Hand-written UEFI bindings: only the tables, protocols and fields BarOS
//! uses. Layouts follow the UEFI 2.x specification; unused function pointers
//! are kept as opaque padding so the used ones sit at the right offsets.
//!
//! All of this is only valid while boot services are active (BarOS never
//! calls ExitBootServices yet). Firmware data is treated as untrusted:
//! pointers and table signatures are checked before use.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

/// `EFI_STATUS` is a UINTN; errors have the top bit set.
pub type Status = usize;
const ERROR_BIT: Status = 1 << (usize::BITS - 1);
pub const LOAD_ERROR: Status = ERROR_BIT | 1;
pub const INVALID_PARAMETER: Status = ERROR_BIT | 2;

pub fn is_error(status: Status) -> bool {
    status & ERROR_BIT != 0
}

/// "IBI SYST" (UEFI spec 4.3).
const SYSTEM_TABLE_SIGNATURE: u64 = 0x5453_5953_2049_4249;
/// "BOOTSERV" (UEFI spec 4.4).
const BOOT_SERVICES_SIGNATURE: u64 = 0x5652_4553_544f_4f42;
/// "RUNTSERV" (UEFI spec 4.5).
const RUNTIME_SERVICES_SIGNATURE: u64 = 0x5652_4553_544e_5552;

/// `EfiLoaderData`: memory type for BarOS's own allocations.
const LOADER_DATA: u32 = 2;

#[repr(C)]
pub struct Guid(u32, u16, u16, [u8; 8]);

const GRAPHICS_OUTPUT_GUID: Guid =
    Guid(0x9042_a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);
const SIMPLE_POINTER_GUID: Guid =
    Guid(0x3187_8c87, 0x0b75, 0x11d5, [0x9a, 0x4f, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d]);
const ABSOLUTE_POINTER_GUID: Guid =
    Guid(0x8d59_d32b, 0xc655, 0x4ae9, [0x9b, 0x15, 0xf2, 0x59, 0x04, 0x99, 0x2a, 0x43]);

#[repr(C)]
struct TableHeader {
    signature: u64,
    revision: u32,
    header_size: u32,
    crc32: u32,
    reserved: u32,
}

/// Prefix of `EFI_SIMPLE_TEXT_OUTPUT_PROTOCOL`.
#[repr(C)]
pub struct TextOutput {
    reset: *const c_void,
    output_string: extern "efiapi" fn(this: *mut TextOutput, string: *const u16) -> Status,
}

/// Prefix of `EFI_BOOT_SERVICES` up to `LocateProtocol` (index 37).
#[repr(C)]
struct BootServicesTable {
    header: TableHeader,
    unused_0_4: [*const c_void; 5],
    allocate_pool: extern "efiapi" fn(pool_type: u32, size: usize, buffer: *mut *mut c_void) -> Status,
    free_pool: extern "efiapi" fn(buffer: *mut c_void) -> Status,
    unused_7_27: [*const c_void; 21],
    stall: extern "efiapi" fn(microseconds: usize) -> Status,
    set_watchdog_timer:
        extern "efiapi" fn(timeout: usize, code: u64, data_size: usize, data: *const u16) -> Status,
    unused_30_36: [*const c_void; 7],
    locate_protocol:
        extern "efiapi" fn(guid: *const Guid, registration: *mut c_void, interface: *mut *mut c_void) -> Status,
}

/// `EFI_TIME` (UEFI spec 8.3).
#[repr(C)]
#[derive(Default)]
pub struct Time {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pad1: u8,
    pub nanosecond: u32,
    pub time_zone: i16,
    pub daylight: u8,
    pad2: u8,
}

/// Prefix of `EFI_RUNTIME_SERVICES` up to `GetTime`.
#[repr(C)]
struct RuntimeServicesTable {
    header: TableHeader,
    get_time: extern "efiapi" fn(time: *mut Time, capabilities: *mut c_void) -> Status,
}

/// `EFI_SYSTEM_TABLE` (UEFI spec 4.3).
#[repr(C)]
pub struct SystemTable {
    header: TableHeader,
    firmware_vendor: *const u16,
    firmware_revision: u32,
    console_in_handle: *mut c_void,
    con_in: *mut c_void,
    console_out_handle: *mut c_void,
    con_out: *mut TextOutput,
    standard_error_handle: *mut c_void,
    std_err: *mut TextOutput,
    runtime_services: *mut RuntimeServicesTable,
    boot_services: *mut BootServicesTable,
    number_of_table_entries: usize,
    configuration_table: *mut c_void,
}

/// Validated view of the firmware tables. Owned by firmware; BarOS borrows it
/// for as long as boot services are active (i.e. forever, for now).
pub struct Firmware {
    st: &'static SystemTable,
    bs: &'static BootServicesTable,
    rt: Option<&'static RuntimeServicesTable>,
}

impl Firmware {
    /// # Safety
    /// `system_table` must be the pointer firmware passed to `efi_main`.
    pub unsafe fn new(system_table: *mut SystemTable) -> Result<Self, Status> {
        if system_table.is_null() {
            return Err(INVALID_PARAMETER);
        }
        // SAFETY: non-null and owned by firmware while boot services run.
        let st = unsafe { &*system_table };
        if st.header.signature != SYSTEM_TABLE_SIGNATURE || st.con_out.is_null() || st.boot_services.is_null() {
            return Err(LOAD_ERROR);
        }
        // SAFETY: non-null, checked above.
        let bs = unsafe { &*st.boot_services };
        if bs.header.signature != BOOT_SERVICES_SIGNATURE {
            return Err(LOAD_ERROR);
        }
        // Runtime services are optional for BarOS: only the clock uses them.
        // SAFETY: dereferenced only when non-null.
        let rt = unsafe { st.runtime_services.as_ref() }
            .filter(|rt| rt.header.signature == RUNTIME_SERVICES_SIGNATURE);
        Ok(Self { st, bs, rt })
    }

    /// Writes a NUL-terminated UCS-2 string to the text console.
    pub fn print(&self, ucs2: &[u16]) -> Status {
        if ucs2.last() != Some(&0) {
            return INVALID_PARAMETER;
        }
        // SAFETY: con_out was checked non-null in `new`.
        let out = unsafe { &*self.st.con_out };
        (out.output_string)(self.st.con_out, ucs2.as_ptr())
    }

    /// Disables the boot manager's 5-minute watchdog (UEFI spec 3.1.2).
    pub fn disable_watchdog(&self) -> Status {
        (self.bs.set_watchdog_timer)(0, 0, 0, null())
    }

    /// Busy-waits for at least `microseconds`.
    pub fn stall(&self, microseconds: usize) {
        (self.bs.stall)(microseconds);
    }

    /// Allocates a zeroed pixel buffer that lives for the rest of boot.
    /// Never freed: BarOS has nothing to give memory back to yet.
    pub fn alloc_pixels(&self, count: usize) -> Result<&'static mut [u32], Status> {
        let bytes = count.checked_mul(4).ok_or(INVALID_PARAMETER)?;
        let mut ptr: *mut c_void = null_mut();
        let status = (self.bs.allocate_pool)(LOADER_DATA, bytes, &mut ptr);
        if is_error(status) {
            return Err(status);
        }
        // Pool memory is 8-byte aligned (UEFI spec 7.2), enough for u32.
        if ptr.is_null() || !(ptr as usize).is_multiple_of(4) {
            return Err(LOAD_ERROR);
        }
        // SAFETY: firmware just gave us `bytes` writable bytes; we own them.
        let pixels = unsafe { core::slice::from_raw_parts_mut(ptr.cast::<u32>(), count) };
        pixels.fill(0);
        Ok(pixels)
    }

    fn locate<T>(&self, guid: &Guid) -> Option<&'static mut T> {
        let mut iface: *mut c_void = null_mut();
        let status = (self.bs.locate_protocol)(guid, null_mut(), &mut iface);
        if is_error(status) {
            return None;
        }
        // SAFETY: firmware returns a protocol instance matching `guid`.
        unsafe { iface.cast::<T>().as_mut() }
    }

    pub fn graphics(&self) -> Option<&'static mut GraphicsOutput> {
        self.locate(&GRAPHICS_OUTPUT_GUID)
    }

    pub fn simple_pointer(&self) -> Option<&'static mut SimplePointer> {
        self.locate(&SIMPLE_POINTER_GUID)
    }

    pub fn absolute_pointer(&self) -> Option<&'static mut AbsolutePointer> {
        self.locate(&ABSOLUTE_POINTER_GUID)
    }

    /// Current wall-clock time from the RTC, if firmware provides it.
    pub fn time(&self) -> Option<Time> {
        let rt = self.rt?;
        let mut time = Time::default();
        let status = (rt.get_time)(&mut time, null_mut());
        let valid = !is_error(status) && time.hour < 24 && time.minute < 60;
        valid.then_some(time)
    }

    /// Firmware vendor as ASCII (non-ASCII becomes '?'), at most `N` chars.
    pub fn vendor<const N: usize>(&self) -> ([u8; N], usize) {
        let mut out = [0u8; N];
        let mut len = 0;
        let mut p = self.st.firmware_vendor;
        while !p.is_null() && len < N {
            // SAFETY: vendor is a NUL-terminated firmware string; we stop at NUL or N.
            let c = unsafe { p.read() };
            if c == 0 {
                break;
            }
            out[len] = if (0x20..0x7f).contains(&c) { c as u8 } else { b'?' };
            len += 1;
            p = p.wrapping_add(1);
        }
        (out, len)
    }

    pub fn firmware_revision(&self) -> u32 {
        self.st.firmware_revision
    }
}

// ---------------------------------------------------------------- graphics

/// `EFI_GRAPHICS_OUTPUT_MODE_INFORMATION` (UEFI spec 12.9).
#[repr(C)]
pub struct ModeInfo {
    version: u32,
    pub width: u32,
    pub height: u32,
    pixel_format: u32,
    pixel_bitmask: [u32; 4],
    pixels_per_scan_line: u32,
}

#[repr(C)]
struct GraphicsMode {
    max_mode: u32,
    mode: u32,
    info: *const ModeInfo,
    size_of_info: usize,
    frame_buffer_base: u64,
    frame_buffer_size: usize,
}

/// `EfiBltBufferToVideo`.
const BLT_BUFFER_TO_VIDEO: u32 = 2;

/// `EFI_GRAPHICS_OUTPUT_PROTOCOL`. BarOS draws through `Blt` only, which
/// takes 0x00RRGGBB pixels regardless of the framebuffer's pixel format.
#[repr(C)]
pub struct GraphicsOutput {
    query_mode:
        extern "efiapi" fn(this: *mut GraphicsOutput, mode: u32, size: *mut usize, info: *mut *const ModeInfo) -> Status,
    set_mode: extern "efiapi" fn(this: *mut GraphicsOutput, mode: u32) -> Status,
    blt: extern "efiapi" fn(
        this: *mut GraphicsOutput,
        buffer: *mut u32,
        operation: u32,
        src_x: usize,
        src_y: usize,
        dst_x: usize,
        dst_y: usize,
        width: usize,
        height: usize,
        delta: usize,
    ) -> Status,
    mode: *const GraphicsMode,
}

impl GraphicsOutput {
    /// Switches to the largest mode within `max_w` x `max_h`. Keeps the
    /// current mode if nothing better exists or switching fails.
    pub fn pick_mode(&mut self, fw: &Firmware, max_w: u32, max_h: u32) {
        // SAFETY: mode is firmware-owned; checked for null.
        let Some(mode) = (unsafe { self.mode.as_ref() }) else { return };
        // A current mode above the limit counts as area 0 so any fitting mode wins.
        let current = self
            .resolution()
            .filter(|&(w, h)| w <= max_w && h <= max_h)
            .map_or(0, |(w, h)| w as u64 * h as u64);
        let mut best: Option<(u32, u64)> = None;
        for n in 0..mode.max_mode.min(256) {
            let mut size = 0;
            let mut info: *const ModeInfo = null();
            if is_error((self.query_mode)(self, n, &mut size, &mut info)) || info.is_null() {
                continue;
            }
            // SAFETY: firmware allocated `info` for us; we read it, then free it.
            let (w, h) = unsafe { ((*info).width, (*info).height) };
            (fw.bs.free_pool)(info as *mut c_void);
            let area = w as u64 * h as u64;
            if w <= max_w && h <= max_h && area > best.map_or(current, |b| b.1) {
                best = Some((n, area));
            }
        }
        if let Some((n, _)) = best {
            (self.set_mode)(self, n);
        }
    }

    /// Current resolution, if the mode information is present.
    pub fn resolution(&self) -> Option<(u32, u32)> {
        // SAFETY: firmware-owned, checked for null at each level.
        let info = unsafe { self.mode.as_ref()?.info.as_ref()? };
        Some((info.width, info.height))
    }

    /// Copies a `w` x `h` rectangle from `buffer` (row stride `stride`
    /// pixels, origin `src`) to the screen at `dst`.
    /// The caller guarantees the rectangle lies within both.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(&mut self, buffer: &[u32], stride: usize, src: (usize, usize), dst: (usize, usize), w: usize, h: usize) -> Status {
        debug_assert!(w == 0 || h == 0 || (src.1 + h - 1) * stride + src.0 + w <= buffer.len());
        // Blt only reads from the buffer for BufferToVideo; the *mut is an API wart.
        (self.blt)(self, buffer.as_ptr() as *mut u32, BLT_BUFFER_TO_VIDEO, src.0, src.1, dst.0, dst.1, w, h, stride * 4)
    }
}

// ---------------------------------------------------------------- pointers

#[repr(C)]
#[derive(Default)]
struct SimplePointerState {
    dx: i32,
    dy: i32,
    dz: i32,
    // UEFI BOOLEAN: kept as u8 because firmware may write values other than 0/1.
    left: u8,
    right: u8,
}

#[repr(C)]
struct SimplePointerMode {
    resolution_x: u64,
    resolution_y: u64,
    resolution_z: u64,
    left: u8,
    right: u8,
}

/// `EFI_SIMPLE_POINTER_PROTOCOL` (relative mouse).
#[repr(C)]
pub struct SimplePointer {
    reset: extern "efiapi" fn(this: *mut SimplePointer, extended: bool) -> Status,
    get_state: extern "efiapi" fn(this: *mut SimplePointer, state: *mut SimplePointerState) -> Status,
    wait_for_input: *const c_void,
    mode: *const SimplePointerMode,
}

impl SimplePointer {
    pub fn reset(&mut self) {
        (self.reset)(self, false);
    }

    /// Movement since the last call in screen pixels, or None if nothing moved.
    pub fn poll(&mut self) -> Option<(i32, i32)> {
        let mut s = SimplePointerState::default();
        if is_error((self.get_state)(self, &mut s)) {
            return None; // includes EFI_NOT_READY: no movement
        }
        // SAFETY: firmware-owned, checked for null.
        let (rx, ry) = unsafe { self.mode.as_ref() }.map_or((0, 0), |m| (m.resolution_x, m.resolution_y));
        // Resolution is counts per mm; 0 means "unknown". Treat ~4 px per mm.
        // shortcut: fixed sensitivity, add acceleration if the cursor feels sluggish on real hardware.
        let scale = |d: i32, r: u64| if r == 0 { d } else { (d as i64 * 4 / r.min(1 << 20) as i64) as i32 };
        Some((scale(s.dx, rx), scale(s.dy, ry)))
    }
}

#[repr(C)]
#[derive(Default)]
struct AbsolutePointerState {
    x: u64,
    y: u64,
    z: u64,
    buttons: u32,
}

#[repr(C)]
struct AbsolutePointerMode {
    min_x: u64,
    min_y: u64,
    min_z: u64,
    max_x: u64,
    max_y: u64,
    max_z: u64,
    attributes: u32,
}

/// `EFI_ABSOLUTE_POINTER_PROTOCOL` (tablets; VM "mouse integration").
#[repr(C)]
pub struct AbsolutePointer {
    reset: extern "efiapi" fn(this: *mut AbsolutePointer, extended: bool) -> Status,
    get_state: extern "efiapi" fn(this: *mut AbsolutePointer, state: *mut AbsolutePointerState) -> Status,
    wait_for_input: *const c_void,
    mode: *const AbsolutePointerMode,
}

impl AbsolutePointer {
    pub fn reset(&mut self) {
        (self.reset)(self, false);
    }

    /// New position mapped onto a `w` x `h` screen, or None if unchanged
    /// or the device reports an unusable range.
    pub fn poll(&mut self, w: u32, h: u32) -> Option<(i32, i32)> {
        let mut s = AbsolutePointerState::default();
        if is_error((self.get_state)(self, &mut s)) {
            return None;
        }
        // SAFETY: firmware-owned, checked for null.
        let m = unsafe { self.mode.as_ref()? };
        let map = |v: u64, min: u64, max: u64, size: u32| -> Option<i32> {
            let span = max.checked_sub(min).filter(|&s| s > 0)?;
            let v = v.clamp(min, max) - min;
            Some((v as u128 * (size as u128 - 1) / span as u128) as i32)
        };
        Some((map(s.x, m.min_x, m.max_x, w)?, map(s.y, m.min_y, m.max_y, h)?))
    }
}
