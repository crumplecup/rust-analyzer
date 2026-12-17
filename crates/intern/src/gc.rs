//! Garbage collection of interned values.
//!
//! The GC is a simple mark-and-sweep GC: you first mark all storages, then the
//! GC visits them, and each live value they refer, recursively, then removes
//! those not marked. The sweep phase is done in parallel.

use std::{
    hash::Hash,
    marker::PhantomData,
    ops::ControlFlow,
    sync::{Mutex, PoisonError},
};

use dashmap::DashMap;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::{FxBuildHasher, FxHashSet};
use triomphe::{Arc, ThinArc};

use crate::{Internable, InternedRef, InternedSliceRef, SliceInternable};

// The proof that a value is alive while it is held is the rule of `mark` below, and is made here for both kinds of
// handle: a value whose strong count is more than the table's is a root (`strong_count > 1`), and the walk from a root
// marks everything it reaches. `sweep` removes only what `mark` did not reach. The tests of this module hold a value
// and collect, to show the rule (`simple_gc`, and `gc_visit` for what a held value reaches).

// SAFETY: An `Interned` holds a strong count, which is a root of `InternedStorage::mark`, and `sweep` keeps what
// `mark` reaches.
unsafe impl<T: Internable> salsa::Counted for crate::Interned<T> {}

// SAFETY: As for `Interned`, with `InternedSliceStorage::mark`.
unsafe impl<T: SliceInternable> salsa::Counted for crate::InternedSlice<T> {}

trait Storage {
    fn len(&self) -> usize;

    fn mark(&self, gc: &mut GarbageCollector);

    /// How many values are held by a count that no one has traced: held by something that is not found.
    fn counted_untraced(&self, gc: &GarbageCollector) -> usize;

    fn sweep(&self, gc: &GarbageCollector);
}

struct InternedStorage<T>(PhantomData<fn() -> T>);

impl<T: Internable + GcInternedVisit> Storage for InternedStorage<T> {
    fn len(&self) -> usize {
        T::storage().get().len()
    }

    fn mark(&self, gc: &mut GarbageCollector) {
        let storage = T::storage().get();
        for item in storage {
            let item = item.key();
            let addr = Arc::as_ptr(item).addr();
            if (Arc::strong_count(item) > 1 || gc.traced.contains(&addr)) && gc.alive.insert(addr) {
                item.visit_with(gc);
            }
        }
    }

    fn counted_untraced(&self, gc: &GarbageCollector) -> usize {
        T::storage()
            .get()
            .iter()
            .filter(|item| {
                let item = item.key();
                Arc::strong_count(item) > 1 && !gc.traced.contains(&Arc::as_ptr(item).addr())
            })
            .count()
    }

    fn sweep(&self, gc: &GarbageCollector) {
        let storage = T::storage().get();
        gc.sweep_storage(storage, |item| item.as_ptr().addr());
    }
}

struct InternedSliceStorage<T>(PhantomData<fn() -> T>);

impl<T: SliceInternable + GcInternedSliceVisit> Storage for InternedSliceStorage<T> {
    fn len(&self) -> usize {
        T::storage().get().len()
    }

    fn mark(&self, gc: &mut GarbageCollector) {
        let storage = T::storage().get();
        for item in storage {
            let item = item.key();
            let addr = ThinArc::as_ptr(item).addr();
            if (ThinArc::strong_count(item) > 1 || gc.traced.contains(&addr))
                && gc.alive.insert(addr)
            {
                T::visit_header(&item.header.header, gc);
                T::visit_slice(&item.slice, gc);
            }
        }
    }

    fn counted_untraced(&self, gc: &GarbageCollector) -> usize {
        T::storage()
            .get()
            .iter()
            .filter(|item| {
                let item = item.key();
                ThinArc::strong_count(item) > 1
                    && !gc.traced.contains(&ThinArc::as_ptr(item).addr())
            })
            .count()
    }

    fn sweep(&self, gc: &GarbageCollector) {
        let storage = T::storage().get();
        gc.sweep_storage(storage, |item| item.as_ptr().addr());
    }
}

pub trait GcInternedVisit {
    fn visit_with(&self, gc: &mut GarbageCollector);
}

pub trait GcInternedSliceVisit: SliceInternable {
    fn visit_header(header: &Self::Header, gc: &mut GarbageCollector);
    fn visit_slice(slice: &[Self::SliceType], gc: &mut GarbageCollector);
}

/// Every storage of a collected type that has been used, which is every storage that holds a value: a storage
/// registers itself when it is first used, which is before it can hold one. So the collector knows of every
/// value there is, and a value that a visitor reaches is in one of them.
static STORAGES: Mutex<Vec<&'static (dyn Storage + Send + Sync)>> = Mutex::new(Vec::new());

#[doc(hidden)]
pub fn register_storage<T: Internable + GcInternedVisit>() {
    const { assert!(T::USE_GC) };

    STORAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(&InternedStorage::<T>(PhantomData));
}

#[doc(hidden)]
pub fn register_slice_storage<T: SliceInternable + GcInternedSliceVisit>() {
    const { assert!(T::USE_GC) };

    STORAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(&InternedSliceStorage::<T>(PhantomData));
}

/// A collector of the storages that are registered when it is made.
pub struct GarbageCollector {
    alive: FxHashSet<usize>,
    /// The addresses of the values that a walk of what is kept said, which are kept as the counted are.
    traced: FxHashSet<usize>,
    storages: Vec<&'static (dyn Storage + Send + Sync)>,
}

impl Default for GarbageCollector {
    fn default() -> Self {
        let storages = STORAGES.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Self { alive: FxHashSet::default(), traced: FxHashSet::default(), storages }
    }
}

impl GarbageCollector {
    /// The value at `address` is held by something that has been found, so it and what it reaches are kept.
    pub fn add_traced(&mut self, address: usize) {
        self.traced.insert(address);
    }

    /// How many values are held by a count that nothing traced said: held by something outside what the walk
    /// finds. A walk that finds everything that is kept in the database leaves exactly the values that are
    /// held elsewhere (by a local, a cache, a thread), which is what a collector that does not count has to
    /// be told of some other way.
    pub fn counted_untraced(&self) -> usize {
        self.storages.iter().map(|storage| storage.counted_untraced(self)).sum()
    }

    /// How many addresses a walk said.
    pub fn traced_len(&self) -> usize {
        self.traced.len()
    }

    /// Collects unreachable GC-managed interned values.
    ///
    /// # Safety
    ///
    ///  - This cannot be called if there are some not-yet-recorded type values.
    ///  - [`GcInternedVisit`] and [`GcInternedSliceVisit`] must mark all values reachable from the node.
    pub unsafe fn collect(mut self) {
        if cfg!(feature = "prevent-gc") {
            return;
        }

        let total_nodes = self.storages.iter().map(|storage| storage.len()).sum();
        self.alive.clear();
        self.alive.reserve(total_nodes);

        let storages = std::mem::take(&mut self.storages);

        for &storage in &storages {
            storage.mark(&mut self);
        }

        // Miri doesn't support rayon.
        if cfg!(miri) {
            storages.iter().for_each(|storage| storage.sweep(&self));
        } else {
            storages.par_iter().for_each(|storage| storage.sweep(&self));
        }
    }

    pub fn mark_interned_alive<T: Internable>(
        &mut self,
        interned: InternedRef<'_, T>,
    ) -> ControlFlow<()> {
        const { assert!(T::USE_GC) };

        if interned.strong_count() > 1 {
            return ControlFlow::Break(());
        }
        let addr = interned.as_raw().addr();
        if !self.alive.insert(addr) { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }

    pub fn mark_interned_slice_alive<T: SliceInternable>(
        &mut self,
        interned: InternedSliceRef<'_, T>,
    ) -> ControlFlow<()> {
        const { assert!(T::USE_GC) };

        if interned.strong_count() > 1 {
            return ControlFlow::Break(());
        }
        let addr = interned.as_raw().addr();
        if !self.alive.insert(addr) { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }

    fn sweep_storage<T: Hash + Eq + Send + Sync>(
        &self,
        storage: &DashMap<T, (), FxBuildHasher>,
        get_addr: impl Fn(&T) -> usize + Send + Sync,
    ) {
        // The storages are swept in parallel with each other, so this is serial within one.
        storage.retain(|item, ()| self.alive.contains(&get_addr(item)));
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        GarbageCollector, GcInternedSliceVisit, GcInternedVisit, Interned, InternedSliceRef,
    };

    crate::impl_internable!(String);

    #[test]
    fn simple_interned() {
        let a = Interned::new("abc".to_owned());
        let b = Interned::new("abc".to_owned());
        assert_eq!(a, b);
        assert_eq!(a.as_ref(), b.as_ref());
        assert_eq!(a.as_ref(), a.as_ref());
        assert_eq!(a, a.clone());
        assert_eq!(a, a.clone().clone());
        assert_eq!(b.clone(), a.clone().clone());
        assert_eq!(*a, "abc");
        assert_eq!(*b, "abc");
        assert_eq!(b.as_ref().to_owned(), a);
        let c = Interned::new("def".to_owned());
        assert_ne!(a, c);
        assert_ne!(b, c);
        assert_ne!(b.as_ref(), c.as_ref());
        assert_eq!(*c.as_ref(), "def");
        drop(c);
        assert_eq!(*a, "abc");
        assert_eq!(*b, "abc");
        drop(a);
        assert_eq!(*b, "abc");
        drop(b);
    }

    #[test]
    fn simple_gc() {
        #[derive(Debug, PartialEq, Eq, Hash)]
        struct GcString(String);

        crate::impl_internable!(gc; GcString);

        impl GcInternedVisit for GcString {
            fn visit_with(&self, _gc: &mut GarbageCollector) {}
        }

        crate::impl_slice_internable!(gc; StringSlice, String, u32);
        type InternedSlice = crate::InternedSlice<StringSlice>;

        impl GcInternedSliceVisit for StringSlice {
            fn visit_header(_header: &Self::Header, _gc: &mut GarbageCollector) {}

            fn visit_slice(_slice: &[Self::SliceType], _gc: &mut GarbageCollector) {}
        }

        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let (a, d) = {
            let a = Interned::new_gc(GcString("abc".to_owned()), evidence).to_owned();
            let b = Interned::new_gc(GcString("abc".to_owned()), evidence).to_owned();
            assert_eq!(a, b);
            assert_eq!(a.as_ref(), b.as_ref());
            assert_eq!(a.as_ref(), a.as_ref());
            assert_eq!(a, a.clone());
            assert_eq!(a, a.clone().clone());
            assert_eq!(b.clone(), a.clone().clone());
            assert_eq!(a.0, "abc");
            assert_eq!(b.0, "abc");
            assert_eq!(b.as_ref().to_owned(), a);
            let c = Interned::new_gc(GcString("def".to_owned()), evidence).to_owned();
            assert_ne!(a, c);
            assert_ne!(b, c);
            assert_ne!(b.as_ref(), c.as_ref());
            assert_eq!(c.as_ref().0, "def");

            let d = InternedSlice::from_header_and_slice("abc".to_owned(), &[123, 456], evidence);
            let e = InternedSlice::from_header_and_slice("abc".to_owned(), &[123, 456], evidence);
            assert_eq!(d, e);
            assert_eq!(d.to_owned(), e.to_owned());
            assert_eq!(d.header.length, 2);
            assert_eq!(d.header.header, "abc");
            assert_eq!(d.slice, [123, 456]);
            (a, d.to_owned())
        };

        let gc = GarbageCollector::default();
        unsafe { gc.collect() };

        if !cfg!(feature = "prevent-gc") {
            assert_eq!(<GcString as crate::Internable>::storage().get().len(), 1);
            assert_eq!(<StringSlice as crate::SliceInternable>::storage().get().len(), 1);
        }
        assert_eq!(a.0, "abc");
        assert_eq!(d.header.length, 2);
        assert_eq!(d.header.header, "abc");
        assert_eq!(d.slice, [123, 456]);

        drop(a);
        drop(d);

        let gc = GarbageCollector::default();
        unsafe { gc.collect() };

        if !cfg!(feature = "prevent-gc") {
            assert_eq!(<GcString as crate::Internable>::storage().get().len(), 0);
            assert_eq!(<StringSlice as crate::SliceInternable>::storage().get().len(), 0);
        }
    }

    #[test]
    fn gc_visit() {
        #[derive(PartialEq, Eq, Hash)]
        struct GcInterned(InternedSliceRef<'static, StringSlice>);

        crate::impl_internable!(gc; GcInterned);

        impl GcInternedVisit for GcInterned {
            fn visit_with(&self, gc: &mut GarbageCollector) {
                _ = gc.mark_interned_slice_alive(self.0);
            }
        }

        crate::impl_slice_internable!(gc; StringSlice, String, i32);
        type InternedSlice = crate::InternedSlice<StringSlice>;

        impl GcInternedSliceVisit for StringSlice {
            fn visit_header(_header: &Self::Header, _gc: &mut GarbageCollector) {}

            fn visit_slice(_slice: &[Self::SliceType], _gc: &mut GarbageCollector) {}
        }

        // The handle is stored without a lifetime, so the evidence is of a database that is never dropped.
        let database: &'static salsa::DatabaseImpl =
            Box::leak(Box::new(salsa::DatabaseImpl::new()));
        let evidence = salsa::Uncollected::of_database(database);
        let outer = {
            let inner =
                InternedSlice::from_header_and_slice("abc".to_owned(), &[123, 456, 789], evidence);
            Interned::new_gc(GcInterned(inner), evidence).to_owned()
        };

        let gc = GarbageCollector::default();
        unsafe { gc.collect() };

        if !cfg!(feature = "prevent-gc") {
            assert_eq!(<GcInterned as crate::Internable>::storage().get().len(), 1);
            assert_eq!(<StringSlice as crate::SliceInternable>::storage().get().len(), 1);
        }
        assert_eq!(outer.0.header.header, "abc");
        assert_eq!(outer.0.slice, [123, 456, 789]);

        drop(outer);

        let gc = GarbageCollector::default();
        unsafe { gc.collect() };

        if !cfg!(feature = "prevent-gc") {
            assert_eq!(<GcInterned as crate::Internable>::storage().get().len(), 0);
            assert_eq!(<StringSlice as crate::SliceInternable>::storage().get().len(), 0);
        }
    }
}
