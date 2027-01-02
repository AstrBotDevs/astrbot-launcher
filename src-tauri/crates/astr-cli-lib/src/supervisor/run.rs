//! Monotonic run identity for instance launches.
//!
//! Every launch gets its own [`RunId`]. Asynchronous results — monitor probes,
//! launch completion, stop outcomes — are checked against the run they belong
//! to, so a stale observation from a previous run can never rewrite a new run.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RunId(u64);

impl RunId {
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Monotonic run-id allocator shared by all instances of one supervisor.
#[derive(Debug, Default)]
pub struct RunIdAllocator {
    next: AtomicU64,
}

impl RunIdAllocator {
    pub fn allocate(&self) -> RunId {
        RunId(self.next.fetch_add(1, Ordering::Relaxed) + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocated_run_ids_are_unique_and_nonzero() {
        let allocator = RunIdAllocator::default();
        let a = allocator.allocate();
        let b = allocator.allocate();
        assert_ne!(a, b);
        assert!(a.get() > 0);
        assert!(b.get() > a.get());
    }
}
