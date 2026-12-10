//! Physical memory and paging.
//!
//! - Kernel heap: one block reserved by the boot stage (LoaderData), managed
//!   by `heap::Heap` and exposed as the `#[global_allocator]`.
//! - Frames: 4 KiB pages taken from ConventionalMemory and BootServicesCode
//!   above 1 MiB (never BootServicesData: the boot stack lived there), via a
//!   bump pointer over those regions plus a free list of returned frames.
//! - Kernel page tables: PML4[0] identity-maps physical memory with 2 MiB
//!   pages, supervisor only, so the kernel keeps using physical addresses.
//! - User space: PML4[1] (from `USER_BASE`), built per process with 4 KiB
//!   user pages. Every process PML4 shares the kernel's entry 0.

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};

use crate::arch::{self, Global};
use crate::heap::Heap;
use crate::uefi::{MemoryMap, MEM_BOOT_SERVICES_CODE, MEM_CONVENTIONAL};

pub const PAGE: u64 = 4096;
const HUGE: u64 = 2 << 20;
const GIB: u64 = 1 << 30;

/// Start of user space: everything PML4 entry 1 covers (512 GiB .. 1 TiB).
pub const USER_BASE: u64 = 0x80_0000_0000;
pub const USER_END: u64 = USER_BASE + (512 * GIB);

const P: u64 = 1; // present
const W: u64 = 2; // writable
const U: u64 = 4; // user accessible
const PS: u64 = 0x80; // 2 MiB page (in a PD entry)
const ADDR: u64 = 0x000f_ffff_ffff_f000;

// ---------------------------------------------------------------- heap

static HEAP: Global<Heap> = Global::new(Heap::empty());

struct KernelAllocator;

// SAFETY: the heap hands out disjoint, aligned blocks; `Global::with`
// serialises access against interrupt handlers.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP.with(|h| h.alloc(layout.size(), layout.align())).map_or(core::ptr::null_mut(), |a| a as *mut u8)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` with this layout (GlobalAlloc contract).
        HEAP.with(|h| unsafe { h.free(ptr as usize, layout.size()) });
    }
}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

/// # Safety
/// `[base, base + bytes)` must be RAM reserved for the kernel heap and used by nothing else.
pub unsafe fn init_heap(base: u64, bytes: usize) {
    // SAFETY: forwarded from the caller.
    HEAP.with(|h| unsafe { h.add_region(base as usize, bytes) });
}

/// (free, total) heap bytes.
pub fn heap_usage() -> (usize, usize) {
    HEAP.with(|h| (h.free_bytes(), h.total_bytes()))
}

// ---------------------------------------------------------------- frames

const MAX_REGIONS: usize = 256;

struct Frames {
    /// Usable [start, end) ranges, page aligned, above 1 MiB.
    regions: [(u64, u64); MAX_REGIONS],
    count: usize,
    /// Bump position: region index and next unused address in it.
    region: usize,
    next: u64,
    /// Frames returned by `free_frame`.
    recycled: Vec<u64>,
    total: u64,
    used: u64,
}

static FRAMES: Global<Frames> = Global::new(Frames {
    regions: [(0, 0); MAX_REGIONS],
    count: 0,
    region: 0,
    next: 0,
    recycled: Vec::new(),
    total: 0,
    used: 0,
});

/// A zeroed 4 KiB frame (physical = virtual in the identity map), or None.
pub fn alloc_frame() -> Option<u64> {
    let frame = FRAMES.with(|f| {
        let frame = f.recycled.pop().or_else(|| {
            while f.region < f.count {
                let (start, end) = f.regions[f.region];
                let at = f.next.max(start);
                if at + PAGE <= end {
                    f.next = at + PAGE;
                    return Some(at);
                }
                f.region += 1;
            }
            None
        })?;
        f.used += 1;
        Some(frame)
    })?;
    // SAFETY: the frame is free RAM, identity mapped, and now ours.
    unsafe { core::ptr::write_bytes(frame as *mut u8, 0, PAGE as usize) };
    Some(frame)
}

pub fn free_frame(frame: u64) {
    FRAMES.with(|f| {
        f.used -= 1;
        f.recycled.push(frame);
    });
}

/// (used, total) frames.
pub fn frame_usage() -> (u64, u64) {
    FRAMES.with(|f| (f.used, f.total))
}

// ---------------------------------------------------------------- kernel tables

static KERNEL_PML4: Global<u64> = Global::new(0);
/// End of the kernel's identity map: physical addresses below it are readable.
static MAPPED_TOP: Global<u64> = Global::new(0);

pub fn mapped_top() -> u64 {
    MAPPED_TOP.with(|t| *t)
}

pub fn kernel_pml4() -> u64 {
    KERNEL_PML4.with(|p| *p)
}

fn table(frame: u64) -> &'static mut [u64; 512] {
    // SAFETY: page-table frames are identity mapped and owned by the paging code.
    unsafe { &mut *(frame as *mut [u64; 512]) }
}

/// Collects usable frames, builds the kernel's identity map covering
/// `0..max(4 GiB, top of RAM, framebuffer end)` and switches CR3 to it.
/// Call once, with interrupts disabled and the heap initialised.
pub fn init(map: &MemoryMap, framebuffer_end: u64) -> Result<(), &'static str> {
    let mut top = 4 * GIB;
    FRAMES.with(|f| {
        for d in map.iter() {
            let end = d.physical_start.saturating_add(d.pages.saturating_mul(PAGE));
            if (1..=MEM_CONVENTIONAL).contains(&d.kind) {
                top = top.max(end); // RAM of any kind the kernel may touch
            }
            if d.kind != MEM_CONVENTIONAL && d.kind != MEM_BOOT_SERVICES_CODE {
                continue;
            }
            let start = d.physical_start.max(1 << 20).next_multiple_of(PAGE);
            let end = end & !(PAGE - 1);
            if start >= end {
                continue;
            }
            // Merge with the previous region when adjacent (firmware splits a lot).
            if f.count > 0 && f.regions[f.count - 1].1 == start {
                f.regions[f.count - 1].1 = end;
            } else if f.count < MAX_REGIONS {
                f.regions[f.count] = (start, end);
                f.count += 1;
            } else {
                continue; // table full: this RAM stays unused (and uncounted)
            }
            f.total += (end - start) / PAGE;
        }
    });
    top = top.max(framebuffer_end).next_multiple_of(GIB);
    if top > 512 * GIB {
        return Err("physical memory above 512 GiB is not supported");
    }

    let pml4 = alloc_frame().ok_or("out of memory for page tables")?;
    let pdpt = alloc_frame().ok_or("out of memory for page tables")?;
    table(pml4)[0] = pdpt | P | W;
    for gib in 0..top / GIB {
        let pd = alloc_frame().ok_or("out of memory for page tables")?;
        for (i, entry) in table(pd).iter_mut().enumerate() {
            *entry = (gib * GIB + i as u64 * HUGE) | P | W | PS;
        }
        table(pdpt)[gib as usize] = pd | P | W;
    }
    KERNEL_PML4.with(|p| *p = pml4);
    MAPPED_TOP.with(|t| *t = top);
    // SAFETY: the new tables identity-map all RAM and the framebuffer, which
    // covers the running kernel, its stack, heap and every firmware table we kept.
    unsafe { arch::write_cr3(pml4) };
    arch::disable_smap();
    Ok(())
}

// ---------------------------------------------------------------- user space

/// One process's page tables plus every frame it owns (tables included),
/// so all of it can be returned when the process ends.
pub struct AddressSpace {
    pub pml4: u64,
    frames: Vec<u64>,
}

impl AddressSpace {
    pub fn new() -> Option<Self> {
        let pml4 = alloc_frame()?;
        table(pml4)[0] = table(kernel_pml4())[0];
        Some(Self { pml4, frames: Vec::new() })
    }

    fn child(&mut self, entry: &mut u64) -> Option<&'static mut [u64; 512]> {
        if *entry & P == 0 {
            let frame = alloc_frame()?;
            self.frames.push(frame);
            *entry = frame | P | W | U;
        }
        Some(table(*entry & ADDR))
    }

    /// Physical frame backing user page `va`, mapping a fresh zeroed one if needed.
    pub fn map(&mut self, va: u64) -> Option<u64> {
        if !(USER_BASE..USER_END).contains(&va) {
            return None;
        }
        let idx = |shift: u32| ((va >> shift) & 511) as usize;
        let pml4 = table(self.pml4);
        let pdpt = self.child(&mut pml4[idx(39)])?;
        let pd = self.child(&mut pdpt[idx(30)])?;
        let pt = self.child(&mut pd[idx(21)])?;
        let pte = &mut pt[idx(12)];
        if *pte & P == 0 {
            let frame = alloc_frame()?;
            self.frames.push(frame);
            *pte = frame | P | W | U;
        }
        Some(*pte & ADDR)
    }

    /// Copies `bytes` to user address `va`, mapping pages as needed.
    pub fn write(&mut self, mut va: u64, mut bytes: &[u8]) -> Option<()> {
        while !bytes.is_empty() {
            let frame = self.map(va & !(PAGE - 1))?;
            let offset = va & (PAGE - 1);
            let n = bytes.len().min((PAGE - offset) as usize);
            // SAFETY: `frame` is this process's page, identity mapped in the kernel.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), (frame + offset) as *mut u8, n) };
            va += n as u64;
            bytes = &bytes[n..];
        }
        Some(())
    }

    /// Bytes of memory this process holds (pages and tables).
    pub fn bytes(&self) -> u64 {
        (self.frames.len() as u64 + 1) * PAGE
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        for &f in &self.frames {
            free_frame(f);
        }
        free_frame(self.pml4);
    }
}
