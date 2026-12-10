//! First-fit free-list heap with coalescing. Pure logic, no hardware
//! access, so tools/preview can unit-test it on the host.
//!
//! Every block size and address is a multiple of `ALIGN` (16). A free block
//! stores its header (size, next) in its own first 16 bytes; allocated blocks
//! carry no header because `GlobalAlloc::dealloc` passes the size back.
//! The free list is sorted by address so neighbours can merge on free.

pub const ALIGN: usize = 16;

#[repr(C)]
struct Node {
    size: usize,
    /// Address of the next free block, or 0.
    next: usize,
}

pub struct Heap {
    /// Address of the first free block, or 0.
    head: usize,
    free: usize,
    total: usize,
}

const fn round_up(n: usize, to: usize) -> usize {
    (n + to - 1) & !(to - 1)
}

/// Block size actually used for a request of `size` bytes.
const fn block_size(size: usize) -> usize {
    if size == 0 { ALIGN } else { round_up(size, ALIGN) }
}

impl Heap {
    pub const fn empty() -> Self {
        Self { head: 0, free: 0, total: 0 }
    }

    pub fn free_bytes(&self) -> usize {
        self.free
    }

    pub fn total_bytes(&self) -> usize {
        self.total
    }

    /// Hands `[start, start + size)` to the heap (trimmed to 16-byte bounds).
    ///
    /// # Safety
    /// The range must be writable, unused, and never handed over twice.
    pub unsafe fn add_region(&mut self, start: usize, size: usize) {
        let begin = round_up(start, ALIGN);
        let end = (start + size) & !(ALIGN - 1);
        if end <= begin {
            return;
        }
        self.total += end - begin;
        // SAFETY: the caller hands over this range.
        unsafe { self.insert(begin, end - begin) };
    }

    /// Returns the address of `size` bytes aligned to `align` (a power of two), or None.
    pub fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        let size = block_size(size);
        let align = align.max(ALIGN);
        let (mut prev, mut cur) = (0usize, self.head);
        while cur != 0 {
            // SAFETY: every list address points at a Node inside a region we own.
            let (bsize, next) = unsafe { ((*(cur as *const Node)).size, (*(cur as *const Node)).next) };
            let start = round_up(cur, align);
            let end = cur + bsize;
            if start.checked_add(size).is_some_and(|e| e <= end) {
                let front = start - cur;
                let back = end - (start + size);
                // Unlink `cur`, then put back what is left on either side.
                self.set_next(prev, next);
                self.free -= bsize;
                // SAFETY: both leftovers lie inside the block we just unlinked.
                unsafe {
                    if back > 0 {
                        self.insert(start + size, back);
                    }
                    if front > 0 {
                        self.insert(cur, front);
                    }
                }
                return Some(start);
            }
            (prev, cur) = (cur, next);
        }
        None
    }

    /// Returns a block from `alloc` to the heap.
    ///
    /// # Safety
    /// `addr`/`size` must come from a matching `alloc` call and not be freed twice.
    pub unsafe fn free(&mut self, addr: usize, size: usize) {
        // SAFETY: forwarded from the caller.
        unsafe { self.insert(addr, block_size(size)) };
    }

    fn set_next(&mut self, prev: usize, next: usize) {
        if prev == 0 {
            self.head = next;
        } else {
            // SAFETY: `prev` is a live free-list node.
            unsafe { (*(prev as *mut Node)).next = next };
        }
    }

    /// Inserts a free block in address order, merging with its neighbours.
    unsafe fn insert(&mut self, addr: usize, size: usize) {
        debug_assert!(addr.is_multiple_of(ALIGN) && size.is_multiple_of(ALIGN) && size >= ALIGN);
        self.free += size;
        let (mut prev, mut cur) = (0usize, self.head);
        while cur != 0 && cur < addr {
            // SAFETY: list node.
            (prev, cur) = (cur, unsafe { (*(cur as *const Node)).next });
        }
        debug_assert!(cur == 0 || addr + size <= cur, "double free or overlap");
        // SAFETY: `addr` is ours to write (caller contract); `prev`/`cur` are list nodes.
        unsafe {
            let node = addr as *mut Node;
            (*node).size = size;
            (*node).next = cur;
            if cur != 0 && addr + size == cur {
                (*node).size += (*(cur as *const Node)).size;
                (*node).next = (*(cur as *const Node)).next;
            }
            if prev != 0 && prev + (*(prev as *const Node)).size == addr {
                (*(prev as *mut Node)).size += (*node).size;
                (*(prev as *mut Node)).next = (*node).next;
            } else {
                self.set_next(prev, addr);
            }
        }
    }

    /// Number of free blocks (for tests and the system monitor).
    #[allow(dead_code)]
    pub fn fragments(&self) -> usize {
        let (mut n, mut cur) = (0, self.head);
        while cur != 0 {
            n += 1;
            // SAFETY: list node.
            cur = unsafe { (*(cur as *const Node)).next };
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arena(bytes: usize) -> (Vec<u128>, Heap) {
        let mut mem = vec![0u128; bytes / 16];
        let mut heap = Heap::empty();
        // SAFETY: the Vec outlives the heap in each test and is otherwise unused.
        unsafe { heap.add_region(mem.as_mut_ptr() as usize, bytes) };
        (mem, heap)
    }

    #[test]
    fn alloc_free_coalesces_back_to_one_block() {
        let (_mem, mut h) = arena(4096);
        let a = h.alloc(100, 8).unwrap();
        let b = h.alloc(1, 1).unwrap();
        let c = h.alloc(300, 16).unwrap();
        assert!(a % 16 == 0 && b % 16 == 0 && c % 16 == 0);
        assert_eq!(h.free_bytes(), 4096 - 112 - 16 - 304);
        unsafe {
            h.free(b, 1);
            h.free(a, 100);
            h.free(c, 300);
        }
        assert_eq!(h.free_bytes(), 4096);
        assert_eq!(h.fragments(), 1);
    }

    #[test]
    fn honours_large_alignment_and_reuses_front_gap() {
        let (_mem, mut h) = arena(8192);
        let a = h.alloc(64, 1024).unwrap();
        assert_eq!(a % 1024, 0);
        // The gap before `a` (if any) stays usable.
        while h.alloc(16, 16).is_some() {}
        assert_eq!(h.free_bytes(), 0);
    }

    #[test]
    fn exhaustion_returns_none() {
        let (_mem, mut h) = arena(256);
        assert!(h.alloc(512, 16).is_none());
        let a = h.alloc(256, 16).unwrap();
        assert!(h.alloc(1, 1).is_none());
        unsafe { h.free(a, 256) };
        assert!(h.alloc(256, 16).is_some());
    }

    #[test]
    fn random_churn_keeps_accounting() {
        let (_mem, mut h) = arena(1 << 16);
        let mut live: Vec<(usize, usize)> = Vec::new();
        let mut seed = 12345u32;
        for _ in 0..5000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            if seed % 3 != 0 || live.is_empty() {
                let size = (seed >> 8) as usize % 700;
                if let Some(a) = h.alloc(size, 1 << ((seed >> 20) % 7)) {
                    for &(b, s) in &live {
                        assert!(a + block_size(size) <= b || b + block_size(s) <= a, "overlap");
                    }
                    live.push((a, size));
                }
            } else {
                let (a, s) = live.swap_remove((seed >> 4) as usize % live.len());
                unsafe { h.free(a, s) };
            }
        }
        for (a, s) in live.drain(..) {
            unsafe { h.free(a, s) };
        }
        assert_eq!(h.free_bytes(), 1 << 16);
        assert_eq!(h.fragments(), 1);
    }
}
