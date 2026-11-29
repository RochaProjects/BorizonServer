//! Shared positive entity-ID allocation for server-owned PLAY entities.

use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

#[derive(Clone, Debug)]
pub(crate) struct EntityIdAllocator {
    next: Arc<AtomicI64>,
}

impl Default for EntityIdAllocator {
    fn default() -> Self {
        Self {
            next: Arc::new(AtomicI64::new(1)),
        }
    }
}

impl EntityIdAllocator {
    pub(crate) fn allocate(&self) -> Result<i32, String> {
        let id = self
            .next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                (next <= i64::from(i32::MAX)).then_some(next + 1)
            })
            .map_err(|_| "PLAY entity ID space exhausted".to_owned())?;
        Ok(id as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn concurrent_allocations_are_unique_and_positive() {
        const THREADS: usize = 8;
        const IDS_PER_THREAD: usize = 512;
        let allocator = EntityIdAllocator::default();
        let workers: Vec<_> = (0..THREADS)
            .map(|_| {
                let allocator = allocator.clone();
                std::thread::spawn(move || {
                    (0..IDS_PER_THREAD)
                        .map(|_| allocator.allocate().unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let ids: Vec<_> = workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("ID allocator worker should complete"))
            .collect();
        let unique: HashSet<_> = ids.iter().copied().collect();
        assert_eq!(ids.len(), THREADS * IDS_PER_THREAD);
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|id| *id > 0));
        assert_eq!(unique, (1..=(THREADS * IDS_PER_THREAD) as i32).collect());
    }

    #[test]
    fn allocation_stops_at_i32_max_without_wrapping() {
        let allocator = EntityIdAllocator {
            next: Arc::new(AtomicI64::new(i64::from(i32::MAX))),
        };
        assert_eq!(allocator.allocate().unwrap(), i32::MAX);
        assert_eq!(
            allocator.allocate().unwrap_err(),
            "PLAY entity ID space exhausted"
        );
        assert_eq!(
            allocator.allocate().unwrap_err(),
            "PLAY entity ID space exhausted"
        );
    }
}
