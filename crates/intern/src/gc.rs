//! Garbage collection of interned values.
//!
//! The GC is a simple mark-and-sweep GC: you first mark all storages, then the
//! GC visits them, and each live value they refer, recursively, then removes
//! those not marked. The sweep phase is done in parallel.

use std::{
    hash::Hash,
    marker::PhantomData,
    sync::{Mutex, PoisonError},
};

use dashmap::DashMap;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxBuildHasher;
use rustc_type_ir::GenericTypeVisitable;
use triomphe::{Arc, ThinArc};

use crate::{PoolRef, PoolSlice, Pooled, PooledSlice};

trait Storage {
    fn len(&self) -> usize;

    fn mark(&self, gc: &mut GarbageCollector);

    /// How many values are held by a count that no one has traced: held by something that is not found.
    fn counted_untraced(&self, gc: &GarbageCollector) -> usize;

    fn sweep(&self, gc: &GarbageCollector, sole: &salsa::Sole<'_>);
}

struct PooledStorage<F>(PhantomData<fn() -> F>);

impl<F: Pooled> Storage for PooledStorage<F> {
    fn len(&self) -> usize {
        F::storage().at_rest().len()
    }

    fn mark(&self, gc: &mut GarbageCollector) {
        for item in F::storage().at_rest() {
            let item = item.key();
            let addr = Arc::as_ptr(item).addr();
            if (salsa::is_pinned(item) || gc.marker.is_traced(addr)) && gc.marker.keep(addr) {
                (**item).generic_visit_with(&mut gc.marker);
            }
        }
    }

    fn counted_untraced(&self, gc: &GarbageCollector) -> usize {
        F::storage()
            .at_rest()
            .iter()
            .filter(|item| {
                let item = item.key();
                salsa::is_pinned(item) && !gc.marker.is_traced(Arc::as_ptr(item).addr())
            })
            .count()
    }

    fn sweep(&self, gc: &GarbageCollector, sole: &salsa::Sole<'_>) {
        gc.sweep_storage(F::storage().at_rest(), sole);
    }
}

struct PooledSliceStorage<F>(PhantomData<fn() -> F>);

impl<F: PooledSlice> Storage for PooledSliceStorage<F> {
    fn len(&self) -> usize {
        F::storage().at_rest().len()
    }

    fn mark(&self, gc: &mut GarbageCollector) {
        for item in F::storage().at_rest() {
            let item = item.key();
            let addr = ThinArc::as_ptr(item).addr();
            if (salsa::is_pinned(item) || gc.marker.is_traced(addr)) && gc.marker.keep(addr) {
                item.header.header.generic_visit_with(&mut gc.marker);
                item.slice.generic_visit_with(&mut gc.marker);
            }
        }
    }

    fn counted_untraced(&self, gc: &GarbageCollector) -> usize {
        F::storage()
            .at_rest()
            .iter()
            .filter(|item| {
                let item = item.key();
                salsa::is_pinned(item) && !gc.marker.is_traced(ThinArc::as_ptr(item).addr())
            })
            .count()
    }

    fn sweep(&self, gc: &GarbageCollector, sole: &salsa::Sole<'_>) {
        gc.sweep_storage(F::storage().at_rest(), sole);
    }
}

/// Every storage of a collected type that has been used, which is every storage that holds a value: a storage
/// registers itself when it is first used, which is before it can hold one. So the collector knows of every
/// value there is, and a value that a visitor reaches is in one of them.
static STORAGES: Mutex<Vec<&'static (dyn Storage + Send + Sync)>> = Mutex::new(Vec::new());

#[doc(hidden)]
pub fn register_pool<F: Pooled>() {
    STORAGES.lock().unwrap_or_else(PoisonError::into_inner).push(&PooledStorage::<F>(PhantomData));
}

#[doc(hidden)]
pub fn register_pool_slice<F: PooledSlice>() {
    STORAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(&PooledSliceStorage::<F>(PhantomData));
}

/// A collector of the storages that are registered when it is made.
pub struct GarbageCollector {
    /// What is kept, and what the walk of the database said: the visitor of every walk.
    marker: salsa::Marker,
    storages: Vec<&'static (dyn Storage + Send + Sync)>,
}

impl Default for GarbageCollector {
    fn default() -> Self {
        let storages = STORAGES.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Self { marker: salsa::Marker::default(), storages }
    }
}

impl GarbageCollector {
    /// How many values are held by a count that nothing traced said: held by something outside what the walk
    /// finds. A walk that finds everything that is kept in the database leaves exactly the values that are
    /// held elsewhere (by a local, a cache, a thread), which is what a collector that does not count has to
    /// be told of some other way.
    pub fn counted_untraced(&self) -> usize {
        self.storages.iter().map(|storage| storage.counted_untraced(self)).sum()
    }

    /// How many addresses a walk said.
    pub fn traced_len(&self) -> usize {
        self.marker.traced_len()
    }

    /// Frees the unreachable collected values. What makes it allowed is each of the arguments and the bounds:
    ///
    ///  - `_sole`: no database but the one that is exclusively borrowed exists, so no value is being made or held
    ///    that is not counted or found by the walk.
    ///  - The storages are the registered ones, which is every storage that holds a value.
    ///  - What a value reaches is walked, because a [`Collected`] type is [`GenericTypeVisitable`].
    ///  - What the database keeps was told to `self` by the walk made in [`collect_garbage`], which is the only
    ///    way to have `self` and `_sole` of one database.
    fn collect(mut self, sole: &salsa::Sole<'_>) {
        if cfg!(feature = "prevent-gc") {
            return;
        }

        let total_nodes = self.storages.iter().map(|storage| storage.len()).sum();
        self.marker.reset(total_nodes);

        let storages = std::mem::take(&mut self.storages);

        for &storage in &storages {
            storage.mark(&mut self);
        }

        // Miri doesn't support rayon.
        if cfg!(miri) {
            storages.iter().for_each(|storage| storage.sweep(&self, sole));
        } else {
            storages.par_iter().for_each(|storage| storage.sweep(&self, sole));
        }
    }

    fn sweep_storage<T: salsa::Shared + Hash + Eq + Send + Sync>(
        &self,
        storage: &DashMap<T, (), FxBuildHasher>,
        sole: &salsa::Sole<'_>,
    ) {
        // The storages are swept in parallel with each other, so this is serial within one. An entry that a holder
        // pins is kept by `retain_entry`, whatever the walk says.
        storage.retain(|item, ()| {
            salsa::retain_entry(item, sole, |unheld| self.marker.is_kept(unheld.address()))
        });
    }
}

/// What a visitor of the walk does with the values of a pool that it finds: keeps them, and walks what they reach.
pub trait MarkPooled {
    fn visit_pooled<F: Pooled>(&mut self, pooled: PoolRef<'_, F>);

    /// As [`Self::visit_pooled`], for a slice: the header and each element are walked.
    fn visit_pooled_slice<F: PooledSlice>(&mut self, pooled: PoolSlice<'_, F>);
}

impl MarkPooled for salsa::Marker {
    fn visit_pooled<F: Pooled>(&mut self, pooled: PoolRef<'_, F>) {
        // A value that is held is a root, and is walked from there (by the collection, which walks every held value).
        if !pooled.is_pinned() && self.keep(pooled.address()) {
            pooled.get().generic_visit_with(self);
        }
    }

    fn visit_pooled_slice<F: PooledSlice>(&mut self, pooled: PoolSlice<'_, F>) {
        if !pooled.is_pinned() && self.keep(pooled.address()) {
            let entry = pooled.get();
            entry.header.header.generic_visit_with(self);
            entry.slice.generic_visit_with(self);
        }
    }
}

/// What a collection saw of how the values it keeps are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GcReport {
    /// Whether anything was freed: it is not when another database exists.
    pub collected: bool,
    /// How many values the walk of the database found held by something it keeps: a type that holds a
    /// borrowed handle (`Ty<'db>`) is not `'static`, so the query macros require it to be `Retained`, and
    /// what it holds is found. Nothing but this walk keeps a value of the database.
    pub traced: usize,
    /// How many values are held by a count that the walk did not find. A count is made only by `leak`, for the
    /// values of the statics (`default_types`), so this is the number of those and is the same for every
    /// database; a different number is a value held by something that nothing says.
    pub counted_untraced: usize,
    /// How long the walk of the database took, and how long marking and sweeping took after it.
    pub walk: std::time::Duration,
    pub collect: std::time::Duration,
}

/// Frees the interned values that nothing refers to: those that are neither counted nor found by a walk of
/// what the database keeps.
///
/// `exclusive` is the proof that it is safe to. It holds the mutable borrow of the database (so no
/// type that was borrowed from it is alive, and the other handles were cancelled and drained), and the
/// walk is made through it. The interner is shared by every database of the process, so exclusive access to
/// one is not enough: `exclusive.sole()` says that there is no other database whose threads could hold a
/// type that is not counted, and that none can be made until it is dropped. With another database, nothing
/// is freed.
pub fn collect_garbage(exclusive: &mut salsa::Exclusive<'_>) -> GcReport {
    let mut gc = GarbageCollector::default();

    // What the database keeps is told to the collector before anything can change it: the walk is made through
    // `exclusive`, and nothing else uses the database until `gc` is done.
    let walk_started = std::time::Instant::now();
    exclusive.trace_handles(&mut gc.marker);
    let walk = walk_started.elapsed();
    let mut report = GcReport {
        collected: false,
        traced: gc.traced_len(),
        counted_untraced: gc.counted_untraced(),
        walk,
        collect: std::time::Duration::ZERO,
    };

    let Some(sole) = exclusive.sole() else {
        return report;
    };

    let collect_started = std::time::Instant::now();
    gc.collect(&sole);
    report.collect = collect_started.elapsed();
    report.collected = true;
    report
}
