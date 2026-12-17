//! Interned slices that a collection frees, read at the lifetime of the borrow that made the handle.
//!
//! This is [`crate::pool`] for a header and a slice of elements, in one allocation behind a thin pointer. The elements hold
//! handles of the pool, and are written at the lifetime of those ([`PooledSlice::Elem`]); what is at rest in the table is
//! `Elem<'static>`.
//!
//! What a handle names is alive for `'db`, and that is a type, not a comment: [`Live<'db>`] is the proof, it is held by the
//! handle, and a handle cannot be made without one. A `Live` is minted from the evidence that no collection runs
//! ([`salsa::Uncollected`]), from the borrow of a holder that keeps the entry, or from a holder that is given up for good.
//! Everything that reads through the address takes the `Live` that says it may.

use std::{
    ffi::c_void,
    fmt::{self, Debug},
    hash::{BuildHasher, Hash, Hasher},
    marker::PhantomData,
    mem::ManuallyDrop,
    ptr::NonNull,
    sync::OnceLock,
};

use dashmap::{DashMap, SharedValue};
use hashbrown::raw::RawTable;
use rustc_hash::FxBuildHasher;
use rustc_type_ir::GenericTypeVisitable;
use triomphe::{HeaderSlice, HeaderWithLength, ThinArc};

/// The table of a kind of slice, at the lifetime of the handles that its elements hold.
type MapAt<'db, F> =
    DashMap<ThinArc<<F as PooledSlice>::Header, <F as PooledSlice>::Elem<'db>>, (), FxBuildHasher>;
type Guard<'db, F> = dashmap::RwLockWriteGuard<
    'db,
    RawTable<(ThinArc<<F as PooledSlice>::Header, <F as PooledSlice>::Elem<'db>>, SharedValue<()>)>,
>;
/// What a handle reads: the header with its length, and the elements.
pub type Pointee<'db, F> =
    HeaderSlice<HeaderWithLength<<F as PooledSlice>::Header>, [<F as PooledSlice>::Elem<'db>]>;

/// A kind of slice of a pool: a header, and elements that are a family of the lifetime of the handles they hold.
pub trait PooledSlice: Sized + 'static {
    type Header: Eq + Hash + Send + Sync + GenericTypeVisitable<salsa::Marker> + 'static;

    /// An element, at the lifetime that its handles are of.
    type Elem<'db>: Copy + Eq + Hash + Send + Sync + GenericTypeVisitable<salsa::Marker>;

    /// The evidence that an element cannot be written through a shared reference, at every lifetime: what is read at a
    /// lifetime other than the one it was made at cannot be written back.
    fn frozen<'a>() -> salsa::NoInteriorMutability<Self::Elem<'a>>;

    fn storage() -> &'static PoolSliceStorage<Self>;
}

/// The proof that the entries of a pool of slices that a handle of `'db` names are alive for `'db`.
///
/// It has no size, and no way to be made but the four below, each of which is a reason that the entry cannot be freed
/// for `'db`: no collection runs, a holder keeps it for as long as it is borrowed, or a count of it is never given back.
/// It is invariant in `'db`, as a handle is.
pub struct Live<'db>(PhantomData<fn(&'db ()) -> &'db ()>);

impl Clone for Live<'_> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for Live<'_> {}

impl<'db> Live<'db> {
    /// No collection runs for `'db`.
    #[inline]
    fn of_uncollected(_evidence: salsa::Uncollected<'db>) -> Self {
        Live(PhantomData)
    }

    /// A holder keeps the entry for as long as it is borrowed, and a collection frees only what is not kept.
    #[inline]
    fn of_holder<F: PooledSlice>(_holder: &'db PoolSliceOwned<F>) -> Self {
        Live(PhantomData)
    }

    /// The holder is given up with its count, which is never lowered, so nothing frees the entry.
    #[inline]
    fn forever<F: PooledSlice>(holder: PoolSliceOwned<F>) -> Live<'static> {
        std::mem::forget(holder);
        Live(PhantomData)
    }
}

impl Live<'static> {
    /// An entry that is alive for ever is alive for any lifetime.
    #[inline]
    fn shrink<'b>(self) -> Live<'b> {
        Live(PhantomData)
    }
}

/// The family of the elements of a [`PooledSlice`], for what salsa says of families.
pub struct ElemFamily<F>(PhantomData<fn() -> F>);

impl<F: PooledSlice> salsa::Family for ElemFamily<F> {
    type At<'db> = F::Elem<'db>;
}

impl<F: PooledSlice> salsa::Frozen for ElemFamily<F> {
    #[inline]
    fn frozen<'a>() -> salsa::NoInteriorMutability<F::Elem<'a>> {
        F::frozen()
    }
}

/// The table of a kind of slice, which is static.
pub struct PoolSliceStorage<F: PooledSlice> {
    map: OnceLock<MapAt<'static, F>>,
    /// Run when the storage is first used, which is before it holds a value: the collector knows of the storage then.
    on_init: fn(),
}

impl<F: PooledSlice> PoolSliceStorage<F> {
    pub const fn new(register: fn()) -> Self {
        Self { map: OnceLock::new(), on_init: register }
    }

    /// The table as it is at rest, which is what the collection walks and frees from.
    pub(crate) fn at_rest(&'static self) -> &'static MapAt<'static, F> {
        self.map.get_or_init(|| {
            (self.on_init)();
            DashMap::with_capacity_and_hasher(
                (64 * 1024) / size_of::<F::Elem<'static>>().max(1),
                Default::default(),
            )
        })
    }

    /// The table for the length of a borrow of a database.
    #[inline]
    fn epoch<'db>(&'static self, evidence: salsa::Uncollected<'db>) -> &'db MapAt<'db, F> {
        door::view::<F>(self.at_rest(), evidence)
    }
}

/// A handle to a slice of the pool, for as long as `'db` says that no collection runs.
///
/// It is the address of the entry and the proof that the entry is alive. It is invariant in `'db`, as the handles it holds
/// are, and it is `Send` and `Sync` as a count of the entry is.
pub struct PoolSlice<'db, F: PooledSlice> {
    /// The address of a `ThinArc<F::Header, F::Elem<'_>>` that is in a table. The count's layout does not depend on the
    /// lifetime.
    addr: NonNull<c_void>,
    live: Live<'db>,
    _marker: PhantomData<(ThinArc<F::Header, F::Elem<'db>>, fn() -> F)>,
}

// SAFETY: The handle is a pointer to a count of a header and elements that are `Send + Sync` (the bounds of
// `PooledSlice`), which is what a `ThinArc` of them is; it adds a proof with no size.
unsafe impl<F: PooledSlice> Send for PoolSlice<'_, F> {}
// SAFETY: As above.
unsafe impl<F: PooledSlice> Sync for PoolSlice<'_, F> {}

impl<'db, F: PooledSlice> PoolSlice<'db, F> {
    /// Interns a header and a slice, whose elements hold handles of `'db`.
    #[inline]
    pub fn new(
        header: F::Header,
        slice: &[F::Elem<'db>],
        evidence: salsa::Uncollected<'db>,
    ) -> Self {
        let (addr, ()) = insert::<F, ()>(F::storage(), evidence, header, slice, |_| ());
        Self::of_entry(addr, Live::of_uncollected(evidence))
    }

    /// A slice that is kept for good, which nothing frees: for what lives in a static.
    #[inline]
    pub fn new_leaked(header: F::Header, slice: &[F::Elem<'static>]) -> PoolSlice<'static, F> {
        let map = F::storage().at_rest();
        // The count is taken under the lock of the shard, where the entry is in the table, and is given up with its
        // holder: it is never lowered, so nothing frees the entry.
        let (addr, pinned) = insert_in::<F, _>(map, header, slice, |arc| PoolSliceOwned::<F> {
            pinned: salsa::Pinned::of_entry(arc),
        });
        PoolSlice::of_entry(addr, Live::forever(pinned))
    }

    #[inline]
    fn of_entry(addr: NonNull<c_void>, live: Live<'db>) -> Self {
        Self { addr, live, _marker: PhantomData }
    }

    /// The header and the elements: the elements hold handles of `'db`, which is the lifetime that this is of.
    #[inline]
    pub fn get(self) -> &'db Pointee<'db, F> {
        door::read::<F>(self.addr, self.live)
    }

    /// Where the entry is: what a collector that is told of a value by a walk finds it by.
    #[inline]
    pub fn address(self) -> usize {
        self.addr.as_ptr().addr()
    }

    /// This slice held by a count, which a collection does not free.
    #[inline]
    pub fn to_owned(self) -> PoolSliceOwned<F> {
        PoolSliceOwned { pinned: door::pin::<F>(self.addr, self.live) }
    }

    #[inline]
    pub(crate) fn is_pinned(self) -> bool {
        door::with_arc::<F, _>(self.addr, self.live, salsa::is_pinned)
    }

    /// This slice kept for good: a count of it is taken that is never lowered, so nothing frees it. It is for what lives
    /// in a static.
    #[inline]
    pub fn leak(self) -> PoolSlice<'static, F> {
        PoolSlice::of_entry(self.addr, Live::forever(self.to_owned()))
    }

    /// This slice for as long as `evidence` says that no collection runs, whatever lifetime it is of now.
    ///
    /// A handle that is in hand is of a lifetime that the present is in, and so is the evidence, so no collection has
    /// freed it, and none runs for as long as the evidence says.
    #[inline]
    pub fn alive<'b>(self, evidence: salsa::Uncollected<'b>) -> PoolSlice<'b, F> {
        PoolSlice::of_entry(self.addr, Live::of_uncollected(evidence))
    }
}

impl<F: PooledSlice> PoolSlice<'static, F> {
    /// A slice that is kept for good is alive for any lifetime, and what it holds is too.
    ///
    /// What is read of it at the shorter lifetime is read through a shared reference to elements that cannot be written
    /// through, which [`salsa::frozen::shrink_slice`]'s evidence says: [`PooledSlice::frozen`] is required of every kind.
    #[inline]
    pub fn shrink<'db>(self) -> PoolSlice<'db, F> {
        PoolSlice::of_entry(self.addr, self.live.shrink())
    }
}

// SAFETY: The contract is that every field is visited, so that what a value reaches is found. A handle has one thing
// that it reaches, the entry that it names, and it is told to the visitor, which keeps it and walks the header and the
// elements. As for `PoolRef`, no type has a walk of its own to get that wrong.
unsafe impl<V: crate::MarkPooled, F: PooledSlice> GenericTypeVisitable<V> for PoolSlice<'_, F> {
    fn generic_visit_with(&self, visitor: &mut V) {
        visitor.visit_pooled_slice(*self);
    }
}

impl<F: PooledSlice> Clone for PoolSlice<'_, F> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<F: PooledSlice> Copy for PoolSlice<'_, F> {}

/// Compares by address.
impl<F: PooledSlice> Hash for PoolSlice<'_, F> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.address());
    }
}

impl<F: PooledSlice> PartialEq for PoolSlice<'_, F> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.addr == other.addr
    }
}

impl<F: PooledSlice> Eq for PoolSlice<'_, F> {}

/// By address: the elements hold handles, which are as deep as the values are.
impl<F: PooledSlice> Debug for PoolSlice<'_, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PoolSlice").field(&format_args!("{:#x}", self.address())).finish()
    }
}

impl<'db, F: PooledSlice> salsa::frozen::Immutable for PoolSlice<'db, F> {
    #[inline]
    fn immutable() -> salsa::NoInteriorMutability<Self> {
        // The handle is an address, and a proof with no size; what the address names is a count of elements that cannot
        // be written through (`F::frozen`), and nothing else of the entry is written after it is made.
        let _elements = F::frozen::<'db>();
        salsa::frozen::of_part(
            salsa::frozen::plain::<NonNull<c_void>>(),
            salsa::same_size!(Self, NonNull<c_void>),
        )
    }
}

/// A slice of the pool held by a count: a collection keeps it, and what it reaches. It is at rest, so it has no lifetime.
pub struct PoolSliceOwned<F: PooledSlice> {
    pinned: salsa::Pinned<ThinArc<F::Header, F::Elem<'static>>>,
}

impl<F: PooledSlice> PoolSliceOwned<F> {
    /// The slice, for as long as `evidence` says that no collection runs.
    ///
    /// That can be longer than `self` is borrowed: a value that is held is not freed by anything but a collection.
    #[inline]
    pub fn reopen<'db>(&self, evidence: salsa::Uncollected<'db>) -> PoolSlice<'db, F> {
        PoolSlice::of_entry(self.addr(), Live::of_uncollected(evidence))
    }

    #[inline]
    pub fn as_ref(&self) -> PoolSlice<'_, F> {
        PoolSlice::of_entry(self.addr(), Live::of_holder(self))
    }

    #[inline]
    fn addr(&self) -> NonNull<c_void> {
        door::addr_of(self.pinned.arc())
    }
}

impl<F: PooledSlice> Clone for PoolSliceOwned<F> {
    #[inline]
    fn clone(&self) -> Self {
        Self { pinned: self.pinned.clone() }
    }
}

impl<F: PooledSlice> PartialEq for PoolSliceOwned<F> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.addr() == other.addr()
    }
}

impl<F: PooledSlice> Eq for PoolSliceOwned<F> {}

impl<F: PooledSlice> Hash for PoolSliceOwned<F> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.addr().as_ptr().addr());
    }
}

/// Finds the header and slice in the table, or adds them, and names the entry.
///
/// This is where the table is written, so what the table is typed at is what the elements are: both are `'db`.
///
/// `under_lock` is run on the entry while the shard is locked, which is a time that it cannot be freed: it is how a
/// count is taken of an entry that has no handle yet.
/// The hash of an entry, from its header and its elements. It is the one hash of the table: the lookup and the rehash of a grown
/// table both compute it here, so they cannot differ (the table is never hashed by its own `Hash` for the key). It is the stream
/// that a `ThinArc` of the same header and elements hashes to: the header, then the slice with its length.
#[inline]
fn hash_entry<H: Hash, T: Hash>(hasher: &FxBuildHasher, header: &H, slice: &[T]) -> u64 {
    let mut state = hasher.build_hasher();
    header.hash(&mut state);
    slice.hash(&mut state);
    state.finish()
}

#[inline(always)]
fn insert_in<'db, F: PooledSlice, R>(
    map: &'db MapAt<'db, F>,
    header: F::Header,
    slice: &[F::Elem<'db>],
    under_lock: impl FnOnce(&ThinArc<F::Header, F::Elem<'db>>) -> R,
) -> (NonNull<c_void>, R) {
    let hash = hash_entry(map.hasher(), &header, slice);
    let shard_idx = map.determine_shard(hash as usize);
    let mut shard: Guard<'db, F> = map.shards()[shard_idx].write();
    // Atomically, check whether the slice is in the table, and if not, add it. This is under the lock of the shard, so
    // another thread cannot add it between the check and the add.
    let bucket = match shard.find_or_find_insert_slot(
        hash,
        |(other, _)| other.header.header == header && other.slice == *slice,
        |(x, _)| hash_entry(map.hasher(), &x.header.header, &x.slice),
    ) {
        Ok(bucket) => bucket,
        // SAFETY: The slot came from `find_or_find_insert_slot()`, and the table was not modified since then.
        Err(slot) => unsafe {
            shard.insert_in_slot(
                hash,
                slot,
                (ThinArc::from_header_and_slice(header, slice), SharedValue::new(())),
            )
        },
    };
    // SAFETY: The bucket was found or made just now, under the lock, so it is in the table.
    let arc: &ThinArc<F::Header, F::Elem<'db>> = unsafe { &bucket.as_ref().0 };
    (door::addr_of(arc), under_lock(arc))
}

/// [`insert_in`] for the table of a borrow of a database. It is not inlined, and takes the storage and not the table: the check
/// that the table is made is made in it, where one call site and not each of them has it.
#[inline(never)]
fn insert<'db, F: PooledSlice, R>(
    storage: &'static PoolSliceStorage<F>,
    evidence: salsa::Uncollected<'db>,
    header: F::Header,
    slice: &[F::Elem<'db>],
    under_lock: impl FnOnce(&ThinArc<F::Header, F::Elem<'db>>) -> R,
) -> (NonNull<c_void>, R) {
    let map = storage.epoch(evidence);
    // The slice that is not empty is the common one, and the compiler knows it from here on: that is one test, where the hash
    // and the comparison would each make their own. The empty slice has its own copy, out of line.
    if slice.is_empty() {
        return insert_empty::<F, R>(map, header, under_lock);
    }
    insert_in::<F, R>(map, header, slice, under_lock)
}

/// [`insert_in`] for the empty slice.
#[cold]
#[inline(never)]
fn insert_empty<'db, F: PooledSlice, R>(
    map: &'db MapAt<'db, F>,
    header: F::Header,
    under_lock: impl FnOnce(&ThinArc<F::Header, F::Elem<'db>>) -> R,
) -> (NonNull<c_void>, R) {
    insert_in::<F, R>(map, header, &[], under_lock)
}

/// The only code of this module that changes a lifetime, or reads through an address.
mod door {
    use super::*;

    /// Where the entry that a count names is. It is the address that `ThinArc::from_raw` takes back.
    #[inline]
    pub(super) fn addr_of<H, T>(arc: &ThinArc<H, T>) -> NonNull<c_void> {
        NonNull::new(ThinArc::as_ptr(arc).cast_mut()).expect("the address of a count is never null")
    }

    /// The table at rest, read for the length of a borrow.
    ///
    /// The entries hold handles of the lifetime that they were made at, which is a borrow that has ended: a collection
    /// did not run since, because it needs the database exclusively and a borrow was alive, so what they name is in the
    /// table still. And what a collection finds and keeps is what an entry reaches, so a handle in an entry that is kept is
    /// of an entry that is kept. What is written through the view is an entry of `'db`, which sits where one of an older
    /// lifetime is: it holds only handles of entries that stay for as long as it does, and the layout of the table does
    /// not depend on the lifetime.
    #[inline]
    pub(super) fn view<'db, F: PooledSlice>(
        at_rest: &'static MapAt<'static, F>,
        _evidence: salsa::Uncollected<'db>,
    ) -> &'db MapAt<'db, F> {
        // SAFETY: As above. `_evidence` is the borrow that no collection runs for, and the table is the registered one
        // that the collection walks, because `at_rest` is the only way to a table (it registers it).
        unsafe { std::mem::transmute::<&'static MapAt<'static, F>, &'db MapAt<'db, F>>(at_rest) }
    }

    /// What a handle names, read for as long as the proof says it is alive.
    #[inline]
    pub(super) fn read<'db, F: PooledSlice>(
        addr: NonNull<c_void>,
        _live: Live<'db>,
    ) -> &'db Pointee<'db, F> {
        // SAFETY: `addr` is that of a `ThinArc` in a table, which a handle holds, and `_live` is the proof that it is alive
        // for `'db`, which cannot be made without a reason that nothing frees it. The count that `ManuallyDrop` holds is not
        // one that was taken, so it is not given back. The layout of the count does not depend on the lifetime, and the
        // elements cannot be written through (`PooledSlice::frozen`).
        unsafe {
            let arc = ManuallyDrop::new(ThinArc::<F::Header, F::Elem<'db>>::from_raw(
                addr.as_ptr().cast_const(),
            ));
            &*std::ptr::from_ref::<Pointee<'db, F>>(&**arc)
        }
    }

    /// The count of an entry, for the length of the call.
    #[inline]
    pub(super) fn with_arc<F: PooledSlice, R>(
        addr: NonNull<c_void>,
        _live: Live<'_>,
        f: impl FnOnce(&ThinArc<F::Header, F::Elem<'static>>) -> R,
    ) -> R {
        // SAFETY: As for `read`: the entry is alive, and the layout of the count does not depend on the lifetime.
        let arc = unsafe {
            ManuallyDrop::new(ThinArc::<F::Header, F::Elem<'static>>::from_raw(
                addr.as_ptr().cast_const(),
            ))
        };
        f(&arc)
    }

    /// A count of an entry, to be held beyond the borrow it was found in.
    ///
    /// A held entry is a root of the collection, which keeps it and what it reaches, and so is valid at any later
    /// lifetime. The proof is the handle's.
    #[inline]
    pub(super) fn pin<F: PooledSlice>(
        addr: NonNull<c_void>,
        live: Live<'_>,
    ) -> salsa::Pinned<ThinArc<F::Header, F::Elem<'static>>> {
        with_arc::<F, _>(addr, live, salsa::Pinned::of_entry)
    }
}

/// Implements [`PooledSlice`] for a marker: `impl_pooled_slice!(TysPool, (), 'db, Ty<'db>)`, or with the evidence of the
/// element: `impl_pooled_slice!(TysPool, (), 'db, Ty<'db>, ty_evidence)`. An element that is not given evidence derives
/// `salsa::Immutable`.
#[macro_export]
#[doc(hidden)]
macro_rules! _impl_pooled_slice {
    ($family:ty, $header:ty, $lt:lifetime, $elem:ty $(,)?) => {
        $crate::impl_pooled_slice!(
            $family,
            $header,
            $lt,
            $elem,
            <$elem as ::salsa::frozen::Immutable>::immutable
        );
    };
    ($family:ty, $header:ty, $lt:lifetime, $elem:ty, $evidence:expr $(,)?) => {
        impl $crate::PooledSlice for $family {
            type Header = $header;
            type Elem<$lt> = $elem;

            #[inline]
            fn frozen<$lt>() -> ::salsa::NoInteriorMutability<Self::Elem<$lt>> {
                ($evidence)()
            }

            fn storage() -> &'static $crate::PoolSliceStorage<Self> {
                static STORAGE: $crate::PoolSliceStorage<$family> =
                    $crate::PoolSliceStorage::new($crate::register_pool_slice::<$family>);
                &STORAGE
            }
        }
    };
}
pub use crate::_impl_pooled_slice as impl_pooled_slice;

#[cfg(test)]
mod tests {
    use macros::GenericTypeVisitable;
    use salsa::Database as _;

    use super::*;
    use crate::{PoolRef, Pooled, collect_garbage};

    /// A value of a pool that a slice holds handles of.
    #[derive(Hash, PartialEq, Eq, GenericTypeVisitable, salsa::Immutable)]
    struct Leaf<'db>(u32, PhantomData<&'db ()>);

    struct Leaves;

    crate::impl_pooled!(Leaves, Leaf);

    /// Slices of those handles, with a number as the header.
    struct Row;

    crate::impl_pooled_slice!(Row, u32, 'db, PoolRef<'db, Leaves>);

    fn leaf<'db>(n: u32, evidence: salsa::Uncollected<'db>) -> PoolRef<'db, Leaves> {
        PoolRef::new(Leaf(n, PhantomData), evidence)
    }

    #[test]
    fn a_slice_is_interned_once_and_read_with_the_handles_it_holds() {
        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let (a, b) = (leaf(1, evidence), leaf(2, evidence));
        let x = PoolSlice::<Row>::new(7, &[a, b], evidence);
        let y = PoolSlice::<Row>::new(7, &[leaf(1, evidence), leaf(2, evidence)], evidence);
        let z = PoolSlice::<Row>::new(8, &[a, b], evidence);
        assert_eq!(x, y);
        assert_ne!(x, z);
        assert_eq!(x.get().header.header, 7);
        assert_eq!(x.get().slice.len(), 2);
        assert_eq!(x.get().slice[1].get().0, 2);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "20,000 interns are too slow under Miri, and this is about the hash, not unsafe code"
    )]
    fn every_slice_is_found_again_after_the_table_grows() {
        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let leaf_a = leaf(1, evidence);
        // More entries than the table starts with, so that it is rehashed while they are added.
        let first: Vec<_> =
            (0..20_000u32).map(|n| PoolSlice::<Row>::new(n, &[leaf_a], evidence)).collect();
        for (n, slice) in (0..20_000u32).zip(&first) {
            assert_eq!(PoolSlice::<Row>::new(n, &[leaf_a], evidence), *slice);
        }
    }

    #[test]
    fn what_a_held_slice_reaches_is_read_in_a_later_borrow() {
        let mut database = salsa::DatabaseImpl::new();
        let held = {
            let evidence = salsa::Uncollected::of_database(&database);
            let _unheld = PoolSlice::<Row>::new(99, &[leaf(98, evidence)], evidence);
            PoolSlice::<Row>::new(11, &[leaf(10, evidence)], evidence).to_owned()
        };

        let report = collect_garbage(&mut database.exclusive());
        assert!(report.collected);

        let evidence = salsa::Uncollected::of_database(&database);
        let row = held.reopen(evidence);
        assert_eq!(row.get().header.header, 11);
        assert_eq!(row.get().slice[0].get().0, 10);
        if !cfg!(feature = "prevent-gc") {
            assert!(Row::storage().at_rest().iter().all(|entry| entry.key().header.header != 99));
            assert!(Leaves::storage().at_rest().iter().all(|entry| entry.key().0 != 98));
        }
    }

    #[test]
    fn a_slice_kept_for_good_is_read_at_any_lifetime() {
        let kept = PoolRef::<Leaves>::new_leaked(Leaf(5, PhantomData));
        let slice = PoolSlice::<Row>::new_leaked(3, &[kept]);
        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let row = slice.shrink();
        let other = PoolSlice::<Row>::new(3, &[kept.shrink()], evidence);
        assert_eq!(row, other);
        assert_eq!(row.get().slice[0].get().0, 5);
    }
}
