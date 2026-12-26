//! Threads for script VUs, whose stacks shrink again while the VU sleeps.
//!
//! Loading a script and making a request take some 50 KB of stack. A thread keeps
//! what it once touched, and most VUs of a large test are asleep at any time.

use std::cell::Cell;

const SIZE: usize = 2 << 20;

thread_local! {
    /// The lowest address that is certainly part of this thread's stack; 0 on
    /// threads that did not come from [`spawn`].
    static LOWEST: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn spawn(run: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let thread = std::thread::Builder::new()
        .name("loadr-vu".to_string())
        .stack_size(SIZE);
    thread.spawn(move || {
        let top = 0u8;
        // The system keeps some of `SIZE` above and below for itself.
        LOWEST.set(std::ptr::from_ref(&top) as usize - SIZE / 2);
        run();
    })?;
    Ok(())
}

/// Return the memory of the unused part of this thread's stack.
#[inline(never)]
pub(crate) fn release() {
    #[cfg(target_os = "linux")]
    {
        let page = rustix::param::page_size();
        let here = 0u8;
        let lowest = LOWEST.get().next_multiple_of(page);
        // The functions called below use what lies just under `here`.
        let end = (std::ptr::from_ref(&here) as usize - 4096) / page * page;
        if LOWEST.get() == 0 || end <= lowest {
            return;
        }
        // SAFETY: the range is this thread's own stack below everything in use.
        // Its contents are lost, and nothing reads there before writing.
        let released = unsafe {
            use rustix::mm::{madvise, Advice};
            madvise(lowest as *mut _, end - lowest, Advice::LinuxDontNeed)
        };
        if let Err(e) = released {
            tracing::debug!(error = %e, "could not return unused stack memory");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[inline(never)]
    fn fill(depth: usize) -> usize {
        let block = std::hint::black_box([depth as u8; 4096]);
        if depth == 0 {
            return 0;
        }
        fill(depth - 1) + usize::from(block[7] == depth as u8)
    }

    /// Resident pages of the 512 KB below the caller.
    fn resident() -> usize {
        use std::os::unix::fs::FileExt as _;
        let here = 0u8;
        let page = std::ptr::from_ref(&here) as u64 / 4096;
        let map = std::fs::File::open("/proc/self/pagemap").expect("pagemap");
        let mut entries = [0u8; 8 * 128];
        map.read_exact_at(&mut entries, (page - 128) * 8)
            .expect("entries");
        entries.chunks(8).filter(|e| e[7] & 0x80 != 0).count()
    }

    #[test]
    fn releases_what_is_unused_and_keeps_the_rest() {
        release(); // Not one of our threads: does nothing.
        let (send, receive) = std::sync::mpsc::channel();
        spawn(move || {
            let kept = std::hint::black_box([42u8; 20_000]);
            assert_eq!(fill(100), 100);
            let before = resident();
            release();
            let after = resident();
            assert_eq!(fill(100), 100);
            let _ = send.send((before, after, kept.iter().all(|b| *b == 42)));
        })
        .expect("thread");
        let (before, after, kept) = receive.recv().expect("result");
        assert!(before >= 100 && after <= 8, "{before} then {after} pages");
        assert!(kept);
    }
}
