//! Bytes as bytes: for `#[serde(with = "stdx::serde_bytes")]` on a field of `Box<[u8]>` or `Vec<u8>`.
//!
//! Serde does not know a `u8` from any other number, so a list of them is written as a list of numbers: in MessagePack a byte
//! of 128 or more is two, and the list a header besides. A saved state holds the buffers of the token trees of macros, which
//! are most of its macros' bytes. A format of bytes is given them as bytes, and a format that has no bytes (JSON) is given
//! what serde gives. What reads them takes either, so what was saved as a list is read as it was.

use serde::{Deserializer, Serializer, de};

pub fn serialize<T, S>(bytes: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: AsRef<[u8]> + ?Sized,
    S: Serializer,
{
    serializer.serialize_bytes(bytes.as_ref())
}

pub fn deserialize<'de, B, D>(deserializer: D) -> Result<B, D::Error>
where
    B: From<Vec<u8>>,
    D: Deserializer<'de>,
{
    struct Bytes;

    impl<'de> de::Visitor<'de> for Bytes {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("bytes, or a sequence of them")
        }

        fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
            Ok(bytes.to_vec())
        }

        fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
            Ok(bytes)
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1 << 20));
            while let Some(byte) = seq.next_element()? {
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }

    deserializer.deserialize_any(Bytes).map(B::from)
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Holder {
        #[serde(with = "super")]
        boxed: Box<[u8]>,
        #[serde(with = "super")]
        vector: Vec<u8>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Listed {
        boxed: Box<[u8]>,
        vector: Vec<u8>,
    }

    fn bytes() -> Vec<u8> {
        (0..=255).chain([0, 0, 0, 7]).collect()
    }

    #[test]
    fn bytes_are_written_as_bytes_and_a_list_of_them_is_read_as_it_was() {
        let held = Holder { boxed: bytes().into(), vector: bytes() };
        let written = rmp_serde::to_vec(&held).unwrap();
        let listed = rmp_serde::to_vec(&Listed { boxed: bytes().into(), vector: bytes() }).unwrap();
        assert!(
            written.len() + 120 < listed.len(),
            "{} bytes as bytes, {} as lists",
            written.len(),
            listed.len()
        );
        assert_eq!(rmp_serde::from_slice::<Holder>(&written).unwrap(), held);
        assert_eq!(rmp_serde::from_slice::<Holder>(&listed).unwrap(), held);
    }

    #[test]
    fn a_format_for_people_gets_the_list_of_numbers() {
        let held = Holder { boxed: [1, 200].into(), vector: vec![] };
        let json = serde_json::to_string(&held).unwrap();
        assert_eq!(json, r#"{"boxed":[1,200],"vector":[]}"#);
        assert_eq!(serde_json::from_str::<Holder>(&json).unwrap(), held);
    }
}
