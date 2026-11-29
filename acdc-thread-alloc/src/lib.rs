//! The test allocator: the system's, counting each thread's own allocations, so a region
//! measures the code it wraps while other tests allocate beside it.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    ops,
};

#[derive(Clone, Copy, Default, Debug, Hash, PartialEq, Eq)]
pub struct Stats {
    pub allocations: usize,
    pub deallocations: usize,
    pub reallocations: usize,
    pub bytes_allocated: usize,
    pub bytes_deallocated: usize,
    pub bytes_reallocated: isize,
}

impl Stats {
    const ZERO: Self = Self {
        allocations: 0,
        deallocations: 0,
        reallocations: 0,
        bytes_allocated: 0,
        bytes_deallocated: 0,
        bytes_reallocated: 0,
    };
}

impl ops::Sub for Stats {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self {
            allocations: self.allocations - rhs.allocations,
            deallocations: self.deallocations - rhs.deallocations,
            reallocations: self.reallocations - rhs.reallocations,
            bytes_allocated: self.bytes_allocated - rhs.bytes_allocated,
            bytes_deallocated: self.bytes_deallocated - rhs.bytes_deallocated,
            bytes_reallocated: self.bytes_reallocated - rhs.bytes_reallocated,
        }
    }
}

thread_local! {
    // `const` initialisation: reading it never allocates, so the allocator may touch it.
    static STATS: Cell<Stats> = const { Cell::new(Stats::ZERO) };
}

fn count(f: impl FnOnce(&mut Stats)) {
    // A thread being torn down has no counter left; its last frees are not measured.
    let _ = STATS.try_with(|cell| {
        let mut stats = cell.get();
        f(&mut stats);
        cell.set(stats);
    });
}

fn current() -> Stats {
    STATS.try_with(Cell::get).unwrap_or_default()
}

#[derive(Clone, Copy, Debug)]
pub struct ThreadCounting;

// SAFETY: every method forwards to `System` with the caller's arguments unchanged, so the
// `GlobalAlloc` contract `System` upholds is upheld here; the counting touches only a
// thread-local `Cell` and never allocates.
unsafe impl GlobalAlloc for ThreadCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(|s| {
            s.allocations += 1;
            s.bytes_allocated += layout.size();
        });
        // SAFETY: the caller's `layout` has a non-zero size, as `GlobalAlloc::alloc` requires.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(|s| {
            s.allocations += 1;
            s.bytes_allocated += layout.size();
        });
        // SAFETY: as `alloc`: the caller's `layout` has a non-zero size.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(|s| {
            s.deallocations += 1;
            s.bytes_deallocated += layout.size();
        });
        // SAFETY: `ptr` came from this allocator, which is `System`, with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(|s| {
            s.reallocations += 1;
            if new_size > layout.size() {
                s.bytes_allocated += new_size - layout.size();
            } else {
                s.bytes_deallocated += layout.size() - new_size;
            }
            s.bytes_reallocated += new_size.wrapping_sub(layout.size()) as isize;
        });
        // SAFETY: `ptr` came from `System` with `layout`, and the caller guarantees `new_size`
        // is non-zero and does not overflow when rounded to `layout.align()`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// This thread's allocations since the region opened.
#[derive(Debug)]
pub struct Region {
    initial: Stats,
}

impl Region {
    pub fn new(_: ThreadCounting) -> Self {
        Self { initial: current() }
    }

    pub fn change(&self) -> Stats {
        current() - self.initial
    }

    pub fn change_and_reset(&mut self) -> Stats {
        let latest = current();
        let change = latest - self.initial;
        self.initial = latest;
        change
    }

    pub fn reset(&mut self) {
        self.initial = current();
    }
}
