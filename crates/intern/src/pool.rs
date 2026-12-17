//! Interned values that a collection frees, read at the lifetime of the borrow that made the handle.
//!
//! A pool is a table that every database of the process interns into, and is freed by a collection (see
//! [`crate::gc`]). Its values hold handles to other values of the pool, and a handle has the lifetime `'db` of a borrow
//! of a database: while one is alive no collection runs, so what a handle names, and what that names, is not freed.
//!
//! A value is written at the lifetime of the handles in it, and so is a type of that lifetime ([`Pooled::At`]). Nothing
//! here changes the lifetime of a value one handle at a time. What is at rest in the table is `At<'static>`, and what
//! changes the lifetime is the four functions of `door`, each of which is given the evidence that it is true for, and is
//! the only code of this module that is `unsafe`:
//!
//!  - [`PoolStorage::epoch`]: the table, for the length of a borrow. It is made once for an intern, and a handle that
//!    is found or made through it is of the same lifetime as the values it holds, so reading it changes nothing.
//!  - `pin` and `reopen`: a value held by a count ([`PoolOwned`]) is at rest too, and is read again at the lifetime of a
//!    borrow.
//!  - `immortal`: a value that is kept for good is alive for any lifetime.
//!
//! What a handle can say is what makes them sound: a [`PoolRef`] is made only here, by a table, from the evidence that
//! the lifetime is a borrow ([`salsa::Uncollected`]) or from a count that is never lowered.

use std::{
    fmt::{self, Debug},
    hash::{BuildHasher, Hash, Hasher},
    marker::PhantomData,
    ptr::NonNull,
    sync::OnceLock,
};

use dashmap::{DashMap, SharedValue};
use hashbrown::raw::RawTable;
use rustc_hash::FxBuildHasher;
use rustc_type_ir::GenericTypeVisitable;
use triomphe::{Arc, ArcBorrow};

type Map<T> = DashMap<Arc<T>, (), FxBuildHasher>;
type Guard<'a, T> = dashmap::RwLockWriteGuard<'a, RawTable<(Arc<T>, SharedValue<()>)>>;

/// What a pool holds, at a lifetime: what the collection can walk, and what a table can hold.
pub trait Entry: Hash + Eq + Send + Sync + GenericTypeVisitable<salsa::Marker> {}
impl<T: Hash + Eq + Send + Sync + GenericTypeVisitable<salsa::Marker>> Entry for T {}

/// A kind of value of a pool, as a family of the lifetime of the handles it holds.
pub trait Pooled: Sized + 'static {
    /// The value, at the lifetime that its handles are of.
    type At<'db>: Entry;

    /// The evidence that a value cannot be written through a shared reference, at every lifetime.
    fn frozen<'a>() -> salsa::NoInteriorMutability<Self::At<'a>>;

    fn storage() -> &'static PoolStorage<Self>;
}

/// The family of salsa's [`salsa::Family`] that a [`Pooled`] is, for what salsa says of families.
pub struct AsFamily<F>(PhantomData<fn() -> F>);

impl<F: Pooled> salsa::Family for AsFamily<F> {
    type At<'db> = F::At<'db>;
}

impl<F: Pooled> salsa::Frozen for AsFamily<F> {
    #[inline]
    fn frozen<'a>() -> salsa::NoInteriorMutability<F::At<'a>> {
        F::frozen()
    }
}

/// The table of a kind of value, which is static.
pub struct PoolStorage<F: Pooled> {
    map: OnceLock<Map<F::At<'static>>>,
    /// Run when the storage is first used, which is before it holds a value: the collector knows of the storage then.
    on_init: Option<fn()>,
}

impl<F: Pooled> PoolStorage<F> {
    pub const fn new(register: fn()) -> Self {
        Self { map: OnceLock::new(), on_init: Some(register) }
    }

    /// The table as it is at rest, which is what the collection walks and frees from.
    pub(crate) fn at_rest(&'static self) -> &'static Map<F::At<'static>> {
        self.map.get_or_init(|| {
            if let Some(register) = self.on_init {
                register();
            }
            DashMap::with_capacity_and_hasher(1024, Default::default())
        })
    }

    /// The table for the length of a borrow of a database, which is the lifetime that the values made through it are of.
    #[inline]
    fn epoch<'db>(&'static self, evidence: salsa::Uncollected<'db>) -> &'db Map<F::At<'db>> {
        door::view::<F>(self.at_rest(), evidence)
    }
}

/// A handle to a value of the pool, for as long as `'db` says that no collection runs. It is the borrow of the value.
///
/// It cannot be kept across a collection, because the evidence that made it is a borrow of the database, and a
/// collection needs the database exclusively:
///
/// ```compile_fail
/// # use intern::{PoolRef, impl_pooled};
/// # use ra_ap_rustc_type_ir::GenericTypeVisitable;
/// # use salsa::Database as _;
/// # #[derive(Hash, PartialEq, Eq, salsa::Immutable)]
/// # struct Leaf<'db>(u32, std::marker::PhantomData<&'db ()>);
/// # unsafe impl<V> GenericTypeVisitable<V> for Leaf<'_> { fn generic_visit_with(&self, _: &mut V) {} }
/// # struct Kind;
/// # impl_pooled!(Kind, Leaf);
/// let mut database = salsa::DatabaseImpl::new();
/// let evidence = salsa::Uncollected::of_database(&database);
/// let handle = PoolRef::<Kind>::new(Leaf(1, std::marker::PhantomData), evidence);
/// // The handle is alive, and so is the borrow that made it.
/// intern::collect_garbage(&mut database.exclusive());
/// assert_eq!(handle.get().0, 1);
/// ```
///
/// And it cannot be made for a lifetime that nothing says is alive:
///
/// ```compile_fail
/// # use intern::{PoolRef, impl_pooled};
/// # use ra_ap_rustc_type_ir::GenericTypeVisitable;
/// # #[derive(Hash, PartialEq, Eq, salsa::Immutable)]
/// # struct Leaf<'db>(u32, std::marker::PhantomData<&'db ()>);
/// # unsafe impl<V> GenericTypeVisitable<V> for Leaf<'_> { fn generic_visit_with(&self, _: &mut V) {} }
/// # struct Kind;
/// # impl_pooled!(Kind, Leaf);
/// fn kept() -> PoolRef<'static, Kind> {
///     let database = salsa::DatabaseImpl::new();
///     let evidence = salsa::Uncollected::of_database(&database);
///     PoolRef::<Kind>::new(Leaf(1, std::marker::PhantomData), evidence)
/// }
/// ```
///
/// The first is the control of the second, which compiles if the handle is not used after the collection:
///
/// ```
/// # use intern::{PoolRef, impl_pooled};
/// # use ra_ap_rustc_type_ir::GenericTypeVisitable;
/// # use salsa::Database as _;
/// # #[derive(Hash, PartialEq, Eq, salsa::Immutable)]
/// # struct Leaf<'db>(u32, std::marker::PhantomData<&'db ()>);
/// # unsafe impl<V> GenericTypeVisitable<V> for Leaf<'_> { fn generic_visit_with(&self, _: &mut V) {} }
/// # struct Kind;
/// # impl_pooled!(Kind, Leaf);
/// let mut database = salsa::DatabaseImpl::new();
/// let held = {
///     let evidence = salsa::Uncollected::of_database(&database);
///     PoolRef::<Kind>::new(Leaf(1, std::marker::PhantomData), evidence).to_owned()
/// };
/// intern::collect_garbage(&mut database.exclusive());
/// let evidence = salsa::Uncollected::of_database(&database);
/// assert_eq!(held.reopen(evidence).get().0, 1);
/// ```
pub struct PoolRef<'db, F: Pooled> {
    arc: ArcBorrow<'db, F::At<'db>>,
}

impl<'db, F: Pooled> PoolRef<'db, F> {
    /// Interns `value`, which holds handles of `'db`: it is where those are valid, and the table is not collected for
    /// as long as `evidence` says.
    #[inline]
    pub fn new(value: F::At<'db>, evidence: salsa::Uncollected<'db>) -> Self {
        let map = F::storage().epoch(evidence);
        Self { arc: insert(map, value, F::storage()) }
    }

    /// A value that is kept for good, which nothing frees: for what lives in a static.
    #[inline]
    pub fn new_leaked(value: F::At<'static>) -> PoolRef<'static, F> {
        let map = F::storage().at_rest();
        let kept = PoolRef { arc: insert(map, value, F::storage()) };
        // The count that is taken is never given back, so nothing frees the value: a pinned value is a root.
        std::mem::forget(PoolOwned::pin(kept));
        kept
    }

    /// The value: it holds handles of `'db`, which is the lifetime that this is of.
    #[inline]
    pub fn get(self) -> &'db F::At<'db> {
        self.arc.get()
    }

    /// Where the value is: what a collector that is told of a value by a walk finds it by.
    #[inline]
    pub fn address(self) -> usize {
        self.as_non_null().addr().get()
    }

    /// Where the value is, as a pointer that is known not to be null, so that what tags it is no `unsafe`.
    #[inline]
    pub fn as_non_null(self) -> NonNull<F::At<'db>> {
        self.arc.with_arc(|arc| {
            // SAFETY: It is the address of the allocation of an `Arc`, which is never null.
            unsafe { NonNull::new_unchecked(Arc::as_ptr(arc).cast_mut()) }
        })
    }

    /// The handle of a pointer that [`Self::as_non_null`] made, of the same lifetime.
    ///
    /// # Safety
    ///
    /// `ptr` is of a value that a `PoolRef<'db, F>` named, and so is held for `'db`.
    #[inline]
    pub unsafe fn from_non_null(ptr: NonNull<F::At<'db>>) -> Self {
        // SAFETY: Our precondition.
        Self { arc: unsafe { ArcBorrow::from_ptr(ptr.as_ptr()) } }
    }

    /// This value held by a count, which a collection does not free.
    #[inline]
    pub fn to_owned(self) -> PoolOwned<F> {
        PoolOwned::pin(self)
    }

    #[inline]
    pub(crate) fn is_pinned(self) -> bool {
        self.arc.with_arc(salsa::is_pinned)
    }
}

impl<'db, F: Pooled> PoolRef<'db, F> {
    /// This value kept for good: a count of it is taken that is never lowered, so nothing frees it. It is for what
    /// lives in a static.
    #[inline]
    pub fn leak(self) -> PoolRef<'static, F> {
        // The count is never given back, so nothing frees the value: a pinned value is a root.
        std::mem::forget(PoolOwned::pin(self));
        door::kept(self)
    }

    /// This value for as long as `evidence` says that no collection runs, whatever lifetime it is of now.
    ///
    /// A handle that is in hand is of a lifetime that the present is in, and so is the evidence, so no collection has
    /// freed it, and none runs for as long as the evidence says.
    #[inline]
    pub fn alive<'b>(self, evidence: salsa::Uncollected<'b>) -> PoolRef<'b, F> {
        door::extend(self, evidence)
    }
}

impl<F: Pooled> PoolRef<'static, F> {
    /// A value that is kept for good is alive for any lifetime, and what it holds is too.
    #[inline]
    pub fn shrink<'db>(self) -> PoolRef<'db, F> {
        door::immortal(self)
    }
}

// SAFETY: The contract is that every field is visited, so that what a value reaches is found. A handle has one thing
// that it reaches, the value that it names, and it is told to the visitor, which keeps it and walks what it reaches. This
// is the one place that a handle is told of, so a type that holds one and derives the walk reports it, and no type has a
// walk of its own to get that wrong. (The visitor does the walk of the value, and not this: a value can hold a handle of
// its own kind, so a walk that asked for the value to be walkable would ask for itself.)
unsafe impl<V: crate::MarkPooled, F: Pooled> GenericTypeVisitable<V> for PoolRef<'_, F> {
    fn generic_visit_with(&self, visitor: &mut V) {
        visitor.visit_pooled(*self);
    }
}

impl<'db, F: Pooled> Clone for PoolRef<'db, F> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<'db, F: Pooled> Copy for PoolRef<'db, F> {}

// The lifetime is of a borrow, and has no size: a handle is the one pointer.
const _: () = assert!(size_of::<PoolRef<'static, Probe>>() == size_of::<usize>());

/// Compares by address.
impl<F: Pooled> Hash for PoolRef<'_, F> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.address());
    }
}

impl<F: Pooled> PartialEq for PoolRef<'_, F> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        ArcBorrow::ptr_eq(&self.arc, &other.arc)
    }
}

impl<F: Pooled> Eq for PoolRef<'_, F> {}

/// By address: what it names is as deep as the values are, and can hold itself through a chain of handles.
impl<F: Pooled> Debug for PoolRef<'_, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PoolRef").field(&format_args!("{:#x}", self.address())).finish()
    }
}

impl<'db, F: Pooled> salsa::frozen::Immutable for PoolRef<'db, F> {
    #[inline]
    fn immutable() -> salsa::NoInteriorMutability<Self> {
        // The one field is a count's borrow of a value that cannot be written through, and the handle is no larger.
        salsa::frozen::of_part(
            salsa::frozen::arc_borrowed::<'db, F::At<'db>>(F::frozen()),
            salsa::same_size!(Self, ArcBorrow<'db, F::At<'db>>),
        )
    }
}

/// A value of the pool held by a count: a collection keeps it, and what it reaches. It is at rest, so it has no lifetime.
pub struct PoolOwned<F: Pooled> {
    pinned: salsa::Pinned<Arc<F::At<'static>>>,
}

impl<F: Pooled> PoolOwned<F> {
    #[inline]
    fn pin(of: PoolRef<'_, F>) -> Self {
        Self { pinned: door::pin(of) }
    }

    /// The value, for as long as `evidence` says that no collection runs.
    ///
    /// That can be longer than `self` is borrowed: a value that is held is not freed by anything but a collection.
    #[inline]
    pub fn reopen<'db>(&self, evidence: salsa::Uncollected<'db>) -> PoolRef<'db, F> {
        door::reopen(&self.pinned, evidence)
    }

    #[inline]
    pub fn as_ref(&self) -> PoolRef<'_, F> {
        door::borrowed(&self.pinned)
    }
}

impl<F: Pooled> Clone for PoolOwned<F> {
    #[inline]
    fn clone(&self) -> Self {
        Self { pinned: self.pinned.clone() }
    }
}

impl<F: Pooled> PartialEq for PoolOwned<F> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.pinned.arc(), other.pinned.arc())
    }
}

impl<F: Pooled> Eq for PoolOwned<F> {}

impl<F: Pooled> Hash for PoolOwned<F> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(Arc::as_ptr(self.pinned.arc()).addr());
    }
}

/// Finds `value` in the table, or adds it, and borrows the entry.
///
/// This is where the table is written, so what the table is typed at is what the value is: both are `'db`.
fn insert<'db, F: Pooled>(
    map: &'db Map<F::At<'db>>,
    value: F::At<'db>,
    _storage: &'static PoolStorage<F>,
) -> ArcBorrow<'db, F::At<'db>> {
    let hash = map.hasher().hash_one(&value);
    let shard_idx = map.determine_shard(hash as usize);
    let mut shard: Guard<'db, F::At<'db>> = map.shards()[shard_idx].write();
    // Atomically, check whether `value` is in the table, and if not, add it. This is under the lock of the shard, so
    // another thread cannot add it between the check and the add.
    let bucket = match shard.find_or_find_insert_slot(
        hash,
        |(other, _)| **other == value,
        |(x, _)| map.hasher().hash_one(&**x),
    ) {
        Ok(bucket) => bucket,
        // SAFETY: The slot came from `find_or_find_insert_slot()`, and the table was not modified since then.
        Err(slot) => unsafe {
            shard.insert_in_slot(hash, slot, (Arc::new(value), SharedValue::new(())))
        },
    };
    // SAFETY: The bucket was found or made just now, under the lock. The entry is in the table, and is freed only by a
    // collection, which `'db` says does not run.
    let arc: &'db Arc<F::At<'db>> = unsafe { &bucket.as_ref().0 };
    Arc::borrow_arc(arc)
}

/// The only code of this module that changes a lifetime.
mod door {
    use super::*;

    /// The table at rest, read for the length of a borrow.
    ///
    /// The values in the table hold handles of the lifetime that they were made at, which is a borrow that has ended: a
    /// collection did not run since, because it needs the database exclusively and a borrow was alive, so what they
    /// name is in the table still. And what a collection finds and keeps is what a value reaches, so a handle in a value
    /// that is kept is of a value that is kept. So a value of the table is valid at the lifetime of any borrow after it.
    ///
    /// What is written through the view is a value of `'db`, which sits where a value of an older lifetime is: it holds
    /// only handles of values in the table, which stay for as long as it does (the same argument), and the layout of the
    /// table does not depend on the lifetime.
    #[inline]
    pub(super) fn view<'db, F: Pooled>(
        at_rest: &'static Map<F::At<'static>>,
        _evidence: salsa::Uncollected<'db>,
    ) -> &'db Map<F::At<'db>> {
        // SAFETY: As above. `_evidence` is the borrow that no collection runs for, and the table is the registered one
        // that the collection walks, because `at_rest` is the only way to a table (it registers it).
        unsafe {
            std::mem::transmute::<&'static Map<F::At<'static>>, &'db Map<F::At<'db>>>(at_rest)
        }
    }

    /// A count of a value, to be held beyond the borrow it was found in.
    ///
    /// A held value is a root of the collection, which keeps it and what it reaches, and so is valid at any later lifetime.
    #[inline]
    pub(super) fn pin<F: Pooled>(of: PoolRef<'_, F>) -> salsa::Pinned<Arc<F::At<'static>>> {
        of.arc.with_arc(|arc| {
            // SAFETY: The layout of the entry does not depend on the lifetime. What it names is valid for as long as it is
            // held, and the count made here is what holds it: `Pinned::of_entry` is a new count.
            let at_rest: &Arc<F::At<'static>> =
                unsafe { std::mem::transmute::<&Arc<F::At<'_>>, &Arc<F::At<'static>>>(arc) };
            salsa::Pinned::of_entry(at_rest)
        })
    }

    /// A held value, read for as long as no collection runs.
    #[inline]
    pub(super) fn reopen<'db, F: Pooled>(
        pinned: &salsa::Pinned<Arc<F::At<'static>>>,
        _evidence: salsa::Uncollected<'db>,
    ) -> PoolRef<'db, F> {
        let arc: *const Arc<F::At<'static>> = pinned.arc();
        // SAFETY: The value is held by a count, so only a collection frees it, and `_evidence` is that none runs for
        // `'db`; so it, and what it reaches, is alive that long, whether or not the holder is. The layout of the entry does
        // not depend on the lifetime.
        let at_epoch: &'db Arc<F::At<'db>> = unsafe { &*arc.cast::<Arc<F::At<'db>>>() };
        PoolRef { arc: Arc::borrow_arc(at_epoch) }
    }

    /// A held value, read for as long as it is held.
    #[inline]
    pub(super) fn borrowed<'p, F: Pooled>(
        pinned: &'p salsa::Pinned<Arc<F::At<'static>>>,
    ) -> PoolRef<'p, F> {
        let arc: &Arc<F::At<'static>> = pinned.arc();
        // SAFETY: As for `reopen`, for the length of the borrow of the holder, which keeps the value.
        let at_epoch: &Arc<F::At<'_>> = unsafe { std::mem::transmute(arc) };
        PoolRef { arc: Arc::borrow_arc(at_epoch) }
    }

    /// A value that holds a count that is never lowered, for as long as the process.
    ///
    /// A pinned value is a root of the collection, which keeps it and what it reaches, so what it names is valid
    /// for any lifetime.
    #[inline]
    pub(super) fn kept<F: Pooled>(of: PoolRef<'_, F>) -> PoolRef<'static, F> {
        // SAFETY: As above: the caller has taken the count that is never given back, and the layout of the entry does not
        // depend on the lifetime.
        PoolRef {
            arc: unsafe { ArcBorrow::from_ptr(of.as_non_null().as_ptr().cast_const().cast()) },
        }
    }

    /// A value that is in hand, for as long as no collection runs.
    #[inline]
    pub(super) fn extend<'b, F: Pooled>(
        of: PoolRef<'_, F>,
        _evidence: salsa::Uncollected<'b>,
    ) -> PoolRef<'b, F> {
        // SAFETY: A handle in hand is of a lifetime that the present is in, so the value is in the table now; the
        // evidence is of one that the present is in too, and says that no collection runs for it. The layout of the
        // entry does not depend on the lifetime.
        PoolRef {
            arc: unsafe { ArcBorrow::from_ptr(of.as_non_null().as_ptr().cast_const().cast()) },
        }
    }

    /// A value that is kept for good, for the length of any borrow.
    ///
    /// It holds only values that are kept for good, which are `'static`; and what is read of it at the shorter lifetime is
    /// read through a shared reference to a value that cannot be written through, which is what [`salsa::frozen::shrink`]
    /// says.
    #[inline]
    pub(super) fn immortal<'db, F: Pooled>(of: PoolRef<'static, F>) -> PoolRef<'db, F> {
        let value: &'static F::At<'static> = of.arc.get();
        let shorter: &'db F::At<'db> = salsa::frozen::shrink::<AsFamily<F>>(value);
        // SAFETY: It is the same entry: the borrow of the count that `shorter` is of is the one that `of` is.
        PoolRef { arc: unsafe { ArcBorrow::from_ptr(std::ptr::from_ref(shorter)) } }
    }
}

/// A kind of value for the test of the size of a handle.
struct Probe;

impl Pooled for Probe {
    type At<'db> = ProbeAt;

    fn frozen<'a>() -> salsa::NoInteriorMutability<Self::At<'a>> {
        salsa::frozen::static_type::<ProbeAt>()
    }

    fn storage() -> &'static PoolStorage<Self> {
        unreachable!("only the size of a handle is asked of it")
    }
}

#[derive(Hash, PartialEq, Eq)]
struct ProbeAt;

// SAFETY: There is no field.
unsafe impl<V> GenericTypeVisitable<V> for ProbeAt {
    fn generic_visit_with(&self, _visitor: &mut V) {}
}

/// Implements [`Pooled`] for a family marker: `impl_pooled!(TyPool<'db> = TyInterned<'db>)`. The value derives
/// `salsa::Immutable`, which is the evidence that it cannot be written through.
#[macro_export]
#[doc(hidden)]
macro_rules! _impl_pooled {
    ($family:ty, $at:ident) => {
        impl $crate::Pooled for $family {
            type At<'db> = $at<'db>;

            #[inline]
            fn frozen<'a>() -> ::salsa::NoInteriorMutability<$at<'a>> {
                <$at<'a> as ::salsa::frozen::Immutable>::immutable()
            }

            fn storage() -> &'static $crate::PoolStorage<Self> {
                static STORAGE: $crate::PoolStorage<$family> =
                    $crate::PoolStorage::new($crate::register_pool::<$family>);
                &STORAGE
            }
        }
    };
}
pub use crate::_impl_pooled as impl_pooled;

#[cfg(test)]
mod tests {
    use macros::GenericTypeVisitable;
    use salsa::Database as _;

    use super::*;
    use crate::collect_garbage;

    /// A value that holds a handle of its own kind: a list, as a type of the solver holds the types it is made of.
    #[derive(Hash, PartialEq, Eq, GenericTypeVisitable, salsa::Immutable)]
    struct Node<'db> {
        number: u32,
        next: Option<PoolRef<'db, List>>,
    }

    struct List;

    crate::impl_pooled!(List, Node);

    fn node<'db>(
        number: u32,
        next: Option<PoolRef<'db, List>>,
        evidence: salsa::Uncollected<'db>,
    ) -> PoolRef<'db, List> {
        PoolRef::new(Node { number, next }, evidence)
    }

    #[test]
    fn a_value_is_interned_once_and_read_with_the_handles_it_holds() {
        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let tail = node(1, None, evidence);
        let a = node(2, Some(tail), evidence);
        let b = node(2, Some(node(1, None, evidence)), evidence);
        assert_eq!(a, b);
        assert_eq!(a.get().next.unwrap().get().number, 1);
        assert_ne!(a, tail);
    }

    #[test]
    fn what_a_held_value_reaches_is_read_in_a_later_borrow() {
        let mut database = salsa::DatabaseImpl::new();
        let held = {
            let evidence = salsa::Uncollected::of_database(&database);
            let tail = node(10, None, evidence);
            let _unheld = node(99, None, evidence);
            node(11, Some(tail), evidence).to_owned()
        };

        let report = collect_garbage(&mut database.exclusive());
        assert!(report.collected);

        // A new borrow: the handle that was alive when the value was made is gone, and the value is read at this one.
        let evidence = salsa::Uncollected::of_database(&database);
        let head = held.reopen(evidence);
        assert_eq!(head.get().number, 11);
        assert_eq!(head.get().next.expect("the tail is kept").get().number, 10);
        if !cfg!(feature = "prevent-gc") {
            // The head, the tail it reaches, and the one test at a time: the unheld one is freed.
            assert!(List::storage().at_rest().iter().all(|entry| entry.key().number != 99));
        }
    }

    #[test]
    fn a_value_kept_for_good_is_read_at_any_lifetime() {
        let leaked: PoolRef<'static, List> = PoolRef::new_leaked(Node { number: 7, next: None });
        let database = salsa::DatabaseImpl::new();
        let evidence = salsa::Uncollected::of_database(&database);
        let list = node(3, Some(leaked.shrink()), evidence);
        assert_eq!(list.get().next.unwrap().get().number, 7);
        assert_eq!(list.get().next.unwrap(), leaked.shrink());
    }
}
