//! The properties of the parent module, for many shapes of crate.
//!
//! A shape is a fixture and a list of edits. For each, a database is made, asked everything, saved
//! and restored, and then
//!
//! * the restored database answers as it did and executes nothing;
//! * the same change a loader would make (every file's text, the crate graph, the proc macros)
//!   made to it again executes nothing, which it is only if everything it sets is set to what it
//!   already is, and an expander made now is taken for the one it was saved with;
//! * after each edit, it answers as a database that starts from nothing does, executes no query
//!   more often than that one, and executes the saved queries no more often than the database it
//!   was saved from.
//!
//! An edit that is marked as a known gap does not have to meet the last: the shape says why, and
//! the test fails if it meets it, so that the mark is taken off when the gap is closed.

use base_db::{FileId, SourceDatabase};
use test_fixture::ChangeFixture;

use super::{SAVED, ask, ask_saved, count, counts};
use crate::test_db::TestDB;

pub(super) enum How {
    Replace {
        find: &'static str,
        with: &'static str,
    },
    Prepend(&'static str),
    Append(&'static str),
    /// Set the crate graph that this fixture describes, as a change of configuration does.
    CrateGraph(&'static str),
    /// Load the fixture again with these proc macros (the names that its `proc_macros` line
    /// has), as a loader does when the macros have been built again or are not there.
    ProcMacros(&'static str),
}

pub(super) struct Edit {
    label: &'static str,
    /// Which file of the fixture, in the order it has them.
    file: usize,
    how: How,
    /// Why the saved queries are allowed to execute more often than they do in the database that
    /// was saved, if they are.
    known_gap: Option<&'static str>,
}

pub(super) struct Shape {
    name: &'static str,
    fixture: &'static str,
    /// What the answers to the fixture must contain, so that a shape that does not do what it
    /// is for (a proc macro that does not expand, an impl that is not found) fails.
    exercises: &'static [&'static str],
    edits: &'static [Edit],
}

const fn replace(label: &'static str, file: usize, find: &'static str, with: &'static str) -> Edit {
    Edit { label, file, how: How::Replace { find, with }, known_gap: None }
}

const fn append(label: &'static str, file: usize, text: &'static str) -> Edit {
    Edit { label, file, how: How::Append(text), known_gap: None }
}

const fn prepend(label: &'static str, file: usize, text: &'static str) -> Edit {
    Edit { label, file, how: How::Prepend(text), known_gap: None }
}

/// A database made from the shape, and the files of it.
fn build(shape: &Shape) -> (TestDB, Vec<FileId>) {
    let mut db = TestDB::default();
    let fixture = ChangeFixture::parse(shape.fixture);
    let files = fixture.files.iter().map(|it| it.file_id()).collect();
    fixture.change.apply(&mut db);
    (db, files)
}

/// What a loader does when it starts again over a restored database: it sets everything.
fn reload(db: &mut TestDB, shape: &Shape) {
    ChangeFixture::parse(shape.fixture).change.apply(db);
}

fn apply_edit(db: &mut TestDB, files: &[FileId], edit: &Edit, shape: &Shape) {
    if let How::CrateGraph(fixture) = edit.how {
        let graph = ChangeFixture::parse(fixture).change.source_change.crate_graph.unwrap();
        graph.set_in_db(db);
        return;
    }
    if let How::ProcMacros(names) = edit.how {
        let line = shape
            .fixture
            .lines()
            .find(|line| line.starts_with("//- proc_macros:"))
            .expect("a fixture with proc macros has a line that says which");
        let fixture = shape.fixture.replacen(line, &format!("//- proc_macros: {names}"), 1);
        ChangeFixture::parse(&fixture).change.apply(db);
        return;
    }
    let file = files[edit.file];
    let text = db.file_text(file).text(db).to_string();
    let new_text = match &edit.how {
        How::Replace { find, with } => {
            assert!(
                text.contains(find),
                "{}: `{}` is not in file {}:\n{text}",
                shape.name,
                find,
                edit.file
            );
            text.replacen(find, with, 1)
        }
        How::Prepend(it) => format!("{it}{text}"),
        How::Append(it) => format!("{text}{it}"),
        How::CrateGraph(_) | How::ProcMacros(_) => unreachable!(),
    };
    assert_ne!(text, new_text, "{}: the edit {} changes nothing", shape.name, edit.label);
    db.set_file_text(file, &new_text);
}

/// What an edit costs a database that starts from nothing.
fn cold(shape: &Shape, edit: &Edit) -> (String, Vec<String>) {
    let (mut db, files) = build(shape);
    apply_edit(&mut db, &files, edit, shape);
    ask(&db)
}

fn restored_from(db: &mut TestDB, shape: &Shape) -> TestDB {
    let mut restored = TestDB::restore(&db.save());
    reload(&mut restored, shape);
    restored
}

pub(super) fn a_restored_database_executes_nothing(shape: &Shape) {
    let (mut live, _) = build(shape);
    let (answer, executed) = ask_saved(&live);
    assert!(!executed.is_empty(), "{}: the first question had no work to do", shape.name);
    let (broad, _) = ask(&live);
    for what in shape.exercises {
        assert!(broad.contains(what), "{}: `{what}` is not in the answers:\n{broad}", shape.name);
    }

    let restored = TestDB::restore(&live.save());
    let (restored_answer, executed) = ask_saved(&restored);

    assert_eq!(
        restored_answer, answer,
        "{}: the restored database answers differently",
        shape.name
    );
    assert!(executed.is_empty(), "{}: a restored database re-executed: {executed:#?}", shape.name);
}

pub(super) fn loading_again_over_a_restored_database_executes_nothing(shape: &Shape) {
    let (mut live, _) = build(shape);
    let (answer, _) = ask_saved(&live);

    let restored = restored_from(&mut live, shape);
    let (restored_answer, executed) = ask_saved(&restored);

    assert_eq!(restored_answer, answer, "{}: the database answers differently", shape.name);
    assert!(executed.is_empty(), "{}: setting what was set re-executed: {executed:#?}", shape.name);
}

pub(super) fn every_edit_costs_no_more_than_it_should(shape: &Shape) {
    for edit in shape.edits {
        let context = format!("{}: {}", shape.name, edit.label);
        let (mut live, files) = build(shape);
        let (before, _) = ask(&live);
        let mut restored = restored_from(&mut live, shape);

        apply_edit(&mut live, &files, edit, shape);
        apply_edit(&mut restored, &files, edit, shape);

        let (live_answer, live_executed) = ask(&live);
        let (restored_answer, restored_executed) = ask(&restored);
        let (cold_answer, cold_executed) = cold(shape, edit);

        assert_eq!(
            restored_answer, live_answer,
            "{context}: answers differ from the live database"
        );
        if matches!(edit.how, How::CrateGraph(_) | How::ProcMacros(_)) {
            assert_ne!(before, live_answer, "{context}: the edit changes nothing");
        }
        assert_eq!(restored_answer, cold_answer, "{context}: answers differ from a cold start");

        let (live_counts, restored_counts, cold_counts) =
            (counts(&live_executed), counts(&restored_executed), counts(&cold_executed));
        for (query, n) in &restored_counts {
            // A fingerprint is asked for the items that an edit removed too, since what is saved
            // is checked in no order and the definition map that says they are gone may come
            // after: a database that starts from nothing has no such item. It costs a lookup.
            if query.ends_with("_signature_fingerprint") || *query == "body_fingerprint" {
                continue;
            }
            let cold_n = cold_counts.get(query).copied().unwrap_or(0);
            assert!(
                *n <= cold_n,
                "{context}: {query} executed {n} times, more than {cold_n} from a cold start\n\
                 restored: {restored_executed:#?}\ncold: {cold_executed:#?}"
            );
        }
        let more_than_live: Vec<_> = SAVED
            .iter()
            .filter(|query| {
                restored_counts.get(*query).copied().unwrap_or(0)
                    > live_counts.get(*query).copied().unwrap_or(0)
            })
            .collect();
        match (edit.known_gap, more_than_live.is_empty()) {
            (None, false) => panic!(
                "{context}: {more_than_live:?} executed more often than in the live database\n\
                 restored: {restored_executed:#?}\nlive: {live_executed:#?}"
            ),
            (Some(why), true) => {
                panic!("{context}: this was a known gap ({why}) and no longer is: remove the mark")
            }
            _ => {}
        }
    }
}

macro_rules! shapes {
    ($($name:ident: $shape:expr;)*) => {$(
        mod $name {
            use super::*;


            #[test]
            fn a_restored_database_executes_nothing() {
                super::a_restored_database_executes_nothing(&$shape);
            }

            #[test]
            fn loading_again_over_a_restored_database_executes_nothing() {
                super::loading_again_over_a_restored_database_executes_nothing(&$shape);
            }

            #[test]
            fn every_edit_costs_no_more_than_it_should() {
                super::every_edit_costs_no_more_than_it_should(&$shape);
            }
        }
    )*};
}

shapes! {
    modules_and_globs: MODULES_AND_GLOBS;
    generics_and_unusual_self_types: GENERICS;
    impls_in_bodies: IMPLS_IN_BODIES;
    macro_rules_that_make_impls: MACRO_RULES;
    builtin_derives: BUILTIN_DERIVES;
    attribute_proc_macros: ATTRIBUTE_PROC_MACROS;
    derive_and_bang_proc_macros: DERIVE_AND_BANG_PROC_MACROS;
    impls_in_unnamed_consts: UNNAMED_CONSTS;
    cfg_that_selects_impls: CFG;
    derives_that_put_impls_in_unnamed_consts: DERIVES_IN_CONSTS;
    every_kind_of_item: EVERY_KIND_OF_ITEM;
    real_crates_of_this_repository: real_crates();
    literals_and_unusual_syntax_in_bodies: LITERALS;
}

const MODULES_AND_GLOBS: Shape = Shape {
    name: "modules and globs",
    fixture: r##"
//- /main.rs crate:main deps:dep
pub mod a;
pub mod b;
pub use a::*;
use dep::Thing;
impl Thing for Item {}
//- /a.rs
pub struct Item;
pub mod nested {
    pub struct Deep;
    impl Deep { pub fn f(&self) {} }
}
impl Item { pub fn g(&self) {} }
//- /b.rs
pub use crate::a::nested::Deep as Renamed;
pub enum E { A, B(u32), C { x: u8 } }
impl E { pub fn is_a(&self) -> bool { matches!(self, E::A) } }
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["Renamed", "inherent impls of"],
    edits: &[
        prepend("a comment", 1, "// a comment\n"),
        append("an item", 1, "\npub struct Added;\n"),
        replace("a function body", 1, "pub fn g(&self) {}", "pub fn g(&self) { let _ = 1; }"),
        replace("rename what a glob exports", 1, "pub struct Item;", "pub struct Item2;"),
        replace(
            "move a re-export",
            2,
            "crate::a::nested::Deep as Renamed",
            "crate::a::Item as Renamed",
        ),
        replace("a variant", 2, "C { x: u8 }", "C { x: u8 }, D"),
        replace("a module's visibility", 0, "pub mod b;", "mod b;"),
        append("a dependency's trait", 3, "\npub trait Another {}\n"),
    ],
};

const GENERICS: Shape = Shape {
    name: "generics and unusual self types",
    fixture: r##"
//- /main.rs crate:main deps:dep
use dep::{Other, Thing};
pub struct Wrapper<T>(T);
pub struct Plain;
impl<T> Wrapper<T> { pub fn get(&self) -> &T { &self.0 } }
impl<T> Thing for Wrapper<T> {}
impl<T> Other for T {}
impl Thing for &Plain {}
impl Thing for (Plain, Plain) {}
impl Thing for [Plain] {}
impl Thing for [Plain; 2] {}
impl Thing for dyn Other {}
impl Thing for fn(Plain) {}
impl Thing for *const Plain {}
impl<T: Other> Thing for Option<T> where T: Thing {}
//- /dep.rs crate:dep
pub trait Thing {}
pub trait Other {}
"##,
    exercises: &["blanket impls of", "Wrapper"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace(
            "a reference becomes a mutable one",
            0,
            "impl Thing for &Plain {}",
            "impl Thing for &mut Plain {}",
        ),
        replace("a blanket impl goes", 0, "impl<T> Other for T {}\n", ""),
        replace("an array changes its length", 0, "[Plain; 2]", "[Plain; 3]"),
        append("an impl is added", 0, "\nimpl Thing for Plain {}\n"),
        replace("a bound changes", 0, "T: Other", "T: Thing"),
        append("a trait is added to the dependency", 1, "\npub trait Third {}\n"),
    ],
};

const IMPLS_IN_BODIES: Shape = Shape {
    name: "impls in function bodies",
    fixture: r##"
//- /main.rs crate:main deps:dep
use dep::Thing;
pub struct Local;
pub fn with_items() -> u32 {
    struct Hidden;
    impl Hidden { fn h(&self) -> u32 { 1 } }
    impl Thing for Hidden {}
    impl Local { fn from_block(&self) {} }
    fn inner() { impl Thing for Local {} }
    Hidden.h()
}
impl Local {
    pub fn method(&self) -> u32 {
        struct InMethod;
        impl Thing for InMethod {}
        2
    }
}
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["block in"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace("a body that has no items", 0, "Hidden.h()", "Hidden.h() + 1"),
        replace("an impl in a body goes", 0, "    impl Thing for Hidden {}\n", ""),
        replace(
            "an impl in a body is added",
            0,
            "impl Local { fn from_block(&self) {} }",
            "impl Local { fn from_block(&self) {} }\n    impl Thing for Local {}",
        ),
        replace("a body's item is renamed", 0, "struct Hidden;", "struct Hidden2;"),
        replace(
            "a nested fn changes",
            0,
            "fn inner() { impl Thing for Local {} }",
            "fn inner() { }",
        ),
        append("an item outside every body", 0, "\npub struct After;\n"),
    ],
};

const MACRO_RULES: Shape = Shape {
    name: "macro_rules that make impls",
    fixture: r##"
//- /main.rs crate:main deps:dep
#[macro_use]
mod macros;
use dep::{Thing, make_thing};
pub struct A;
pub struct B;
impl_thing!(A);
make_thing!(B);
//- /macros.rs
macro_rules! impl_thing {
    ($t:ident) => {
        impl Thing for $t {}
        impl $t { pub fn made(&self) {} }
    };
}
//- /dep.rs crate:dep
pub trait Thing {}
#[macro_export]
macro_rules! make_thing {
    ($t:ident) => { impl $crate::Thing for $t {} };
}
"##,
    exercises: &["inherent impls of 1:0:A", "for 1:0:B"],
    edits: &[
        prepend("a comment in the macro's file", 1, "// a comment\n"),
        prepend("a comment in the exporting crate", 2, "// a comment\n"),
        replace(
            "the macro makes more",
            1,
            "impl $t { pub fn made(&self) {} }",
            "impl $t { pub fn made(&self) {} }\n        impl $t { pub fn more(&self) {} }",
        ),
        replace("the macro makes less", 1, "impl Thing for $t {}", ""),
        replace("the exported macro makes less", 2, "{ impl $crate::Thing for $t {} }", "{ }"),
        replace("a call has another argument", 0, "impl_thing!(A);", "impl_thing!(B);"),
        replace("a call goes", 0, "make_thing!(B);", ""),
        append("a call is added", 0, "\nimpl_thing!(B);\n"),
    ],
};

const BUILTIN_DERIVES: Shape = Shape {
    name: "builtin derives",
    fixture: r##"
//- minicore: derive, clone, copy, eq
//- /main.rs
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct P { x: u32 }
#[derive(Clone)]
pub enum Q { A, B(P) }
pub struct Plain;
impl Plain { pub fn f(&self) {} }
"##,
    exercises: &["1 derived"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace(
            "a derive is added",
            0,
            "#[derive(Clone)]\npub enum Q",
            "#[derive(Clone, PartialEq)]\npub enum Q",
        ),
        replace("a derive goes", 0, "#[derive(Clone, Copy, PartialEq, Eq)]", "#[derive(Clone)]"),
        replace("a field changes", 0, "x: u32", "x: u64"),
        replace("a body", 0, "pub fn f(&self) {}", "pub fn f(&self) { let _ = 0; }"),
        append("a derived type is added", 0, "\n#[derive(Clone)]\npub struct R;\n"),
    ],
};

const ATTRIBUTE_PROC_MACROS: Shape = Shape {
    name: "attribute proc macros",
    fixture: r##"
//- proc_macros: identity, input_replace, generate_suffixed_type
//- /main.rs crate:main deps:dep
use dep::Thing;
use proc_macros::{generate_suffixed_type, identity, input_replace};
#[identity]
pub struct Plain;
#[identity]
impl Thing for Plain {}
#[input_replace(pub struct Replaced;)]
pub struct Original;
#[generate_suffixed_type]
struct Gen;
#[identity]
pub fn function() -> u32 {
    struct InBody;
    impl Thing for InBody {}
    1
}
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["Replaced", "GenSuffix"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace(
            "the attributed item",
            0,
            "#[identity]\npub struct Plain;",
            "#[identity]\npub struct Plain { x: u32 }",
        ),
        replace(
            "the attributed impl is for another type",
            0,
            "#[identity]\nimpl Thing for Plain {}",
            "#[identity]\nimpl Thing for Gen {}",
        ),
        replace(
            "the attribute's input",
            0,
            "#[input_replace(pub struct Replaced;)]",
            "#[input_replace(pub struct Replaced2;)]",
        ),
        replace(
            "an attribute goes",
            0,
            "#[identity]\nimpl Thing for Plain {}",
            "impl Thing for Plain {}",
        ),
        replace(
            "an attribute is added",
            0,
            "pub struct Original;",
            "#[identity]\npub struct Original;",
        ),
        replace("a body that the attribute is on", 0, "    1\n}", "    1 + 1\n}"),
        replace("an item in that body", 0, "struct InBody;", "struct InBody2;"),
        append("a dependency's trait", 1, "\npub trait Another {}\n"),
        Edit {
            label: "a proc macro is no longer there",
            file: 0,
            how: How::ProcMacros("identity, generate_suffixed_type"),
            known_gap: None,
        },
    ],
};

const DERIVE_AND_BANG_PROC_MACROS: Shape = Shape {
    name: "derive and bang proc macros",
    fixture: r##"
//- proc_macros: derive_identity, mirror, shorten
//- /main.rs crate:main deps:dep
use dep::Thing;
#[derive(proc_macros::DeriveIdentity)]
pub struct Derived;
proc_macros::mirror! { {} Mirrored struct }
impl Thing for Derived {}
impl Thing for Mirrored {}
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["Mirrored"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace("the derived type", 0, "pub struct Derived;", "pub struct Derived { x: u32 }"),
        replace("the bang macro's input", 0, "{} Mirrored struct", "{} Mirrored2 struct"),
        replace("the derive goes", 0, "#[derive(proc_macros::DeriveIdentity)]\n", ""),
        append("another bang call", 0, "\nproc_macros::mirror! { {} Another struct }\n"),
    ],
};

const UNNAMED_CONSTS: Shape = Shape {
    name: "impls in unnamed consts",
    fixture: r##"
//- /main.rs crate:main deps:dep
mod other;
use dep::Thing;
pub struct S;
const _: () = {
    impl Thing for S {}
    impl S { pub fn hidden(&self) {} }
};
pub fn plain() -> u32 { 1 }
//- /other.rs
pub fn elsewhere() -> u32 { 2 }
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["inherent impls of 1:0:S", "for 1:0:S"],
    edits: &[
        prepend("a comment in the crate root", 0, "// a comment\n"),
        replace(
            "a body in the crate root, away from the const",
            0,
            "pub fn plain() -> u32 { 1 }",
            "pub fn plain() -> u32 { 1 + 1 }",
        ),
        replace("a body in another file", 1, "{ 2 }", "{ 2 + 2 }"),
        replace("the const's impl goes", 0, "    impl Thing for S {}\n", ""),
        replace(
            "the const's inherent impl changes",
            0,
            "pub fn hidden(&self) {}",
            "pub fn hidden(&self) { let _ = 0; }",
        ),
    ],
};

const CFG: Shape = Shape {
    name: "cfg that selects impls",
    fixture: r##"
//- /main.rs crate:main deps:dep cfg:feature=x
use dep::Thing;
pub struct A;
#[cfg(feature = "x")]
impl Thing for A {}
#[cfg(not(feature = "x"))]
impl A { pub fn without(&self) {} }
#[cfg(feature = "x")]
pub struct OnlyWithX;
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["OnlyWithX"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace(
            "the cfg on an impl changes",
            0,
            "#[cfg(feature = \"x\")]\nimpl Thing for A {}",
            "#[cfg(feature = \"y\")]\nimpl Thing for A {}",
        ),
        Edit {
            label: "the feature is turned off",
            file: 0,
            how: How::CrateGraph(
                r##"
//- /main.rs crate:main deps:dep
use dep::Thing;
//- /dep.rs crate:dep
pub trait Thing {}
"##,
            ),
            known_gap: None,
        },
    ],
};

const EVERY_KIND_OF_ITEM: Shape = Shape {
    name: "every kind of item",
    fixture: r##"
//- /main.rs crate:main deps:dep
extern crate dep as renamed;
use renamed::Thing;
pub const C: u32 = 1;
pub static S: u32 = 2;
pub type Alias = Holder;
pub union U { a: u32, b: f32 }
pub struct Holder;
pub trait WithItems {
    type Assoc;
    const K: u32;
    fn required(&self);
    fn provided(&self) -> u32 { 3 }
}
impl WithItems for Holder {
    type Assoc = u32;
    const K: u32 = 4;
    fn required(&self) {}
}
impl Thing for Alias {}
pub(crate) mod private { pub(super) fn hidden() {} }
extern "C" { pub fn external(x: u32) -> u32; }
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &["WithItems", "Alias"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace("a constant's value", 0, "pub const C: u32 = 1;", "pub const C: u32 = 5;"),
        replace("an alias", 0, "pub type Alias = Holder;", "pub type Alias = U;"),
        replace("an associated type", 0, "type Assoc = u32;", "type Assoc = u64;"),
        replace(
            "a provided method's body",
            0,
            "fn provided(&self) -> u32 { 3 }",
            "fn provided(&self) -> u32 { 6 }",
        ),
        replace("a visibility", 0, "pub(crate) mod private", "mod private"),
        replace(
            "an extern fn",
            0,
            "pub fn external(x: u32) -> u32;",
            "pub fn external(x: u64) -> u32;",
        ),
        replace(
            "the extern crate's name",
            0,
            "extern crate dep as renamed;",
            "extern crate dep as other;",
        ),
    ],
};

/// What libraries do: derives whose impls are in an unnamed const, on many types in one file and
/// in another, next to functions that are edited, and an unnamed const in a function body.
const DERIVES_IN_CONSTS: Shape = Shape {
    name: "derives that put impls in unnamed consts",
    fixture: r##"
//- proc_macros: derive_in_const
//- minicore: derive
//- /main.rs crate:main deps:dep
mod types;
use proc_macros::DeriveInConst;
#[derive(DeriveInConst)]
pub struct First { pub a: u32 }
#[derive(DeriveInConst)]
pub enum Second { A, B(u32) }
#[derive(DeriveInConst)]
pub struct Third;
pub fn unrelated() -> u32 { 1 }
pub fn with_const() {
    const _: () = {
        impl First { pub fn from_fn(&self) {} }
    };
}
//- /types.rs
use proc_macros::DeriveInConst;
#[derive(DeriveInConst)]
pub struct Fourth;
pub fn elsewhere() -> u32 { 2 }
//- /dep.rs crate:dep
pub trait Thing {}
"##,
    exercises: &[
        "inherent impls of 3:0:First: 1",
        "Thing for 3:0:Second",
        "Thing for 3:0:Third",
        "Thing for 3:1:Fourth",
    ],
    edits: &[
        prepend("a comment in the file with the derives", 0, "// a comment\n"),
        replace(
            "a body in that file, away from the derives",
            0,
            "pub fn unrelated() -> u32 { 1 }",
            "pub fn unrelated() -> u32 { 1 + 1 }",
        ),
        replace("a body in another file", 1, "{ 2 }", "{ 2 + 2 }"),
        replace("a field of a derived type", 0, "pub a: u32", "pub a: u64"),
        replace("a variant of a derived enum", 0, "B(u32)", "B(u32), C"),
        replace(
            "a derive goes",
            0,
            "#[derive(DeriveInConst)]\npub struct Third;",
            "pub struct Third;",
        ),
        replace("a derived type is renamed", 0, "pub struct Third;", "pub struct Third2;"),
        append("a derived type is added", 0, "\n#[derive(DeriveInConst)]\npub struct Fifth;\n"),
        replace(
            "the const in the body",
            0,
            "impl First { pub fn from_fn(&self) {} }",
            "impl First { pub fn from_fn(&self) { let _ = 0; } }",
        ),
        append("a dependency's trait", 2, "\npub trait Another {}\n"),
    ],
};

/// A library's derives are calls to a proc macro server, and an edit that does not change the input
/// of a derive must not make that call again: after a restore, the derives that an edit expands
/// again are the ones whose input it changed, and no others.
#[test]
fn an_edit_expands_again_only_the_derives_whose_input_it_changed() {
    let shape = &DERIVES_IN_CONSTS;
    // The edit, and how many derives (of the four) it changes the input of.
    let expected: &[(&str, usize)] = &[
        ("a comment in the file with the derives", 0),
        ("a body in that file, away from the derives", 0),
        ("a body in another file", 0),
        ("the const in the body", 0),
        ("a dependency's trait", 0),
        ("a field of a derived type", 1),
        ("a variant of a derived enum", 1),
        ("a derived type is added", 1),
    ];
    for &(label, changed) in expected {
        let edit = shape.edits.iter().find(|edit| edit.label == label).expect(label);
        let (mut live, files) = build(shape);
        let (_, first) = ask(&live);
        assert_eq!(
            count(&first, "expand_proc_macro_of"),
            4,
            "{label}: the first question has four derives to expand: {first:#?}"
        );
        let mut restored = restored_from(&mut live, shape);
        apply_edit(&mut restored, &files, edit, shape);
        let (_, executed) = ask(&restored);
        assert_eq!(
            count(&executed, "expand_proc_macro_of"),
            changed,
            "{label}: the derives expanded again after a restore: {executed:#?}"
        );
    }
}

/// The files of crates of this repository, as a fixture: code that people wrote and that has every
/// shape of syntax in it, which what is saved of bodies and signatures has to survive and which a
/// fixture written for a test does not. Each crate is a directory of the fixture, its root first.
fn real_crates() -> Shape {
    fn files_of(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
            .map(|entry| entry.expect("an entry of a directory").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                files_of(&path, found);
            } else if path.extension().is_some_and(|it| it == "rs") {
                found.push(path);
            }
        }
    }

    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut fixture = String::new();
    for (name, src) in [("stdx", "crates/stdx/src"), ("la_arena", "lib/la-arena/src")] {
        let src = repository.join(src);
        let mut files = Vec::new();
        files_of(&src, &mut files);
        let root = src.join("lib.rs");
        files.retain(|it| *it != root);
        files.insert(0, root);
        for file in files {
            let relative = file.strip_prefix(&src).expect("a file of the directory");
            let header = if relative == std::path::Path::new("lib.rs") {
                format!("//- /{name}/lib.rs crate:{name} edition:2024\n")
            } else {
                format!("//- /{name}/{}\n", relative.display())
            };
            fixture += &header;
            fixture += &std::fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
            fixture.push('\n');
        }
    }
    Shape {
        name: "real crates of this repository",
        fixture: Box::leak(fixture.into_boxed_str()),
        exercises: &["trim_indent", "Arena"],
        edits: REAL_CRATES_EDITS,
    }
}

const REAL_CRATES_EDITS: &[Edit] = &[
    prepend("a comment", 0, "// a comment\n"),
    append("an item", 0, "\npub struct Added;\n"),
    replace(
        "a function body",
        0,
        "pub fn indent_string(s: &str, indent_level: u8) -> String {",
        "pub fn indent_string(s: &str, indent_level: u8) -> String {\n    let _unused = 1;",
    ),
];

const LITERALS: Shape = Shape {
    name: "literals and unusual syntax in bodies",
    fixture: r##"
//- /main.rs crate:main edition:2024
pub const BIG: u128 = 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF;
pub const LOW: i128 = -170141183460469231731687303715884105728;
pub const NOT_A_NUMBER: f64 = 0.0 / 0.0;
pub static TABLE: [f32; 3] = [1e38, -0.0, f32::MAX];
pub fn literals() {
    let _ = (0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFFu128, -170141183460469231731687303715884105728i128);
    let _ = (1e308f64, 1.5e-320, 0.1f32, 0b1010_1010u8, 0o777i16, 'x', '\u{1F600}', b'a', b'\xff');
    let _ = (b"bytes\x00\xff", c"c string", r#"raw "string""#, br"raw bytes", "escapes\n\t\u{7f}");
    let _ = (1.0f64).to_bits();
    let tuple = ((1, 2), 3);
    let _ = tuple.0.1;
}
pub fn control(x: Option<u32>) -> u32 {
    let Some(y) = x else { return 0 };
    let r = 'outer: loop {
        for i in 0..y {
            if i > 3 { break 'outer i; }
            while let Some(_) = None::<u8> { continue 'outer; }
        }
        break 0;
    };
    let f = async move { r + 1 };
    let g = |a: u32, b| -> u32 { a + b };
    let _ = (f, g(1, 2), unsafe { core::mem::zeroed::<u8>() });
    match r { 0..=9 | 100.. => 1, n @ (10 | 20) if n > 5 => 2, _ => const { 3 } }
}
pub struct Generic<'a, T: 'a + ?Sized, const N: usize = 3>(&'a T, [u8; N]);
impl<'a, T: 'a + ?Sized, const N: usize> Generic<'a, T, N> {
    pub const fn size(&self) -> usize { N + core::mem::size_of::<[u8; N]>() }
}
pub fn higher<F>(f: F) where F: for<'b> Fn(&'b str) -> &'b str, { let _ = f("x"); }
pub trait Tr { type A: Default; const C: usize; fn m(&self) -> Self::A { Default::default() } }
impl Tr for u8 { type A = [u8; 4]; const C: usize = 1 << 3; }
pub union U { a: u32, b: f32 }
pub extern "C" fn abi(u: U) -> u32 { unsafe { u.a } }
pub unsafe extern "system" fn other_abi() {}
"##,
    exercises: &["literals", "Generic", "abi"],
    edits: &[
        prepend("a comment", 0, "// a comment\n"),
        replace(
            "a literal",
            0,
            "pub fn literals() {",
            "pub fn literals() {\n    let _changed = 340282366920938463463374607431768211455u128;",
        ),
        replace(
            "a signature",
            0,
            "pub fn control(x: Option<u32>) -> u32 {",
            "pub fn control(x: Option<u64>) -> u32 {",
        ),
        replace("a generic default", 0, "const N: usize = 3>", "const N: usize = 4>"),
    ],
};
