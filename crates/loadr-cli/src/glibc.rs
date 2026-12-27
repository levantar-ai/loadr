//! glibc's allocator. Where V8 compresses its pointers (see
//! `loadr-js/Cargo.toml`) its library replaces `malloc`, and `__libc_malloc` too,
//! with one that all threads queue for, and every request allocates.

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

extern "C" {
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}

struct Functions {
    malloc: unsafe extern "C" fn(usize) -> *mut c_void,
    calloc: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    realloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    memalign: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}

fn glibc() -> &'static Functions {
    static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
    FUNCTIONS.get_or_init(|| {
        let find = |name: &CStr| {
            /// `RTLD_NEXT`: skip this program, so the replacements in it.
            const NEXT: *mut c_void = -1_isize as *mut c_void;
            // SAFETY: `name` ends in a null byte.
            let function = unsafe { dlsym(NEXT, name.as_ptr()) };
            if function.is_null() {
                // Not a panic, which would allocate.
                std::process::abort();
            }
            function
        };
        // SAFETY: the fields have the types that glibc documents.
        #[allow(clippy::missing_transmute_annotations)]
        unsafe {
            use std::mem::transmute;
            Functions {
                malloc: transmute(find(c"malloc")),
                calloc: transmute(find(c"calloc")),
                realloc: transmute(find(c"realloc")),
                memalign: transmute(find(c"memalign")),
                free: transmute(find(c"free")),
            }
        }
    })
}

/// What glibc aligns every block to.
const ALIGN: usize = 16;

pub struct Malloc;

// SAFETY: the functions are used as glibc documents them. All blocks come from
// and go back to them.
unsafe impl GlobalAlloc for Malloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe {
            if layout.align() <= ALIGN {
                (glibc().malloc)(layout.size()).cast()
            } else {
                (glibc().memalign)(layout.align(), layout.size()).cast()
            }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe {
            if layout.align() <= ALIGN {
                return (glibc().calloc)(1, layout.size()).cast();
            }
            let block = self.alloc(layout);
            if !block.is_null() {
                block.write_bytes(0, layout.size());
            }
            block
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        unsafe {
            if layout.align() <= ALIGN {
                return (glibc().realloc)(block.cast(), size).cast();
            }
            let new = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !new.is_null() {
                new.copy_from_nonoverlapping(block, layout.size().min(size));
                self.dealloc(block, layout);
            }
            new
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, _: Layout) {
        unsafe { (glibc().free)(block.cast()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_aligned_zeroed_and_keep_their_contents() {
        for align in [1, 16, 64, 4096] {
            let layout = Layout::from_size_align(100, align).expect("layout");
            // SAFETY: the block is only used within its size and freed once.
            unsafe {
                let block = Malloc.alloc_zeroed(layout);
                assert_eq!(block as usize % align, 0);
                assert!((0..100).all(|i| block.add(i).read() == 0));
                block.add(99).write(7);
                let block = Malloc.realloc(block, layout, 10_000);
                assert_eq!((block as usize % align, block.add(99).read()), (0, 7));
                let layout = Layout::from_size_align_unchecked(10_000, align);
                Malloc.dealloc(block, layout);
            }
        }
    }
}
