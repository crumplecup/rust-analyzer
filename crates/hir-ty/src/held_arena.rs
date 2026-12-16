//! An arena whose items are handles that the walk of the database keeps, indexed by a tag.
//!
//! `la_arena::Arena<T>` is indexed by `Idx<T>`, so an item that holds a `'db` handle would need an index
//! type that holds `'db` as well, and an index is held in places that cannot (the interned elements of a
//! projection). This arena is indexed by `Idx<Tag>`, with the tag of the item type that has no lifetime.

use std::{
    marker::PhantomData,
    ops::{Index, IndexMut},
};

use la_arena::{Idx, RawIdx};

/// The items of an arena, by index: what [`la_arena::Arena`] has, indexed by the tag, and said to the walk.
#[derive(Debug, Clone, PartialEq, Eq, Hash, salsa::Retained)]
pub struct HeldArena<Tag, T> {
    items: Vec<T>,
    tag: PhantomData<fn() -> Tag>,
}

impl<Tag, T> HeldArena<Tag, T> {
    pub const fn new() -> Self {
        Self { items: Vec::new(), tag: PhantomData }
    }

    fn slot(idx: Idx<Tag>) -> usize {
        idx.into_raw().into_u32() as usize
    }

    fn idx(slot: usize) -> Idx<Tag> {
        Idx::from_raw(RawIdx::from_u32(slot as u32))
    }

    pub fn alloc(&mut self, item: T) -> Idx<Tag> {
        let idx = Self::idx(self.items.len());
        self.items.push(item);
        idx
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, idx: Idx<Tag>) -> Option<&T> {
        self.items.get(Self::slot(idx))
    }

    pub fn contains_idx(&self, idx: Idx<Tag>) -> bool {
        Self::slot(idx) < self.items.len()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (Idx<Tag>, &T)> + DoubleEndedIterator {
        self.items.iter().enumerate().map(|(slot, item)| (Self::idx(slot), item))
    }

    pub fn iter_mut(
        &mut self,
    ) -> impl ExactSizeIterator<Item = (Idx<Tag>, &mut T)> + DoubleEndedIterator {
        self.items.iter_mut().enumerate().map(|(slot, item)| (Self::idx(slot), item))
    }

    pub fn values(&self) -> impl ExactSizeIterator<Item = &T> + DoubleEndedIterator {
        self.items.iter()
    }

    pub fn shrink_to_fit(&mut self) {
        self.items.shrink_to_fit();
    }
}

impl<Tag, T> Default for HeldArena<Tag, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Tag, T> Index<Idx<Tag>> for HeldArena<Tag, T> {
    type Output = T;

    fn index(&self, idx: Idx<Tag>) -> &T {
        &self.items[Self::slot(idx)]
    }
}

impl<Tag, T> IndexMut<Idx<Tag>> for HeldArena<Tag, T> {
    fn index_mut(&mut self, idx: Idx<Tag>) -> &mut T {
        &mut self.items[Self::slot(idx)]
    }
}

impl<Tag, T> FromIterator<T> for HeldArena<Tag, T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self { items: iter.into_iter().collect(), tag: PhantomData }
    }
}

impl<Tag, T> IntoIterator for HeldArena<Tag, T> {
    type Item = (Idx<Tag>, T);
    type IntoIter = std::iter::Map<
        std::iter::Enumerate<std::vec::IntoIter<T>>,
        fn((usize, T)) -> (Idx<Tag>, T),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter().enumerate().map(|(slot, item)| (Self::idx(slot), item))
    }
}

impl<Tag, T> serde::Serialize for HeldArena<Tag, T>
where
    T: serde::Serialize,
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de, Tag, T> serde::Deserialize<'de> for HeldArena<Tag, T>
where
    T: serde::Deserialize<'de>,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self { items: Vec::deserialize(deserializer)?, tag: PhantomData })
    }
}
