use std::sync::atomic::{AtomicUsize, Ordering};

// Zero is reserved for the shared master bus and inert instance handles.
pub(super) fn new_owner() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("runtime owner identifiers exhausted")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ScopedId<T> {
    owner: usize,
    pub(super) slot: T,
}

impl<T: Copy> ScopedId<T> {
    pub(super) const fn new(owner: usize, slot: T) -> Self {
        Self { owner, slot }
    }

    pub(super) fn slot_in(self, owner: usize) -> Option<T> {
        (self.owner == owner).then_some(self.slot)
    }
}
