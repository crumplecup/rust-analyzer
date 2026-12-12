//! A restored database does what a live one does, however the workspace is shaped.
//!
//! Each dimension is a family of workspaces that grows in one way (more files in the crate, more
//! items in the edited file, more crates that depend on it, a longer chain of crates, more macro
//! calls, more impls in bodies), and an edit to the first file. The database is saved, restored,
//! and given the same edit as a live one; the restored one must execute no query more often than
//! the live one, at every size.
//!
//! What is allowed to cost more is said, with the reason, as a [`Bound`]. A bound that is never
//! reached is a failure, so that it is looked at and made tighter.

use std::collections::BTreeMap;

use super::{MAIN as FIXTURE_FIRST_FILE, ask, ask_saved, ask_with, counts, edit, text_of};
use crate::test_db::TestDB;
use test_fixture::WithFixture;

struct Dimension {
    name: &'static str,
    /// The workspace of this size. Its first file is the one that is edited.
    fixture: fn(usize) -> String,
    /// What the edit replaces, and with what.
    find: &'static str,
    with: &'static str,
    /// Ask also for the definition maps of blocks, which finds the bodies.
    blocks: bool,
    bound: Bound,
}

/// What the restored database may execute that the live one does not.
enum Bound {
    /// Nothing.
    Parity,
    /// The same however large the workspace is, because it is what an edited item costs: a live
    /// database has the signature of an item that was edited, and sees that it is as it was
    /// without making it again; a restored one makes it once, with its fingerprint, to see so.
    Constant(&'static str),
    /// Up to this many for each unit of size, all of them in the edited file.
    Linear(usize, &'static str),
}

const SIZES: &[usize] = &[2, 8, 32];

/// What the restored database executes that the live one does not, by query, and the total.
fn extra(dimension: &Dimension, size: usize) -> (BTreeMap<String, usize>, usize) {
    let fixture = (dimension.fixture)(size);
    let ask = if dimension.blocks { ask } else { ask_saved };
    let mut live = TestDB::with_files(&fixture);
    ask(&live);
    let mut restored = TestDB::restore(&live.save());

    let text = text_of(&live, FIXTURE_FIRST_FILE);
    assert!(
        text.contains(dimension.find),
        "{}: `{}` is not in the first file",
        dimension.name,
        dimension.find
    );
    let text = text.replacen(dimension.find, dimension.with, 1);
    edit(&mut live, FIXTURE_FIRST_FILE, &text);
    edit(&mut restored, FIXTURE_FIRST_FILE, &text);

    let (live_answer, live_executed) = ask(&live);
    let (restored_answer, restored_executed) = ask(&restored);
    assert_eq!(restored_answer, live_answer, "{}: answers differ at size {size}", dimension.name);
    let (live_counts, restored_counts) = (counts(&live_executed), counts(&restored_executed));
    let mut more = BTreeMap::new();
    for (query, n) in restored_counts {
        let live_n = live_counts.get(query).copied().unwrap_or(0);
        if n > live_n {
            more.insert(query.to_owned(), n - live_n);
        }
    }
    let total = more.values().sum();
    (more, total)
}

// What each dimension costs is printed, for whoever runs this with `--nocapture` to see how far a
// change moved it; nothing is printed otherwise.
#[allow(clippy::print_stderr)]
fn check(dimension: &Dimension) {
    let measured: Vec<_> = SIZES.iter().map(|&size| (size, extra(dimension, size))).collect();
    let summary = || {
        measured
            .iter()
            .map(|(size, (_, total))| format!("size {size}: {total} more"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (last_size, (last_more, _)) = &measured[measured.len() - 1];
    eprintln!("DIMENSION {}: {}", dimension.name, summary());
    for (query, n) in last_more {
        eprintln!("DIMENSION   {} at size {last_size}: {query} {n}", dimension.name);
    }
    let at = |size: usize| {
        measured.iter().find(|(it, _)| *it == size).map(|(_, (_, total))| *total).unwrap()
    };
    match &dimension.bound {
        Bound::Parity => {
            for (size, (more, _)) in &measured {
                assert!(
                    more.is_empty(),
                    "{}: at size {size} the restored database executed more than the live one: {more:#?}",
                    dimension.name
                );
            }
        }
        Bound::Constant(why) => {
            let first = at(SIZES[0]);
            for &size in SIZES {
                assert!(
                    at(size) <= first,
                    "{}: it grows with the size, and is not constant ({why}): {}",
                    dimension.name,
                    summary()
                );
            }
            assert!(
                first > 0,
                "{}: this was a constant ({why}) and no longer is: make it parity",
                dimension.name
            );
        }
        Bound::Linear(per, why) => {
            for &size in SIZES {
                assert!(
                    at(size) <= per * size,
                    "{}: at size {size} it is more than {per} for each ({why}): {}",
                    dimension.name,
                    summary()
                );
            }
            assert!(
                at(SIZES[SIZES.len() - 1]) > 0,
                "{}: this was linear ({why}) and no longer is: make it parity",
                dimension.name
            );
        }
    }
}

macro_rules! dimensions {
    ($($name:ident: $dimension:expr;)*) => {$(
        #[test]
        fn $name() {
            check(&$dimension);
        }
    )*};
}

dimensions! {
    sibling_modules: SIBLING_MODULES;
    unrelated_crates: UNRELATED_CRATES;
    items_in_the_edited_file: ITEMS_IN_THE_EDITED_FILE;
    dependents_of_the_edited_file: DEPENDENTS_OF_THE_EDITED_FILE;
    dependents_of_another_file: DEPENDENTS_OF_ANOTHER_FILE;
    a_chain_of_crates: A_CHAIN_OF_CRATES;
    macro_calls_in_the_edited_file: MACRO_CALLS_IN_THE_EDITED_FILE;
    impls_in_bodies: IMPLS_IN_BODIES;
}

const SIBLING_MODULES: Dimension = Dimension {
    name: "sibling modules",
    fixture: |n| {
        let mods: String = (0..n).map(|i| format!("mod m{i};\n")).collect();
        let files: String = (0..n)
            .map(|i| {
                format!("//- /m{i}.rs\npub struct S{i};\nimpl S{i} {{ pub fn f(&self) {{}} }}\n")
            })
            .collect();
        format!("//- /main.rs crate:main\n{mods}pub fn body() -> u32 {{ 1 }}\n{files}")
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Parity,
};

const UNRELATED_CRATES: Dimension = Dimension {
    name: "unrelated crates",
    fixture: |n| {
        let crates: String = (0..n)
            .map(|i| format!("//- /u{i}.rs crate:u{i}\npub struct U{i};\nimpl U{i} {{ pub fn f(&self) {{}} }}\n"))
            .collect();
        format!("//- /main.rs crate:main\npub fn body() -> u32 {{ 1 }}\n{crates}")
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Parity,
};

const ITEMS_IN_THE_EDITED_FILE: Dimension = Dimension {
    name: "items in the edited file",
    fixture: |n| {
        let items: String = (0..n)
            .map(|i| {
                format!(
                    "pub struct S{i};\nimpl S{i} {{ pub fn f(&self) {{}} }}\npub trait T{i} {{}}\nimpl T{i} for S{i} {{}}\n"
                )
            })
            .collect();
        format!("//- /main.rs crate:main\n{items}pub fn body() -> u32 {{ 1 }}\n")
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Linear(
        8,
        "the signature of each item of the edited file is made again, and its fingerprint, to see that it is as it was",
    ),
};

const DEPENDENTS_OF_THE_EDITED_FILE: Dimension = Dimension {
    name: "crates that depend on the edited file",
    fixture: |n| {
        let deps: String = (0..n)
            .map(|i| {
                format!(
                    "//- /d{i}.rs crate:d{i} deps:main\npub struct D{i};\nimpl D{i} {{ pub fn f(&self) {{}} }}\nimpl main::T0 for D{i} {{}}\n"
                )
            })
            .collect();
        format!(
            "//- /main.rs crate:main\npub struct S0;\npub trait T0 {{}}\npub fn body() -> u32 {{ 1 }}\n{deps}"
        )
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Constant(
        "the signature of the one trait of the edited file, and its fingerprint",
    ),
};

const DEPENDENTS_OF_ANOTHER_FILE: Dimension = Dimension {
    name: "crates that depend on a file that is not edited",
    fixture: |n| {
        let deps: String = (0..n)
            .map(|i| {
                format!(
                    "//- /d{i}.rs crate:d{i} deps:main\npub struct D{i};\nimpl D{i} {{ pub fn f(&self) {{}} }}\nimpl main::T0 for D{i} {{}}\n"
                )
            })
            .collect();
        format!(
            "//- /main.rs crate:main\npub mod t;\npub use t::*;\npub fn body() -> u32 {{ 1 }}\n//- /t.rs\npub struct S0;\npub trait T0 {{}}\n{deps}"
        )
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Parity,
};

const A_CHAIN_OF_CRATES: Dimension = Dimension {
    name: "a chain of crates",
    fixture: |n| {
        let chain: String = (1..=n)
            .map(|i| {
                format!(
                    "//- /c{i}.rs crate:c{i} deps:c{}\npub use c{}::*;\npub struct S{i};\nimpl S{i} {{ pub fn f(&self) {{}} }}\nimpl T for S{i} {{}}\n",
                    i - 1,
                    i - 1
                )
            })
            .collect();
        format!("//- /c0.rs crate:c0\npub trait T {{}}\npub fn body() -> u32 {{ 1 }}\n{chain}")
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Constant(
        "the signature of the one trait of the edited file, and its fingerprint",
    ),
};

const MACRO_CALLS_IN_THE_EDITED_FILE: Dimension = Dimension {
    name: "macro calls in the edited file",
    fixture: |n| {
        let calls: String = (0..n).map(|i| format!("make!(M{i});\n")).collect();
        format!(
            "//- /main.rs crate:main\nmacro_rules! make {{ ($n:ident) => {{ pub struct $n; impl $n {{ pub fn f(&self) {{}} }} }}; }}\n{calls}pub fn body() -> u32 {{ 1 }}\n"
        )
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: false,
    bound: Bound::Parity,
};

const IMPLS_IN_BODIES: Dimension = Dimension {
    name: "impls in function bodies",
    fixture: |n| {
        let fns: String = (0..n)
            .map(|i| format!("pub fn f{i}() {{ struct L{i}; impl L{i} {{ fn g(&self) {{}} }} }}\n"))
            .collect();
        format!("//- /main.rs crate:main\n{fns}pub fn body() -> u32 {{ 1 }}\n")
    },
    find: "{ 1 }",
    with: "{ 2 }",
    blocks: true,
    bound: Bound::Linear(
        2,
        "the body of the function that holds a block and of each function in it is hashed again, to see that it is as it was",
    ),
};

/// The other half of a cutoff: an edit that does change a signature is seen by what read it. A
/// fingerprint that said "the same" for a signature that is not would leave every dependent with
/// what it made from the old one.
#[test]
fn an_edit_that_changes_a_signature_is_seen_by_the_crates_that_read_it() {
    let n = 8;
    let fixture = (DEPENDENTS_OF_THE_EDITED_FILE.fixture)(n);
    for (find, with) in [
        ("pub trait T0 {}", "pub trait T0<X> {}"),
        ("pub trait T0 {}", "pub unsafe trait T0 {}"),
        ("pub trait T0 {}", "pub trait T0 { fn f(&self); }"),
        ("pub struct S0;", "pub struct S0<X>(X);"),
    ] {
        let mut live = TestDB::with_files(&fixture);
        ask_saved(&live);
        let mut restored = TestDB::restore(&live.save());
        let text = text_of(&live, FIXTURE_FIRST_FILE);
        assert!(text.contains(find), "`{find}` is not in the first file");
        let text = text.replacen(find, with, 1);
        edit(&mut live, FIXTURE_FIRST_FILE, &text);
        edit(&mut restored, FIXTURE_FIRST_FILE, &text);

        let (live_answer, live_executed) = ask_saved(&live);
        let (restored_answer, restored_executed) = ask_saved(&restored);
        assert_eq!(restored_answer, live_answer, "`{with}`: answers differ");
        let (live_counts, restored_counts) = (counts(&live_executed), counts(&restored_executed));
        let signature = |counts: &BTreeMap<&str, usize>| {
            counts
                .iter()
                .filter(|(query, _)| query.ends_with("signature_") || query.ends_with("_key"))
                .map(|(query, n)| (query.to_string(), *n))
                .collect::<BTreeMap<_, _>>()
        };
        // Whatever the live database made again because the signature changed, the restored one
        // made again too.
        for (query, live_n) in signature(&live_counts) {
            let restored_n = restored_counts.get(query.as_str()).copied().unwrap_or(0);
            assert!(
                restored_n >= live_n,
                "`{with}`: the live database executed {query} {live_n} times and the restored one {restored_n}: \
                 something that read the signature was left as it was"
            );
        }
    }
}

/// The other half of the cutoff of a body: an edit that does change what a block holds is seen by
/// what found the block through the body. A fingerprint of a body that said "the same" would leave
/// the impls of the block as they were.
#[test]
fn an_edit_that_changes_a_block_is_seen_by_what_found_it_through_the_body() {
    let fixture = (IMPLS_IN_BODIES.fixture)(4);
    for (find, with) in [
        (
            "pub fn f0() { struct L0; impl L0 { fn g(&self) {} } }",
            "pub fn f0() { struct Q0; impl Q0 { fn g(&self) {} } }",
        ),
        ("struct L0;", "struct L0; struct M0;"),
        ("pub fn f0() { struct L0; impl L0 { fn g(&self) {} } }", "pub fn f0() { }"),
        ("fn g(&self) {}", "fn g(&self) { struct N; impl N { fn k(&self) {} } }"),
    ] {
        let mut live = TestDB::with_files(&fixture);
        let before = ask_with(&live, true).0;
        let mut restored = TestDB::restore(&live.save());
        let text = text_of(&live, FIXTURE_FIRST_FILE);
        assert!(text.contains(find), "`{find}` is not in the file");
        let text = text.replacen(find, with, 1);
        edit(&mut live, FIXTURE_FIRST_FILE, &text);
        edit(&mut restored, FIXTURE_FIRST_FILE, &text);

        let (live_answer, _) = ask_with(&live, true);
        let (restored_answer, _) = ask_with(&restored, true);
        assert_ne!(live_answer, before, "`{with}`: the edit changes nothing");
        assert_eq!(restored_answer, live_answer, "`{with}`: answers differ");
    }
}
