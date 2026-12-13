//! What `SerializeIndexed` writes, against what `serde_derive` writes and reads.

use macros::SerializeIndexed;
use serde::{Deserialize, Serialize};

#[derive(SerializeIndexed, Deserialize, Debug, PartialEq)]
enum Indexed<T> {
    Unit,
    Newtype(u32),
    Tuple(u8, T),
    Struct { a: u8, b: T },
    Lone { only: u8 },
    Empty {},
}

/// The same, as `serde_derive` writes it.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename = "Indexed")]
enum Named<T> {
    Unit,
    Newtype(u32),
    Tuple(u8, T),
    Struct { a: u8, b: T },
    Lone { only: u8 },
    Empty {},
}

fn indexed() -> Vec<Indexed<String>> {
    vec![
        Indexed::Unit,
        Indexed::Newtype(300),
        Indexed::Tuple(1, "two".into()),
        Indexed::Struct { a: 3, b: "four".into() },
        Indexed::Lone { only: 5 },
        Indexed::Empty {},
    ]
}

fn named() -> Vec<Named<String>> {
    vec![
        Named::Unit,
        Named::Newtype(300),
        Named::Tuple(1, "two".into()),
        Named::Struct { a: 3, b: "four".into() },
        Named::Lone { only: 5 },
        Named::Empty {},
    ]
}

#[test]
fn a_variant_is_written_as_its_number_and_the_rest_as_serde_writes_it() {
    let written: Vec<Vec<u8>> = indexed().iter().map(|v| rmp_serde::to_vec(v).unwrap()).collect();
    assert_eq!(written[0], [0x00]);
    assert_eq!(written[1], [0x81, 0x01, 0xcd, 0x01, 0x2c]);
    assert_eq!(written[2][..4], [0x81, 0x02, 0x92, 0x01]);
    assert_eq!(written[3][..4], [0x81, 0x03, 0x92, 0x03]);
    assert_eq!(written[4], [0x81, 0x04, 0x91, 0x05], "a variant of one field is a sequence of one");
    assert_eq!(written[5], [0x81, 0x05, 0x90]);

    for (bytes, named) in written.iter().zip(named()) {
        // What is written is what serde's own derive reads, named or not.
        let read: Named<String> = rmp_serde::from_slice(bytes).unwrap();
        assert_eq!(read, named);
    }
}

#[test]
fn what_was_written_with_names_is_read_as_it_was() {
    for (named, indexed) in named().iter().zip(indexed()) {
        let bytes = rmp_serde::to_vec(named).unwrap();
        assert_ne!(bytes, rmp_serde::to_vec(&indexed).unwrap(), "written with the names");
        let read: Indexed<String> = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(read, indexed);
    }
}

#[test]
fn a_format_for_people_is_given_what_serde_gives() {
    for (indexed, named) in indexed().iter().zip(named()) {
        let (a, b) =
            (serde_json::to_string(indexed).unwrap(), serde_json::to_string(&named).unwrap());
        assert_eq!(a, b);
        let read: Indexed<String> = serde_json::from_str(&a).unwrap();
        assert_eq!(&read, indexed);
    }
}

#[test]
fn every_variant_round_trips_through_the_binary_format() {
    for value in indexed() {
        let read: Indexed<String> =
            rmp_serde::from_slice(&rmp_serde::to_vec(&value).unwrap()).unwrap();
        assert_eq!(read, value);
    }
}

mod plus_one {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(value: &u8, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(value + 1)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
        Ok(u8::deserialize(deserializer)? - 1)
    }
}

#[derive(SerializeIndexed, Deserialize, Debug, PartialEq)]
#[serde(rename = "Asked")]
enum Asked {
    Plain,
    #[serde(rename = "Alias")]
    Renamed(#[serde(with = "plus_one")] u8),
    Pair(u8, #[serde(with = "plus_one")] u8),
    Record {
        #[serde(with = "plus_one")]
        field: u8,
    },
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename = "Asked")]
enum AskedByName {
    Plain,
    #[serde(rename = "Alias")]
    Renamed(#[serde(with = "plus_one")] u8),
    Pair(u8, #[serde(with = "plus_one")] u8),
    Record {
        #[serde(with = "plus_one")]
        field: u8,
    },
}

#[test]
fn a_rename_and_a_with_are_what_serde_makes_of_them() {
    let all = [
        (Asked::Plain, AskedByName::Plain),
        (Asked::Renamed(1), AskedByName::Renamed(1)),
        (Asked::Pair(2, 3), AskedByName::Pair(2, 3)),
        (Asked::Record { field: 4 }, AskedByName::Record { field: 4 }),
    ];
    for (asked, by_name) in all {
        let json = serde_json::to_string(&asked).unwrap();
        assert_eq!(json, serde_json::to_string(&by_name).unwrap());
        assert_eq!(serde_json::from_str::<Asked>(&json).unwrap(), asked);

        let bytes = rmp_serde::to_vec(&asked).unwrap();
        assert_eq!(rmp_serde::from_slice::<Asked>(&bytes).unwrap(), asked);
        assert_eq!(rmp_serde::from_slice::<AskedByName>(&bytes).unwrap(), by_name);
        assert_eq!(
            rmp_serde::from_slice::<Asked>(&rmp_serde::to_vec(&by_name).unwrap()).unwrap(),
            asked
        );
    }
    assert_eq!(
        rmp_serde::to_vec(&Asked::Renamed(1)).unwrap(),
        [0x81, 0x01, 0x02],
        "the field is what `with` makes of it"
    );
}
