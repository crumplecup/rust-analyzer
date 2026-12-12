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

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        hash::{BuildHasherDefault, DefaultHasher},
    };

    use crate::thin_map::{ThinHashMap, ThinHashSet};

    type Hashing = BuildHasherDefault<DefaultHasher>;

    /// Few enough to be kept inline, a few more, and enough to have outgrown that (past
    /// `LEN_CUTOFF`). The last is large only where that is cheap: Miri runs it a thousand times
    /// slower, and 100 has outgrown the inline form there as well.
    const SIZES: [u32; 7] = [0, 1, 2, 3, 8, 100, if cfg!(miri) { 150 } else { 5000 }];

    fn map(n: u32) -> ThinHashMap<u32, String, Hashing> {
        let mut map = ThinHashMap::default();
        for i in 0..n {
            map.insert(i * 7, format!("value {i}"));
        }
        map
    }

    fn set(n: u32) -> ThinHashSet<u32, Hashing> {
        let mut set = ThinHashSet::default();
        for i in 0..n {
            set.insert(i * 7);
        }
        set
    }

    #[test]
    fn a_map_is_read_back_as_it_was_written() {
        for n in SIZES {
            let bytes = rmp_serde::to_vec(&map(n)).unwrap();
            let back: ThinHashMap<u32, String, Hashing> = rmp_serde::from_slice(&bytes).unwrap();
            assert_eq!(back.len(), n as usize);
            assert_eq!(back.iter().collect::<BTreeMap<_, _>>(), map(n).iter().collect(), "{n}");

            let text = serde_json::to_string(&map(n)).unwrap();
            let back: ThinHashMap<u32, String, Hashing> = serde_json::from_str(&text).unwrap();
            assert_eq!(back.iter().collect::<BTreeMap<_, _>>(), map(n).iter().collect(), "{n}");
        }
    }

    #[test]
    fn a_set_is_read_back_as_it_was_written() {
        for n in SIZES {
            let bytes = rmp_serde::to_vec(&set(n)).unwrap();
            let back: ThinHashSet<u32, Hashing> = rmp_serde::from_slice(&bytes).unwrap();
            assert_eq!(back.len(), n as usize);
            assert_eq!(back.iter().collect::<BTreeSet<_>>(), set(n).iter().collect(), "{n}");
        }
    }

    /// What is written is a map and a sequence, and not what a thin map holds inside: a database
    /// that was saved by a build with another layout is read by this one.
    #[test]
    fn what_is_written_is_a_map_and_a_sequence() {
        for n in SIZES {
            let expected: BTreeMap<u32, String> =
                (0..n).map(|i| (i * 7, format!("value {i}"))).collect();
            let bytes = rmp_serde::to_vec(&map(n)).unwrap();
            assert_eq!(rmp_serde::from_slice::<BTreeMap<u32, String>>(&bytes).unwrap(), expected);

            let expected: BTreeSet<u32> = (0..n).map(|i| i * 7).collect();
            let bytes = rmp_serde::to_vec(&set(n)).unwrap();
            assert_eq!(rmp_serde::from_slice::<BTreeSet<u32>>(&bytes).unwrap(), expected);
        }
    }

    /// A file that is damaged can say that it holds four billion entries, and must not be
    /// believed when room for them is made.
    #[test]
    fn a_length_that_is_not_true_does_not_make_room_for_it() {
        // MessagePack: a map (0xdf) and an array (0xdd) of 0xffff_ffff entries, with none after.
        let map_of_billions = [0xdf, 0xff, 0xff, 0xff, 0xff];
        let array_of_billions = [0xdd, 0xff, 0xff, 0xff, 0xff];
        assert!(rmp_serde::from_slice::<ThinHashMap<u32, u32, Hashing>>(&map_of_billions).is_err());
        assert!(rmp_serde::from_slice::<ThinHashSet<u32, Hashing>>(&array_of_billions).is_err());
    }

    #[test]
    fn what_is_not_a_map_is_not_read_as_one() {
        assert!(serde_json::from_str::<ThinHashMap<u32, u32, Hashing>>("[1, 2]").is_err());
        assert!(serde_json::from_str::<ThinHashSet<u32, Hashing>>("{\"1\": 2}").is_err());
    }
}
