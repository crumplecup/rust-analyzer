//! What the restore of the handles that `Files` and `CratesMap` keep outside the database does
//! with ids that are not the ones it was saved with: a file saved with a database other than the
//! one that was restored, or damaged.
//!
//! The ids are taken as they are, and what is read through them is checked where it is read: the
//! kind of what is stored there, and that it is stored there. These are tests of that, and of
//! nothing reading what is not its own. None of it parses a file, so it can be run under Miri.

use std::panic::{AssertUnwindSafe, catch_unwind};

use base_db::{FileId, FilesDump, SourceDatabase};
use salsa::plumbing::AsId;
use test_fixture::{ChangeFixture, WithFixture};

use crate::test_db::TestDB;

const FIXTURE: &str = "//- /main.rs crate:main\nfn main() {}\n";

/// What it says if it panics, or what it gave if it did not.
fn outcome<T: std::fmt::Debug>(f: impl FnOnce() -> T) -> Result<String, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(it) => Ok(format!("{it:?}")),
        Err(payload) => Err(payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|it| (*it).to_owned()))
            .unwrap_or_else(|| "(not a string)".to_owned())),
    }
}

/// The handles of one file, as a saved dump holds them: written and read as the real ones are, since
/// the dump has no other way to be made.
fn dump_of_one_file(file: FileId, bits: u64) -> FilesDump {
    let none = Vec::<(u32, u64)>::new();
    let bytes = rmp_serde::to_vec(&(vec![(file, bits)], &none, &none)).unwrap();
    rmp_serde::from_slice(&bytes).unwrap()
}

#[test]
fn the_handle_of_a_file_that_is_saved_is_the_one_that_is_read() {
    let db = TestDB::with_files(FIXTURE);
    let file = db.fetch_test_crate().data(&db).root_file_id;
    let bits = db.file_text(file).as_id().as_bits();

    db.files.restore(dump_of_one_file(file, bits));
    let expected = "fn main() {}\n".len().to_string();
    assert_eq!(outcome(|| db.file_text(file).text(&db).len()), Ok(expected));
}

#[test]
fn the_handle_of_a_file_that_names_something_else_is_not_read_as_a_text() {
    let db = TestDB::with_files(FIXTURE);
    let file = db.fetch_test_crate().data(&db).root_file_id;
    let text_bits = db.file_text(file).as_id().as_bits();
    let crate_bits = db.fetch_test_crate().as_id().as_bits();

    // The ids of inputs of another kind, of a page that does not exist, of a slot that is not in
    // its page, and of the largest there is.
    let cases = [
        ("a crate", crate_bits, "slot type"),
        ("a page of another kind", 0x0000_00ff_0000_0001, "slot type"),
        ("a slot that is not there", text_bits + 5, "out of bounds"),
        ("the largest id", u64::MAX, "MAX_PAGES"),
    ];
    for (what, bits, says) in cases {
        db.files.restore(dump_of_one_file(file, bits));
        let read = outcome(|| db.file_text(file).text(&db).len());
        let message = read.expect_err(&format!("an id of {what} was read as a text"));
        assert!(message.contains(says), "{what}: {message}");
    }
}

#[test]
fn a_crate_that_is_saved_is_the_one_the_graph_is_applied_to() {
    let mut db = TestDB::with_files(FIXTURE);
    let entries = db.crates_map().dump();
    db.crates_map().restore(entries);

    // Applied again, it reads what is there and leaves it as it was.
    let applied = outcome(|| ChangeFixture::parse(FIXTURE).change.apply(&mut db));
    assert_eq!(applied, Ok("()".to_owned()));
}

#[test]
fn a_crate_that_is_saved_as_something_else_is_not_read_or_written_as_a_crate() {
    let mut db = TestDB::with_files(FIXTURE);
    let file = db.fetch_test_crate().data(&db).root_file_id;
    let text_bits = db.file_text(file).as_id().as_bits();
    let entries = db.crates_map().dump();
    assert!(!entries.is_empty());

    for bits in [text_bits, u64::MAX] {
        let wrong: Vec<_> = entries.iter().map(|(data, _)| (data.clone(), bits)).collect();
        db.crates_map().restore(wrong);
        let applied = outcome(|| ChangeFixture::parse(FIXTURE).change.apply(&mut db));
        let message = applied.expect_err("a crate that is not one was applied to");
        assert!(message.contains("slot type") || message.contains("MAX_PAGES"), "{message}");
    }
}
