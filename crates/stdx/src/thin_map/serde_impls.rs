//! Saving and restoring a [`ThinMap`] and a [`ThinSet`]: a map is written as a map and a set as a
//! sequence, in whatever order they hold their entries, and read back by inserting each one.

use std::{fmt, hash::Hash, marker::PhantomData};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, SeqAccess, Visitor},
};

use super::{Map, ThinMap, ThinSet};

/// How many entries to make room for before reading any, whatever the input claims: a damaged
/// file must not be able to ask for a huge allocation.
const MAX_PREALLOCATION: usize = 4096;

impl<K, V, M> Serialize for ThinMap<K, V, M>
where
    K: Serialize + Hash + Eq,
    V: Serialize,
    M: Map<K, V>,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de, K, V, M> Deserialize<'de> for ThinMap<K, V, M>
where
    K: Deserialize<'de> + Hash + Eq,
    V: Deserialize<'de>,
    M: Map<K, V>,
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor<K, V, M>(PhantomData<fn() -> ThinMap<K, V, M>>);

        impl<'de, K, V, M> Visitor<'de> for MapVisitor<K, V, M>
        where
            K: Deserialize<'de> + Hash + Eq,
            V: Deserialize<'de>,
            M: Map<K, V>,
        {
            type Value = ThinMap<K, V, M>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut map =
                    ThinMap::with_capacity(access.size_hint().unwrap_or(0).min(MAX_PREALLOCATION));
                while let Some((key, value)) = access.next_entry()? {
                    map.insert(key, value);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_map(MapVisitor(PhantomData))
    }
}

impl<T, M> Serialize for ThinSet<T, M>
where
    T: Serialize + Hash + Eq,
    M: Map<T, ()>,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de, T, M> Deserialize<'de> for ThinSet<T, M>
where
    T: Deserialize<'de> + Hash + Eq,
    M: Map<T, ()>,
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SetVisitor<T, M: Map<T, ()>>(PhantomData<fn() -> ThinSet<T, M>>);

        impl<'de, T, M> Visitor<'de> for SetVisitor<T, M>
        where
            T: Deserialize<'de> + Hash + Eq,
            M: Map<T, ()>,
        {
            type Value = ThinSet<T, M>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut set =
                    ThinSet::with_capacity(access.size_hint().unwrap_or(0).min(MAX_PREALLOCATION));
                while let Some(item) = access.next_element()? {
                    set.insert(item);
                }
                Ok(set)
            }
        }

        deserializer.deserialize_seq(SetVisitor(PhantomData))
    }
}
