//! Interning of single values.
//!
//! Interning supports two modes: GC and non-GC.
//!
//! In non-GC mode, you create [`Interned`]s, and can create `Copy` handles to them
//! that can still be upgraded back to [`Interned`] ([`InternedRef`]) via [`Interned::as_ref`].
//! Generally, letting the [`InternedRef`] to outlive the [`Interned`] is a soundness bug and can
//! lead to UB. When all [`Interned`]s of some value are dropped, the value is freed (newer interns
//! may re-create it, not necessarily in the same place).
//!
//! In GC mode, you generally operate on [`InternedRef`]s. They are `Copy` and comfortable. To intern
//! a value you call [`Interned::new_gc`], which returns an [`InternedRef`]. Having all [`Interned`]s
//! of some value be dropped will *not* immediately free the value. Instead, a mark-and-sweep GC can
//! be initiated, which will free all values which have no live [`Interned`]s.
//!
//! Generally, in GC mode, you operate on [`InternedRef`], but when you need to store some long-term
//! value (e.g. a Salsa query output), you convert it to an [`Interned`]. This ensures that an eventual
//! GC will not free it as long as it is alive.
//!
//! Making mistakes is hard due to GC [`InternedRef`] wrappers not implementing `salsa::Update`, meaning
//! Salsa will ensure you do not store them in queries or Salsa-interneds. However it's still *possible*
//! without unsafe code (for example, by storing them in a `static`), which is why triggering GC is unsafe.
//!
//! For more information about GC see [`crate::gc`].

use macros::SerializeIndexed;
use std::{
    fmt::{self, Debug, Display},
    hash::{BuildHasher, Hash, Hasher},
    ops::Deref,
    ptr,
    sync::OnceLock,
};

use dashmap::{DashMap, SharedValue};
use hashbrown::raw::RawTable;
use rustc_hash::FxBuildHasher;
use triomphe::{Arc, ArcBorrow};

type InternMap<T> = DashMap<Arc<T>, (), FxBuildHasher>;
type Guard<T> = dashmap::RwLockWriteGuard<'static, RawTable<(Arc<T>, SharedValue<()>)>>;

pub struct Interned<T: Internable> {
    arc: salsa::Pinned<Arc<T>>,
}

impl<T: Internable> Interned<T> {
    #[inline]
    pub fn new(obj: T) -> Self {
        const { assert!(!T::USE_GC) };

        let storage = T::storage().get();
        let (mut shard, hash) = Self::select(storage, &obj);
        // Atomically,
        // - check if `obj` is already in the map
        //   - if so, clone its `Arc` and return it
        //   - if not, box it up, insert it, and return a clone
        // This needs to be atomic (locking the shard) to avoid races with other thread, which could
        // insert the same object between us looking it up and inserting it.
        let bucket = match shard.find_or_find_insert_slot(
            hash,
            |(other, _)| **other == obj,
            |(x, _)| Self::hash(storage, x),
        ) {
            Ok(bucket) => bucket,
            // SAFETY: The slot came from `find_or_find_insert_slot()`, and the table wasn't modified since then.
            Err(insert_slot) => unsafe {
                shard.insert_in_slot(hash, insert_slot, (Arc::new(obj), SharedValue::new(())))
            },
        };
        // SAFETY: We just retrieved/inserted this bucket.
        unsafe { Self { arc: salsa::Pinned::of_entry(&bucket.as_ref().0) } }
    }

    /// A value that is kept for good: the count that it is given is never lowered, so nothing frees it.
    #[inline]
    pub fn new_leaked(obj: T) -> InternedRef<'static, T> {
        // The evidence is a count that is leaked, so held for good.
        Self::insert_gc(obj, |arc| {
            let kept: &'static Interned<T> =
                Box::leak(Box::new(Interned { arc: salsa::Pinned::of_entry(arc) }));
            kept.arc.held()
        })
    }

    #[inline]
    pub fn new_gc<'a>(obj: T, evidence: salsa::Uncollected<'a>) -> InternedRef<'a, T> {
        Self::insert_gc(obj, |_| salsa::Held::of(evidence))
    }

    #[inline]
    fn insert_gc<'a>(obj: T, held: impl FnOnce(&Arc<T>) -> salsa::Held<'a>) -> InternedRef<'a, T> {
        const { assert!(T::USE_GC) };

        let storage = T::storage().get();
        let (mut shard, hash) = Self::select(storage, &obj);
        // Atomically,
        // - check if `obj` is already in the map
        //   - if so, clone its `Arc` and return it
        //   - if not, box it up, insert it, and return a clone
        // This needs to be atomic (locking the shard) to avoid races with other thread, which could
        // insert the same object between us looking it up and inserting it.
        let bucket = match shard.find_or_find_insert_slot(
            hash,
            |(other, _)| **other == obj,
            |(x, _)| Self::hash(storage, x),
        ) {
            Ok(bucket) => bucket,
            // SAFETY: The slot came from `find_or_find_insert_slot()`, and the table wasn't modified since then.
            Err(insert_slot) => unsafe {
                shard.insert_in_slot(hash, insert_slot, (Arc::new(obj), SharedValue::new(())))
            },
        };
        // SAFETY: We just retrieved/inserted this bucket.
        let arc = unsafe { &bucket.as_ref().0 };
        let held = held(arc);
        InternedRef { arc: Arc::borrow_arc(arc), held }
    }

    #[inline]
    fn select(storage: &'static InternMap<T>, obj: &T) -> (Guard<T>, u64) {
        let hash = Self::hash(storage, obj);
        let shard_idx = storage.determine_shard(hash as usize);
        let shard = &storage.shards()[shard_idx];
        (shard.write(), hash)
    }

    #[inline]
    fn hash(storage: &'static InternMap<T>, obj: &T) -> u64 {
        storage.hasher().hash_one(obj)
    }

    /// # Safety
    ///
    /// The pointer should originate from an `Interned` or an `InternedRef`.
    #[inline]
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: Our precondition.
        Self { arc: unsafe { salsa::Pinned::from_raw(ptr) } }
    }

    #[inline]
    pub fn as_ref(&self) -> InternedRef<'_, T> {
        InternedRef { arc: self.arc.arc().borrow_arc(), held: self.arc.held() }
    }

    /// This value for as long as `evidence` says that interned values are alive, which can be longer than
    /// `self` is borrowed: a value that is held is not freed by anything but a collection, and a collection
    /// is what `evidence` rules out.
    #[inline]
    pub fn as_ref_alive<'db>(&self, _evidence: salsa::Uncollected<'db>) -> InternedRef<'db, T> {
        let arc: *const Arc<T> = self.arc.arc();
        // SAFETY: `self` holds a count of the value, so only a collection frees it, and `Uncollected<'db>` says
        // that none runs for `'db`. The `Arc` is read through the pointer only to borrow what it points to.
        InternedRef { arc: unsafe { &*arc }.borrow_arc(), held: salsa::Held::of(_evidence) }
    }

    /// This value for good: the count that `self` holds is never lowered, so nothing frees it.
    #[inline]
    pub fn leak(self) -> InternedRef<'static, T> {
        let kept: &'static Interned<T> = Box::leak(Box::new(self));
        InternedRef { arc: kept.arc.arc().borrow_arc(), held: kept.arc.held() }
    }
}

impl<T: Internable> Drop for Interned<T> {
    #[inline]
    fn drop(&mut self) {
        // When the last `Ref` is dropped, remove the object from the global map.
        if !T::USE_GC && Arc::count(self.arc.arc()) == 2 {
            // Only `self` and the global map point to the object.

            self.drop_slow();
        }
    }
}

impl<T: Internable> Interned<T> {
    #[cold]
    fn drop_slow(&mut self) {
        let storage = T::storage().get();
        let (mut shard, hash) = Self::select(storage, self.arc.arc());

        if Arc::count(self.arc.arc()) != 2 {
            // Another thread has interned another copy
            return;
        }

        shard.remove_entry(hash, |(other, _)| **other == **self);

        // Shrink the backing storage if the shard is less than 50% occupied.
        if shard.len() * 2 < shard.capacity() {
            let len = shard.len();
            shard.shrink_to(len, |(x, _)| Self::hash(storage, x));
        }
    }
}

/// Compares interned `Ref`s using pointer equality.
impl<T: Internable> PartialEq for Interned<T> {
    // NOTE: No `?Sized` because `ptr_eq` doesn't work right with trait objects.

    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.arc.arc(), other.arc.arc())
    }
}

impl<T: Internable> Eq for Interned<T> {}

impl<T: Internable> Hash for Interned<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.arc.arc().as_ptr().addr())
    }
}

impl<T: Internable> AsRef<T> for Interned<T> {
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Internable> Deref for Interned<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.arc.arc()
    }
}

impl<T: Internable> Clone for Interned<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self { arc: self.arc.clone() }
    }
}

impl<T: Debug + Internable> Debug for Interned<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        <T as Debug>::fmt(&**self, f)
    }
}

impl<T: Display + Internable> Display for Interned<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        <T as Display>::fmt(&**self, f)
    }
}

pub struct InternedRef<'a, T> {
    arc: ArcBorrow<'a, T>,
    /// The evidence that the value is alive for `'a`, which is what the lifetime says: it has no size.
    held: salsa::Held<'a>,
}

impl<'a, T: Internable> InternedRef<'a, T> {
    /// Where the value is: what a collector that is told of a value by a walk of what is kept finds it by.
    /// It is a number, not a pointer, and gives no access to the value.
    #[inline]
    pub fn address(self) -> usize {
        self.as_raw().addr()
    }

    #[inline]
    pub fn as_raw(self) -> *const T {
        // Not `ptr::from_ref(&*self.arc)`, because we need to keep the provenance.
        self.arc.with_arc(|arc| Arc::as_ptr(arc))
    }

    /// Where the value is, as a pointer that is known not to be null, so that what tags it (see `GenericArg`) is no `unsafe`.
    #[inline]
    pub fn as_non_null(self) -> std::ptr::NonNull<T> {
        // SAFETY: It is the address of the allocation of an `Arc`, which is never null.
        unsafe { std::ptr::NonNull::new_unchecked(self.as_raw().cast_mut()) }
    }

    /// The evidence that the value is alive for `'a`.
    #[inline]
    pub fn held(self) -> salsa::Held<'a> {
        self.held
    }

    /// # Safety
    ///
    /// The pointer needs to originate from `Interned` or `InternedRef`, and `held` must be the evidence of the
    /// value that it points to.
    #[inline]
    pub unsafe fn from_raw(ptr: *const T, held: salsa::Held<'a>) -> Self {
        // SAFETY: Our precondition.
        Self { arc: unsafe { ArcBorrow::from_ptr(ptr) }, held }
    }

    #[inline]
    pub fn to_owned(self) -> Interned<T> {
        Interned { arc: self.arc.with_arc(salsa::Pinned::of_entry) }
    }

    #[inline]
    pub fn get(self) -> &'a T {
        self.arc.get()
    }

    /// # Safety
    ///
    /// You have to make sure the data is not referenced after the refcount reaches zero; beware the interning
    /// map also keeps a reference to the value.
    #[inline]
    pub unsafe fn decrement_refcount(self) {
        // SAFETY: Our precondition.
        unsafe { drop(Arc::from_raw(self.as_raw())) }
    }

    #[inline]
    pub(crate) fn is_pinned(self) -> bool {
        self.arc.with_arc(salsa::is_pinned)
    }

    /// This value for as long as `evidence` says that interned values are alive, whatever lifetime it is of now.
    /// The lifetime is not what keeps a value alive (a collection does not look at it), `evidence` is.
    #[inline]
    pub fn alive<'b>(self, evidence: salsa::Uncollected<'b>) -> InternedRef<'b, T> {
        const { assert!(T::USE_GC) };
        // SAFETY: The pointer is of this handle, and `Uncollected<'b>` says that no collection frees an interned
        // value of this kind for `'b`, which is the evidence of any value.
        unsafe { InternedRef::from_raw(self.as_raw(), salsa::Held::of(evidence)) }
    }
}

impl<T> Clone for InternedRef<'_, T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for InternedRef<'_, T> {}

// The evidence has no size: a handle is the one pointer that it is a borrow of.
const _: () = assert!(size_of::<InternedRef<'static, ()>>() == size_of::<usize>());

impl<T: Hash> Hash for InternedRef<'_, T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let ptr = ptr::from_ref::<T>(&*self.arc);
        state.write_usize(ptr.addr());
    }
}

impl<T: PartialEq> PartialEq for InternedRef<'_, T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        ArcBorrow::ptr_eq(&self.arc, &other.arc)
    }
}

impl<T: Eq> Eq for InternedRef<'_, T> {}

impl<T> Deref for InternedRef<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.arc
    }
}

impl<T: Debug> Debug for InternedRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (*self.arc).fmt(f)
    }
}

impl<T: Display> Display for InternedRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (*self.arc).fmt(f)
    }
}

pub struct InternStorage<T: ?Sized> {
    map: OnceLock<InternMap<T>>,
    /// Run when the storage is first used, which is before it holds a value: a collected type makes the
    /// collector know of the storage then (see [`crate::gc`]).
    on_init: Option<fn()>,
}

#[allow(
    clippy::new_without_default,
    reason = "this a const fn, so it can't be default yet. See <https://github.com/rust-lang/rust/issues/63065>"
)]
impl<T: ?Sized> InternStorage<T> {
    pub const fn new() -> Self {
        Self { map: OnceLock::new(), on_init: None }
    }

    /// A storage that makes the collector know of it when it is first used.
    pub const fn registering(register: fn()) -> Self {
        Self { map: OnceLock::new(), on_init: Some(register) }
    }
}

impl<T: Internable + ?Sized> InternStorage<T> {
    pub(crate) fn get(&self) -> &InternMap<T> {
        self.map.get_or_init(|| {
            if let Some(register) = self.on_init {
                register();
            }
            DashMap::with_capacity_and_hasher(1024, Default::default())
        })
    }
}

pub trait Internable: Hash + Eq + Send + Sync + 'static {
    const USE_GC: bool;

    fn storage() -> &'static InternStorage<Self>;
}

/// Implements `Internable` for a given list of types, making them usable with `Interned`.
#[macro_export]
#[doc(hidden)]
macro_rules! _impl_internable {
    ( gc; $($t:ty),+ $(,)? ) => { $(
        impl $crate::Internable for $t {
            const USE_GC: bool = true;

            fn storage() -> &'static $crate::InternStorage<Self> {
                static STORAGE: $crate::InternStorage<$t> =
                    $crate::InternStorage::registering($crate::register_storage::<$t>);
                &STORAGE
            }
        }
    )+ };
    ( $($t:ty),+ $(,)? ) => { $(
        impl $crate::Internable for $t {
            const USE_GC: bool = false;

            fn storage() -> &'static $crate::InternStorage<Self> {
                static STORAGE: $crate::InternStorage<$t> = $crate::InternStorage::new();
                &STORAGE
            }
        }
    )+ };
}
pub use crate::_impl_internable as impl_internable;

/// The fewest bytes that an interned value takes for it to be a row where a save makes them (see [`salsa::rows`]): a row is named by
/// a number and a one-letter tag.
const MIN_ROW_BYTES: usize = 12;

/// How an interned value is written: as the number of the row that has it, or as the value.
#[derive(SerializeIndexed)]
enum Written<'a, T> {
    R(u32),
    V(&'a T),
}

/// How it is read.
#[derive(serde::Deserialize)]
enum Read<T> {
    R(u32),
    V(T),
}

/// An interned value is saved as the value, or, where a save makes rows and the value takes enough bytes, as the number of the row
/// that has it: a value that is in many places of many values is in the file once. Loading it interns it again, so that equal values
/// loaded from different places are one allocation, as they were before they were saved.
impl<T: Internable + serde::Serialize> serde::Serialize for Interned<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let address = ptr::from_ref::<T>(&**self).addr();
        let row = match salsa::rows::known::<T>(address) {
            salsa::rows::Known::Row(row) => Some(row),
            salsa::rows::Known::Inline | salsa::rows::Known::NoRows => None,
            salsa::rows::Known::Unknown => {
                let bytes = rmp_serde::to_vec(&**self).map_err(serde::ser::Error::custom)?;
                let row =
                    if bytes.len() >= MIN_ROW_BYTES { salsa::rows::intern(&bytes) } else { None };
                salsa::rows::remember::<T>(address, row);
                row
            }
        };
        match row {
            Some(row) => Written::<T>::R(row.get()).serialize(serializer),
            None => Written::V(&**self).serialize(serializer),
        }
    }
}

impl<'de, T: Internable + serde::de::DeserializeOwned> serde::Deserialize<'de> for Interned<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Read::<T>::deserialize(deserializer)? {
            Read::V(value) => Ok(Interned::new(value)),
            // Made once for the database: a value that a thousand values hold is built the first time.
            Read::R(row) => salsa::rows::cached(salsa::rows::RowId::new(row), |bytes| {
                rmp_serde::from_slice::<T>(bytes).ok().map(Interned::new)
            })
            .ok_or_else(|| {
                serde::de::Error::custom(format!("row {row} is not a value of the table"))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Hash, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct Path {
        segments: Vec<String>,
        absolute: bool,
    }

    crate::impl_internable!(Path);

    fn path(segments: &[&str]) -> Interned<Path> {
        Interned::new(Path {
            segments: segments.iter().map(|it| (*it).to_owned()).collect(),
            absolute: true,
        })
    }

    #[test]
    fn a_value_that_takes_enough_bytes_is_a_row_where_rows_are_made() {
        let long = path(&["std", "collections", "hash_map", "HashMap"]);
        let short = path(&[]);
        let values = vec![long.clone(), short.clone(), long.clone(), long.clone(), short.clone()];
        let plain = rmp_serde::to_vec(&values).unwrap();

        let table = salsa::rows::RowTable::new();
        let with_rows = {
            let _writing = salsa::rows::Scope::writing(&table);
            rmp_serde::to_vec(&values).unwrap()
        };
        assert!(
            with_rows.len() < plain.len(),
            "{} bytes with rows, {} without",
            with_rows.len(),
            plain.len()
        );
        assert!(
            !with_rows.windows(11).any(|it| it == b"collections"),
            "the value is in the table, once"
        );

        let read: Vec<Interned<Path>> = {
            let _reading = salsa::rows::Scope::reading(&table);
            rmp_serde::from_slice(&with_rows).unwrap()
        };
        assert_eq!(read, values);
        // Interned again: what is read is the one allocation that equal values are.
        assert!(ptr::eq(&*read[0], &*long), "the same value is the same allocation");
        assert_eq!(rmp_serde::from_slice::<Vec<Interned<Path>>>(&plain).unwrap(), values);
        assert!(rmp_serde::from_slice::<Vec<Interned<Path>>>(&with_rows).is_err());
    }
}
