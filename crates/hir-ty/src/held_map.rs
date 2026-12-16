//! A map from the indexes of an arena to handles that the walk of the database keeps.
//!
//! `la_arena::ArenaMap` is not made to be one of the values a memo may hold: its values are private to it,
//! and a type that is not of this crate cannot say what it holds to the walk. This holds the same, in the
//! same form, and says it.

use std::marker::PhantomData;

use la_arena::Idx;

/// The values of an arena map, by index: what [`la_arena::ArenaMap`] has, with the values said to the walk.
#[derive(Debug, Clone, PartialEq, Eq, Hash, salsa::Retained)]
pub struct HeldArenaMap<T, V> {
    values: Vec<Option<V>>,
    arena: PhantomData<fn() -> T>,
}

impl<T, V> HeldArenaMap<T, V> {
    pub const fn new() -> Self {
        Self { values: Vec::new(), arena: PhantomData }
    }

    fn slot(idx: Idx<T>) -> usize {
        idx.into_raw().into_u32() as usize
    }

    pub fn insert(&mut self, idx: Idx<T>, value: V) -> Option<V> {
        let slot = Self::slot(idx);
        if self.values.len() <= slot {
            self.values.resize_with(slot + 1, || None);
        }
        self.values[slot].replace(value)
    }

    pub fn get(&self, idx: Idx<T>) -> Option<&V> {
        self.values.get(Self::slot(idx))?.as_ref()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Idx<T>, &V)> {
        self.values.iter().enumerate().filter_map(|(slot, value)| {
            Some((Idx::from_raw(la_arena::RawIdx::from_u32(slot as u32)), value.as_ref()?))
        })
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.values.iter_mut().filter_map(Option::as_mut)
    }

    /// Frees what is held beyond the last value.
    pub fn shrink_to_fit(&mut self) {
        let len = self.values.iter().rposition(Option::is_some).map_or(0, |last| last + 1);
        self.values.truncate(len);
        self.values.shrink_to_fit();
    }
}

impl<T, V> Default for HeldArenaMap<T, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, V> std::ops::Index<Idx<T>> for HeldArenaMap<T, V> {
    type Output = V;

    fn index(&self, idx: Idx<T>) -> &V {
        self.get(idx).expect("the map has a value at the index")
    }
}

impl<T, V> Extend<(Idx<T>, V)> for HeldArenaMap<T, V> {
    fn extend<I: IntoIterator<Item = (Idx<T>, V)>>(&mut self, iter: I) {
        for (idx, value) in iter {
            self.insert(idx, value);
        }
    }
}

/// Saved as `ArenaMap` is: a list of what is at each index.
impl<T, V: serde::Serialize> serde::Serialize for HeldArenaMap<T, V> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.values.serialize(serializer)
    }
}

impl<'de, T, V: serde::Deserialize<'de>> serde::Deserialize<'de> for HeldArenaMap<T, V> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<Option<V>>::deserialize(deserializer)
            .map(|values| Self { values, arena: PhantomData })
    }
}
