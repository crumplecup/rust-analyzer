use std::{fmt, hash::Hash};

use intern::{Interned, InternedRef, impl_internable};
use macros::GenericTypeVisitable;
use rustc_type_ir::GenericTypeVisitable;

use super::relife::Handle;
use crate::{
    MemoryMap,
    next_solver::{Ty, impl_interned_handle},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Immutable)]
pub struct Allocation<'db> {
    interned: InternedRef<'db, AllocationInterned>,
}

crate::next_solver::relife::payload!(AllocationPayload<'a> = AllocationData<'a>);

impl salsa::Frozen for AllocationPayload {
    #[inline]
    fn frozen<'a>() -> salsa::NoInteriorMutability<AllocationData<'a>> {
        <AllocationData<'a> as salsa::frozen::Immutable>::immutable()
    }
}

impl<'db> Handle<'db> for Allocation<'db> {
    type Payload = AllocationPayload;

    #[inline]
    fn held(&self) -> salsa::Held<'db> {
        self.interned.held()
    }

    #[inline]
    fn stored(&self) -> &AllocationData<'static> {
        &self.interned.0
    }
}

impl<'db> Allocation<'db> {
    pub fn new(evidence: salsa::Uncollected<'db>, data: AllocationData<'db>) -> Self {
        Self {
            interned: Interned::new_gc(
                AllocationInterned(<Self as Handle<'db>>::erase(data)),
                evidence,
            ),
        }
    }
}

impl<'db> std::ops::Deref for Allocation<'db> {
    type Target = AllocationData<'db>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        Handle::payload(self)
    }
}

// SAFETY: manual impl is required in order to handle interned type
unsafe impl<'db, V: super::WorldExposer> GenericTypeVisitable<V> for Allocation<'db> {
    fn generic_visit_with(&self, visitor: &mut V) {
        if visitor.on_interned(self.interned).is_continue() {
            (**self).generic_visit_with(visitor);
        }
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

#[derive(PartialEq, Eq, Hash, GenericTypeVisitable)]
pub(super) struct AllocationInterned(AllocationData<'static>);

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

impl_internable!(gc; AllocationInterned);
impl_interned_handle!(AllocationInterned, Allocation);
