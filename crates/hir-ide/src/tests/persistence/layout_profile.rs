//! What the layout of a saved database costs and saves, measured in one run: the same database saved without rows and with them,
//! and restored and read from each.
//!
//! Run under callgrind, it counts the instructions of each phase (the phases are functions that are not inlined, named
//! `phase_*`):
//!
//! ```text
//! cargo test --release -p hir-ide --lib --no-run
//! valgrind --tool=callgrind --collect-atstart=no --toggle-collect='*phase_*' \
//!     --callgrind-out-file=layout.out <the test binary> --ignored --exact \
//!     tests::persistence::layout_profile::layout_profile_shared --test-threads=1
//! callgrind_annotate --inclusive=yes layout.out
//! callgrind_annotate --tree=calling layout.out
//! ```
//!
//! What it checks as it goes is that the restored database says what the live one did, with rows and without, that the bodies
//! share as many types as the configuration says, and that the layout with rows is less than half the size of the one without.

use crate::test_db::{SavedState, TestDB};
use expect_test::{Expect, expect};
use test_fixture::WithFixture;

use super::inferred;

/// How many bodies.
const BODIES: usize = 200;
/// How many of the shared types a body names.
const NAMED: usize = 20;
/// The modules and functions that bodies reach by path, and how many paths a body names.
const PATH_MODULES: usize = 6;
const PATH_FUNCTIONS: usize = 8;
const PATHS: usize = 10;

/// A type of the pool: nested pairs and wrappers, a few levels deep, as the types of a program are.
fn shared_type(n: usize, depth: usize) -> String {
    const LEAVES: [&str; 6] = ["u8", "u32", "u64", "bool", "Unit", "i16"];
    if depth == 0 {
        return LEAVES[n % LEAVES.len()].to_owned();
    }
    match n % 3 {
        0 => format!("W<{}>", shared_type(n / 3 + 1, depth - 1)),
        _ => format!(
            "Pair<{}, {}>",
            shared_type(n / 2 + 1, depth - 1),
            shared_type(n / 3 + 2, depth - 1)
        ),
    }
}

fn fixture(shared: usize) -> String {
    let mut text = String::from(
        "//- /main.rs crate:main\npub struct Pair<A, B>(A, B);\npub struct W<T>(T);\npub struct Unit;\n",
    );
    // A few modules of functions, which the bodies reach by paths of several segments.
    for module in 0..PATH_MODULES {
        text += &format!("pub mod module_{module} {{\n");
        for function in 0..PATH_FUNCTIONS {
            text += &format!("    pub fn helper_function_{function}() -> u32 {{ 0 }}\n");
        }
        text += "}\n";
    }
    for n in 0..shared {
        text += &format!("pub fn make{n}() -> {} {{ loop {{}} }}\n", shared_type(n, 4));
    }
    for body in 0..BODIES {
        text += &format!("pub fn body{body}() {{\n");
        for at in 0..NAMED {
            text += &format!("    let a{at} = make{}();\n", (body * 7 + at * 3) % shared);
        }
        for at in 0..PATHS {
            text += &format!(
                "    let named_variable_{at} = crate::module_{}::helper_function_{}();\n",
                (body + at) % PATH_MODULES,
                (body * 3 + at) % PATH_FUNCTIONS
            );
        }
        // A type that is this body's alone.
        text += &format!("    let alone: [u8; {}] = [0; {}];\n}}\n", body + 1, body + 1);
    }
    text
}

#[inline(never)]
fn phase_save_rows_off(db: &mut TestDB) -> SavedState {
    std::hint::black_box(1);
    salsa::rows::set_writing(false);
    let saved = db.save();
    salsa::rows::set_writing(true);
    saved
}

#[inline(never)]
fn phase_save_rows_cold(db: &mut TestDB) -> SavedState {
    std::hint::black_box(2);
    db.save()
}

/// The same save again: what a save worked out of the types is known to the table.
#[inline(never)]
fn phase_save_rows_warm(db: &mut TestDB) -> SavedState {
    std::hint::black_box(3);
    db.save()
}

#[inline(never)]
fn phase_restore_rows_off(saved: &SavedState) -> TestDB {
    std::hint::black_box(4);
    TestDB::restore(saved)
}

#[inline(never)]
fn phase_restore_rows_on(saved: &SavedState) -> TestDB {
    std::hint::black_box(5);
    TestDB::restore(saved)
}

/// Reading every inference result of the restored database: the memos are decoded as they are asked for.
#[inline(never)]
fn phase_decode_rows_off(db: &TestDB) -> String {
    std::hint::black_box(6);
    inferred(db).0
}

#[inline(never)]
fn phase_decode_rows_on(db: &TestDB) -> String {
    std::hint::black_box(7);
    inferred(db).0
}

/// The same database saved without rows and with them, and restored from each.
fn profile(shared: usize, expected_distinct: std::ops::Range<usize>, expected: Expect) {
    let fixture = fixture(shared);
    let mut live = TestDB::with_files(&fixture);
    let (answer, _) = inferred(&live);

    let off = phase_save_rows_off(&mut live);
    let on = phase_save_rows_cold(&mut live);
    let again = phase_save_rows_warm(&mut live);
    assert_eq!(on.salsa_bytes(), again.salsa_bytes(), "saving again is saving the same");

    let restored_off = phase_restore_rows_off(&off);
    let restored_on = phase_restore_rows_on(&on);
    assert_eq!(phase_decode_rows_off(&restored_off), answer, "restored without rows");
    assert_eq!(phase_decode_rows_on(&restored_on), answer, "restored with rows");

    // The configuration is what it says it is, and the layout is smaller for it.
    let distinct: rustc_hash::FxHashSet<String> = (0..shared).map(|n| shared_type(n, 4)).collect();
    assert!(
        distinct.len() <= expected_distinct.end && distinct.len() >= expected_distinct.start,
        "{} types",
        distinct.len()
    );
    assert!(
        on.salsa_bytes().len() * 2 < off.salsa_bytes().len(),
        "{} bytes with rows, {} without",
        on.salsa_bytes().len(),
        off.salsa_bytes().len()
    );
    expected.assert_eq(&format!(
        "bytes without rows: {}\nbytes with rows: {}",
        off.salsa_bytes().len(),
        on.salsa_bytes().len()
    ));
}

/// Bodies that name a few types, many times each.
#[test]
#[ignore = "meant for callgrind: see the docs of the module"]
fn layout_profile_shared() {
    profile(
        40,
        10..41,
        expect![[r#"
        bytes without rows: 5238795
        bytes with rows: 1041846"#]],
    );
}

/// Bodies that name many different types, most of them once.
#[test]
#[ignore = "meant for callgrind: see the docs of the module"]
fn layout_profile_distinct() {
    profile(
        3000,
        1000..3001,
        expect![[r#"
        bytes without rows: 9488732
        bytes with rows: 3249610"#]],
    );
}
