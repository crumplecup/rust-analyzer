//! Interning of single values that are freed when the last [`Interned`] of them is dropped.
//!
//! Values that a collection frees, and that hold handles of a borrow of a database, are in [`crate::pool`] and
//! [`crate::pool_slice`].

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
use triomphe::Arc;

type InternMap<T> = DashMap<Arc<T>, (), FxBuildHasher>;
type Guard<T> = dashmap::RwLockWriteGuard<'static, RawTable<(Arc<T>, SharedValue<()>)>>;

pub struct Interned<T: Internable> {
    arc: Arc<T>,
}

impl<T: Internable> Interned<T> {
    #[inline]
    pub fn new(obj: T) -> Self {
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
        Self { arc: unsafe { bucket.as_ref().0.clone() } }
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
}

impl<T: Internable> Drop for Interned<T> {
    #[inline]
    fn drop(&mut self) {
        // When the last `Ref` is dropped, remove the object from the global map.
        if Arc::count(&self.arc) == 2 {
            // Only `self` and the global map point to the object.

            self.drop_slow();
        }
    }
}

impl<T: Internable> Interned<T> {
    #[cold]
    fn drop_slow(&mut self) {
        let storage = T::storage().get();
        let (mut shard, hash) = Self::select(storage, &self.arc);

        if Arc::count(&self.arc) != 2 {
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
        Arc::ptr_eq(&self.arc, &other.arc)
    }
}

impl<T: Internable> Eq for Interned<T> {}

impl<T: Internable> Hash for Interned<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.arc.as_ptr().addr())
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
        &self.arc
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

pub struct InternStorage<T: ?Sized> {
    map: OnceLock<InternMap<T>>,
}

#[allow(
    clippy::new_without_default,
    reason = "this a const fn, so it can't be default yet. See <https://github.com/rust-lang/rust/issues/63065>"
)]
impl<T: ?Sized> InternStorage<T> {
    pub const fn new() -> Self {
        Self { map: OnceLock::new() }
    }
}

impl<T: Internable + ?Sized> InternStorage<T> {
    pub(crate) fn get(&self) -> &InternMap<T> {
        self.map.get_or_init(|| DashMap::with_capacity_and_hasher(1024, Default::default()))
    }
}

pub trait Internable: Hash + Eq + Send + Sync + 'static {
    fn storage() -> &'static InternStorage<Self>;
}

/// Implements `Internable` for a given list of types, making them usable with `Interned`.
#[macro_export]
#[doc(hidden)]
macro_rules! _impl_internable {
    ( $($t:ty),+ $(,)? ) => { $(
        impl $crate::Internable for $t {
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
