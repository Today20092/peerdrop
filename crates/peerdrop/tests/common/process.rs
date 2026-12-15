//! What this process holds: the bytes it allocated and the handles it has
//! open. A test or benchmark that wants the bytes installs the counter:
//!
//! ```ignore
//! #[global_allocator]
//! static COUNTING: process::Counting = process::Counting;
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Bytes allocated now, by this process.
static NOW: AtomicUsize = AtomicUsize::new(0);

pub struct Counting;

// SAFETY: it hands every call on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        NOW.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

/// Bytes allocated now, if [`Counting`] is the allocator.
pub fn allocated() -> usize {
    NOW.load(Relaxed)
}

/// The handles, or file descriptors, this process has open.
pub fn handles() -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut count = 0;
        // SAFETY: the pseudo handle of this process, and a place for the count.
        assert_ne!(
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) },
            0
        );
        count as usize
    }
    #[cfg(unix)]
    std::fs::read_dir("/dev/fd").unwrap().count()
}
