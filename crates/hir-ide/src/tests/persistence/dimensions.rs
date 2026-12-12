//! A restored database does what a live one does, however the workspace is shaped.
//!
//! Each dimension is a family of workspaces that grows in one way (more files in the crate, more
//! items in the edited file, more crates that depend on it, a longer chain of crates, more macro
//! calls, more impls in bodies), and an edit to the first file. The database is saved, restored,
//! and given the same edit as a live one; the restored one must execute no query more often than
//! the live one, at every size.
//!
//! What does not hold is marked with the reason. The mark is a promise to look at it: a dimension
//! that is marked and holds is a failure, and so is one that is marked and does not grow with the
//! size, since then it is a floor and not a gap.

use std::collections::BTreeMap;

use super::{MAIN as FIXTURE_FIRST_FILE, ask, ask_saved, counts, edit, text_of};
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
    gap: Option<&'static str>,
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

fn check(dimension: &Dimension) {
    let measured: Vec<_> = SIZES.iter().map(|&size| (size, extra(dimension, size))).collect();
    let summary = || {
        measured
            .iter()
            .map(|(size, (_, total))| format!("size {size}: {total} more"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match dimension.gap {
        None => {
            for (size, (more, _)) in &measured {
                assert!(
                    more.is_empty(),
                    "{}: at size {size} the restored database executed more than the live one: {more:#?}",
                    dimension.name
                );
            }
        }
        Some(why) => {
            let (first, last) = (&measured[0].1.1, &measured[measured.len() - 1].1.1);
            assert!(
                *last > 0,
                "{}: this was a known gap ({why}) and no longer is: remove the mark",
                dimension.name
            );
            assert!(
                last > first,
                "{}: the extra work does not grow with the size ({}): it is a floor, not what the mark says ({why})",
                dimension.name,
                summary()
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
    gap: None,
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
    gap: None,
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
    gap: Some(
        "the signatures of the items of a file are not saved, so each is made again to see that it is the same",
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
    gap: Some(
        "what a dependent read of this file is known only as the file's text, so any edit to it makes the dependent be made again",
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
    gap: None,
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
    gap: Some("as for dependents: each crate down the chain read this file"),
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
    gap: None,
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
    gap: Some(
        "the definition map of a block is found through the body of its function, and bodies are not saved",
    ),
};
