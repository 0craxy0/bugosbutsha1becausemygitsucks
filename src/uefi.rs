//! Hand-written UEFI bindings: only the tables, protocols and fields BarOS
//! uses. Layouts follow the UEFI 2.x specification; unused function pointers
//! are kept as opaque padding so the used ones sit at the right offsets.
//!
//! Only the boot stage (`main.rs`) uses this module, and only until it calls
//! `Firmware::exit_boot_services`; after that the kernel never calls firmware.
//! Firmware data is treated as untrusted: pointers and table signatures are
//! checked before use.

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

/// `EfiLoaderData`: memory type for BarOS's own allocations.
const LOADER_DATA: u32 = 2;

#[repr(C)]
#[derive(PartialEq, Eq)]
pub struct Guid(u32, u16, u16, [u8; 8]);

const GRAPHICS_OUTPUT_GUID: Guid =
    Guid(0x9042_a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);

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
    unused_0_1: [*const c_void; 2],
    allocate_pages: extern "efiapi" fn(kind: u32, memory_type: u32, pages: usize, address: *mut u64) -> Status,
    unused_3: *const c_void,
    get_memory_map: extern "efiapi" fn(
        size: *mut usize,
        map: *mut u8,
        key: *mut usize,
        descriptor_size: *mut usize,
        descriptor_version: *mut u32,
    ) -> Status,
    allocate_pool: extern "efiapi" fn(pool_type: u32, size: usize, buffer: *mut *mut c_void) -> Status,
    free_pool: extern "efiapi" fn(buffer: *mut c_void) -> Status,
    unused_7_25: [*const c_void; 19],
    exit_boot_services: extern "efiapi" fn(image: *mut c_void, map_key: usize) -> Status,
    unused_27_28: [*const c_void; 2],
    set_watchdog_timer:
        extern "efiapi" fn(timeout: usize, code: u64, data_size: usize, data: *const u16) -> Status,
    unused_30_36: [*const c_void; 7],
    locate_protocol:
        extern "efiapi" fn(guid: *const Guid, registration: *mut c_void, interface: *mut *mut c_void) -> Status,
}

/// `EFI_SYSTEM_TABLE` (UEFI spec 4.3), up to the boot services pointer.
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
    runtime_services: *mut c_void,
    boot_services: *mut BootServicesTable,
    number_of_table_entries: usize,
    configuration_table: *const ConfigurationTable,
}

/// `EFI_CONFIGURATION_TABLE`: a GUID-tagged pointer (ACPI, SMBIOS, ...).
#[repr(C)]
struct ConfigurationTable {
    guid: Guid,
    table: *const c_void,
}

const ACPI_20_GUID: Guid = Guid(0x8868_e871, 0xe4f1, 0x11d3, [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81]);
const ACPI_10_GUID: Guid = Guid(0xeb9d_2d30, 0x2d88, 0x11d3, [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d]);

/// `EFI_MEMORY_DESCRIPTOR` (UEFI spec 7.2). Firmware may use a larger
/// stride than this struct; always step by `MemoryMap::descriptor_size`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryDescriptor {
    pub kind: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub pages: u64,
    pub attribute: u64,
}

/// Memory types BarOS cares about (UEFI spec 7.2, `EFI_MEMORY_TYPE`).
pub const MEM_BOOT_SERVICES_CODE: u32 = 3;
pub const MEM_CONVENTIONAL: u32 = 7;

/// The final memory map, captured by `exit_boot_services`. Its buffer is
/// LoaderData, which BarOS never reuses, so it stays valid afterwards.
#[derive(Clone, Copy)]
pub struct MemoryMap {
    buffer: *const u8,
    size: usize,
    descriptor_size: usize,
}

impl MemoryMap {
    pub fn iter(&self) -> impl Iterator<Item = MemoryDescriptor> + '_ {
        let stride = self.descriptor_size;
        (0..self.size / stride).map(move |i| {
            // SAFETY: `buffer` holds `size` bytes of descriptors, each at
            // least `size_of::<MemoryDescriptor>()` (checked in exit_boot_services).
            unsafe { self.buffer.add(i * stride).cast::<MemoryDescriptor>().read_unaligned() }
        })
    }
}

/// Validated view of the firmware tables. Consumed by `exit_boot_services`,
/// after which no firmware call is possible.
pub struct Firmware {
    st: &'static SystemTable,
    bs: &'static BootServicesTable,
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
        Ok(Self { st, bs })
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

    /// Allocates `pages` 4 KiB pages anywhere (LoaderData). Returns the physical base.
    pub fn allocate_pages(&self, pages: usize) -> Result<u64, Status> {
        const ALLOCATE_ANY_PAGES: u32 = 0;
        let mut address = 0u64;
        let status = (self.bs.allocate_pages)(ALLOCATE_ANY_PAGES, LOADER_DATA, pages, &mut address);
        if is_error(status) { Err(status) } else { Ok(address) }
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

    /// Physical address of the ACPI RSDP (2.0 preferred), if firmware lists one.
    /// The kernel validates the tables itself; this only finds them.
    pub fn acpi_rsdp(&self) -> Option<u64> {
        if self.st.configuration_table.is_null() {
            return None;
        }
        // SAFETY: firmware's table of `number_of_table_entries` entries (capped for sanity).
        let tables = unsafe {
            core::slice::from_raw_parts(self.st.configuration_table, self.st.number_of_table_entries.min(256))
        };
        let find = |guid: &Guid| tables.iter().find(|t| t.guid == *guid && !t.table.is_null()).map(|t| t.table as u64);
        find(&ACPI_20_GUID).or_else(|| find(&ACPI_10_GUID))
    }

    pub fn graphics(&self) -> Option<&'static mut GraphicsOutput> {
        self.locate(&GRAPHICS_OUTPUT_GUID)
    }

    /// Leaves boot services: fetches the final memory map and calls
    /// ExitBootServices, retrying once with a fresh map if the key went stale
    /// (firmware may change the map between the two calls).
    pub fn exit_boot_services(self, image: *mut c_void) -> Result<MemoryMap, Status> {
        let (mut size, mut key, mut descriptor_size, mut version) = (0usize, 0usize, 0usize, 0u32);
        // Ask for the size first (expected to fail with BUFFER_TOO_SMALL).
        (self.bs.get_memory_map)(&mut size, null_mut(), &mut key, &mut descriptor_size, &mut version);
        if descriptor_size < size_of::<MemoryDescriptor>() {
            return Err(LOAD_ERROR);
        }
        // Allocating the buffer itself can add descriptors: leave room.
        let capacity = size + 16 * descriptor_size;
        let mut buffer: *mut c_void = null_mut();
        let status = (self.bs.allocate_pool)(LOADER_DATA, capacity, &mut buffer);
        if is_error(status) || buffer.is_null() {
            return Err(LOAD_ERROR);
        }
        let mut last = LOAD_ERROR;
        for _ in 0..2 {
            size = capacity;
            let status =
                (self.bs.get_memory_map)(&mut size, buffer.cast(), &mut key, &mut descriptor_size, &mut version);
            if is_error(status) {
                return Err(status);
            }
            last = (self.bs.exit_boot_services)(image, key);
            if !is_error(last) {
                return Ok(MemoryMap { buffer: buffer.cast(), size, descriptor_size });
            }
        }
        Err(last)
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

/// `EFI_GRAPHICS_OUTPUT_PROTOCOL`. Only mode switching is used: after
/// ExitBootServices the kernel writes the linear framebuffer directly.
#[repr(C)]
pub struct GraphicsOutput {
    query_mode:
        extern "efiapi" fn(this: *mut GraphicsOutput, mode: u32, size: *mut usize, info: *mut *const ModeInfo) -> Status,
    set_mode: extern "efiapi" fn(this: *mut GraphicsOutput, mode: u32) -> Status,
    blt: *const c_void,
    mode: *const GraphicsMode,
}

/// A linear framebuffer the kernel can draw to without firmware.
#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub base: u64,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    /// Pixels per row (may exceed `width`).
    pub stride: usize,
    /// True for `PixelRedGreenBlueReserved8BitPerColor` (bytes R, G, B):
    /// pixels must be byte-swapped from BarOS's 0x00RRGGBB.
    pub rgb_order: bool,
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

    /// The current mode's linear framebuffer, if it has one in a 32-bit
    /// format BarOS can write (RGBX or BGRX; not bitmask or blt-only).
    pub fn framebuffer(&self) -> Option<Framebuffer> {
        // SAFETY: firmware-owned, checked for null at each level.
        let mode = unsafe { self.mode.as_ref()? };
        let info = unsafe { mode.info.as_ref()? };
        let rgb_order = match info.pixel_format {
            0 => true,
            1 => false,
            _ => return None,
        };
        let (width, height, stride) = (info.width as usize, info.height as usize, info.pixels_per_scan_line as usize);
        let fits = stride >= width && stride.checked_mul(height)?.checked_mul(4)? <= mode.frame_buffer_size;
        (fits && mode.frame_buffer_base != 0).then_some(Framebuffer {
            base: mode.frame_buffer_base,
            size: mode.frame_buffer_size,
            width,
            height,
            stride,
            rgb_order,
        })
    }
}
