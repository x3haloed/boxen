//! Opt-in requested-byte counters for controlled allocator measurements.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

static LIVE: AtomicU64 = AtomicU64::new(0);
static ALLOCATED: AtomicU64 = AtomicU64::new(0);

struct Profile;

#[global_allocator]
static ALLOCATOR: Profile = Profile;

fn allocated(bytes: usize) {
    LIVE.fetch_add(bytes as u64, Relaxed);
    ALLOCATED.fetch_add(bytes as u64, Relaxed);
}

// The wrapped operations use the same system allocator and preserve its contracts.
unsafe impl GlobalAlloc for Profile {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            allocated(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            allocated(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as u64, Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !ptr.is_null() {
            LIVE.fetch_sub(layout.size() as u64, Relaxed);
            allocated(new_size);
        }
        ptr
    }
}

pub(crate) fn counters() -> (u64, u64) {
    (LIVE.load(Relaxed), ALLOCATED.load(Relaxed))
}
