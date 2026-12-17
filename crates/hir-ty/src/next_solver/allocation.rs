use std::{fmt, hash::Hash};

use intern::{PoolRef, impl_pooled};
use macros::GenericTypeVisitable;

use crate::{
    MemoryMap,
    next_solver::{Ty, impl_pooled_handle},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Immutable, GenericTypeVisitable)]
pub struct Allocation<'db> {
    interned: PoolRef<'db, AllocationPool>,
}

/// The values of allocations, which a collection frees.
pub(super) struct AllocationPool;

impl<'db> Allocation<'db> {
    pub fn new(evidence: salsa::Uncollected<'db>, data: AllocationData<'db>) -> Self {
        Self { interned: PoolRef::new(AllocationInterned(data), evidence) }
    }
}

impl<'db> std::ops::Deref for Allocation<'db> {
    type Target = AllocationData<'db>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.interned.get().0
    }
}

impl fmt::Debug for Allocation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let AllocationData { ty, memory, memory_map } = &**self;
        f.debug_struct("Allocation")
            .field("ty", ty)
            .field("memory", memory)
            .field("memory_map", memory_map)
            .finish()
    }
}

#[derive(PartialEq, Eq, Hash, GenericTypeVisitable, salsa::Immutable)]
pub(super) struct AllocationInterned<'db>(AllocationData<'db>);

#[derive(Debug, PartialEq, Eq, GenericTypeVisitable, salsa::Immutable)]
pub struct AllocationData<'db> {
    pub ty: Ty<'db>,
    #[immutable(static_type)]
    pub memory: Box<[u8]>,
    pub memory_map: MemoryMap<'db>,
}

impl<'db> Hash for AllocationData<'db> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let Self { ty, memory, memory_map: _ } = self;
        ty.hash(state);
        memory.hash(state);
    }
}

impl_pooled!(AllocationPool, AllocationInterned);
impl_pooled_handle!(Allocation);
