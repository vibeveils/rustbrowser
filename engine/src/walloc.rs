//! A tiny size-class allocator for wasm32 linear memory.
//!
//! Every allocation is rounded up to a power-of-two size class. Freed blocks go
//! on a per-class free list (an intrusive singly-linked list), and fresh memory
//! is bump-allocated, growing linear memory with `memory.grow` when needed.
//! `dealloc` receives the `Layout`, so no per-block header is required.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

const NUM_CLASSES: usize = 32;
const MIN_CLASS: usize = 4; // 16 bytes
const PAGE: usize = 65536;

struct State {
    free: [usize; NUM_CLASSES],
    bump: usize,
    end: usize,
}

pub struct WAlloc {
    st: UnsafeCell<State>,
}

// wasm32-unknown-unknown is single-threaded.
unsafe impl Sync for WAlloc {}

impl WAlloc {
    pub const fn new() -> Self {
        WAlloc { st: UnsafeCell::new(State { free: [0; NUM_CLASSES], bump: 0, end: 0 }) }
    }
}

#[inline]
fn class_of(l: &Layout) -> usize {
    let sz = if l.size() > l.align() { l.size() } else { l.align() };
    let sz = if sz < (1 << MIN_CLASS) { 1 << MIN_CLASS } else { sz };
    (usize::BITS - (sz - 1).leading_zeros()) as usize
}

unsafe impl GlobalAlloc for WAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let st = &mut *self.st.get();
        let c = class_of(&l);
        if c >= NUM_CLASSES {
            return core::ptr::null_mut();
        }
        let size = 1usize << c;
        let align = if l.align() > 16 { l.align() } else { 16 };
        // Reuse a freed block if its address satisfies the alignment.
        let head = st.free[c];
        if head != 0 && head % align == 0 {
            st.free[c] = *(head as *const usize);
            return head as *mut u8;
        }
        if st.end == 0 {
            let pages = core::arch::wasm32::memory_size(0);
            st.bump = pages * PAGE;
            st.end = st.bump;
        }
        let start = (st.bump + align - 1) & !(align - 1);
        let new_bump = start + size;
        if new_bump > st.end {
            let need = new_bump - st.end;
            let pages = (need + PAGE - 1) / PAGE;
            if core::arch::wasm32::memory_grow(0, pages) == usize::MAX {
                return core::ptr::null_mut();
            }
            st.end += pages * PAGE;
        }
        st.bump = new_bump;
        start as *mut u8
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let st = &mut *self.st.get();
        let c = class_of(&l);
        *(p as *mut usize) = st.free[c];
        st.free[c] = p as usize;
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        let new_l = Layout::from_size_align_unchecked(new_size, l.align());
        if class_of(&new_l) == class_of(&l) {
            return p;
        }
        let np = self.alloc(new_l);
        if !np.is_null() {
            let n = if l.size() < new_size { l.size() } else { new_size };
            core::ptr::copy_nonoverlapping(p, np, n);
            self.dealloc(p, l);
        }
        np
    }
}
