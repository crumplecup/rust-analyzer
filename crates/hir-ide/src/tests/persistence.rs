//! A database that was saved and restored does no work that the one it was saved from would not.
//!
//! Every test makes a database from a fixture, asks it for the definition map and the impl
//! indexes of every crate, saves it to bytes, and restores those into a new database, as the next
//! process would. What is then counted is the queries that execute: asking the restored database
//! what the first one was asked must execute nothing, and after an edit
//!
//! * the answers are those of a database that starts from nothing, and
//! * no query executes more often than it does in that database.
//!
//! What a restored database does not keep is the early cutoff through queries that are not saved.
//! A saved query that read an unsaved one (the item tree of a file, say) is remembered as having
//! read the files, so editing a file runs it again even where the item tree would have come out as
//! it was, and that is what a database that was never saved does not have to do. It happens once
//! for each file, and `a_body_edit_after_a_restore_runs_what_read_the_file` pins down how much it
//! is.

use std::collections::BTreeMap;

use base_db::{FileId, SourceDatabase, all_crates};
use expect_test::{Expect, expect};
use hir_def::nameres::crate_def_map;
use test_fixture::WithFixture;

use crate::{
    method_resolution::{InherentImpls, TraitImpls},
    test_db::TestDB,
};

const MAIN: u32 = 0;
const INNER: u32 = 1;
const DEP: u32 = 2;
const OTHER: u32 = 3;

/// Four crates: `main` has a module in a second file, a macro that makes an item, and both kinds
/// of impl, and reads `dep`; `other` has nothing to do with the rest.
const FIXTURE: &str = r#"
//- /main.rs crate:main deps:dep
mod inner;
use dep::Thing;
macro_rules! make { () => { pub struct Made; }; }
make!();
pub struct Local;
impl Thing for Local {}
impl Local {
    pub fn method(&self) -> u32 { 1 }
}
//- /inner.rs
pub fn inside() -> u32 { 2 }
//- /dep.rs crate:dep
pub trait Thing {}
//- /other.rs crate:other
pub struct Alone;
impl Alone {
    pub fn alone(&self) {}
}
"#;

/// What the database says about every crate: its definition map, written out, after its impl
/// indexes have been read.
fn answers(db: &TestDB) -> String {
    crate::attach_db(db, || {
        let mut out = String::new();
        for &krate in all_crates(db).iter() {
            out += &crate_def_map(db, krate).dump(db);
            InherentImpls::for_crate(db, krate);
            TraitImpls::for_crate(db, krate);
        }
        out
    })
}

/// The answers, and the queries that executed to give them, in a fixed order.
fn ask(db: &TestDB) -> (String, Vec<String>) {
    let mut answer = String::new();
    let (mut executed, _) = db.log_executed(|| answer = answers(db));
    executed.sort();
    (answer, executed)
}

fn count(executed: &[String], query: &str) -> usize {
    executed.iter().filter(|it| it.as_str() == query).count()
}

fn text_of(db: &TestDB, file: u32) -> String {
    db.file_text(FileId::from_raw(file)).text(db).to_string()
}

fn edit(db: &mut TestDB, file: u32, text: &str) {
    db.set_file_text(FileId::from_raw(file), text);
}

/// A database made from the fixture and asked everything once, and a copy of it restored from
/// bytes. Both have been asked nothing since, and what the first answered is returned.
fn live_and_restored() -> (TestDB, TestDB, String) {
    let mut live = TestDB::with_files(FIXTURE);
    let (answer, executed) = ask(&live);
    assert!(!executed.is_empty(), "the first question should have had work to do");
    let restored = TestDB::restore(&live.save());
    (live, restored, answer)
}

#[test]
fn a_restored_database_executes_nothing_to_answer_what_it_was_asked() {
    let (_live, restored, answer) = live_and_restored();

    let (restored_answer, executed) = ask(&restored);

    assert_eq!(restored_answer, answer);
    assert!(executed.is_empty(), "a restored database re-executed: {executed:#?}");
}

#[test]
fn a_restored_database_that_is_saved_again_still_executes_nothing() {
    let (_live, mut restored, answer) = live_and_restored();
    // Nothing is asked of it before it is saved: what it holds is what it was restored from.
    let mut twice = TestDB::restore(&restored.save());

    let (twice_answer, executed) = ask(&twice);
    assert_eq!(twice_answer, answer);
    assert!(executed.is_empty(), "a database restored twice re-executed: {executed:#?}");

    // And one that was asked, and saved after that.
    let thrice = TestDB::restore(&twice.save());
    let (thrice_answer, executed) = ask(&thrice);
    assert_eq!(thrice_answer, answer);
    assert!(executed.is_empty(), "a database restored three times re-executed: {executed:#?}");
}

#[test]
fn setting_the_text_a_file_already_has_executes_nothing() {
    let (_live, mut restored, answer) = live_and_restored();

    let same = text_of(&restored, MAIN);
    edit(&mut restored, MAIN, &same);
    let same = text_of(&restored, INNER);
    edit(&mut restored, INNER, &same);

    let (restored_answer, executed) = ask(&restored);
    assert_eq!(restored_answer, answer);
    assert!(executed.is_empty(), "setting unchanged text re-executed: {executed:#?}");
}

/// The queries whose results are saved with the database.
const SAVED: &[&str] =
    &["crate_local_def_map", "block_def_map", "inherent_impls_for_crate", "trait_impls_for_crate"];

fn counts(executed: &[String]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for query in executed {
        *counts.entry(query.as_str()).or_default() += 1;
    }
    counts
}

/// What a database made from the fixture, with these texts set, executes to answer everything,
/// having been asked nothing before: the cost of starting from nothing.
fn cold(edits: &[(u32, &str)]) -> (String, Vec<String>) {
    let mut db = TestDB::with_files(FIXTURE);
    for &(file, text) in edits {
        edit(&mut db, file, text);
    }
    ask(&db)
}

/// After the edits, the restored database gives the answers of one that starts from nothing, and
/// executes no query more often than that one does. Returns what it executed.
fn assert_no_dearer_than_a_cold_start(
    restored: &TestDB,
    edits: &[(u32, &str)],
    context: &str,
) -> Vec<String> {
    let (restored_answer, restored_executed) = ask(restored);
    let (cold_answer, cold_executed) = cold(edits);
    assert_eq!(restored_answer, cold_answer, "{context}: answers differ from a cold start");

    let cold_counts = counts(&cold_executed);
    for (query, n) in counts(&restored_executed) {
        let cold_n = cold_counts.get(query).copied().unwrap_or(0);
        assert!(
            n <= cold_n,
            "{context}: {query} executed {n} times, more than {cold_n} from a cold start\nrestored: {restored_executed:#?}\ncold: {cold_executed:#?}"
        );
    }
    restored_executed
}

/// Make an edit to a restored database, and check what it costs.
fn assert_edit_costs_no_more_than_a_cold_start(file: u32, new_text: &str) -> Vec<String> {
    let (_live, mut restored, _) = live_and_restored();
    edit(&mut restored, file, new_text);
    assert_no_dearer_than_a_cold_start(&restored, &[(file, new_text)], "after one edit")
}

fn with_a_body_edit(main: &str) -> String {
    let edited =
        main.replace("pub fn method(&self) -> u32 { 1 }", "pub fn method(&self) -> u32 { 1 + 1 }");
    assert!(edited.contains("1 + 1"));
    edited
}

#[test]
fn typing_in_a_body_after_a_restore_costs_no_more_than_a_cold_start() {
    let text = with_a_body_edit(&text_of(&TestDB::with_files(FIXTURE), MAIN));

    assert_edit_costs_no_more_than_a_cold_start(MAIN, &text);
}

#[test]
fn adding_an_item_after_a_restore_costs_no_more_than_a_cold_start() {
    let text = format!("{}\npub struct Added;\n", text_of(&TestDB::with_files(FIXTURE), INNER));
    let (_live, mut restored, _) = live_and_restored();
    edit(&mut restored, INNER, &text);

    let executed = assert_no_dearer_than_a_cold_start(&restored, &[(INNER, &text)], "added item");

    assert_eq!(count(&executed, "crate_local_def_map"), 1, "{executed:#?}");
    assert!(ask(&restored).0.contains("Added"), "the new item is not in the definition map");
}

#[test]
fn an_edit_to_one_crate_leaves_the_other_crates_alone_after_a_restore() {
    let (_live, mut restored, _) = live_and_restored();
    let text = format!("{}\npub struct Added;\n", text_of(&restored, OTHER));
    edit(&mut restored, OTHER, &text);

    let (_, executed) = ask(&restored);

    // `other` is read by nothing, and reads nothing: only its own maps and indexes are made again.
    assert_eq!(count(&executed, "crate_local_def_map"), 1, "{executed:#?}");
    assert_eq!(count(&executed, "inherent_impls_for_crate"), 1, "{executed:#?}");
    assert_eq!(count(&executed, "trait_impls_for_crate"), 1, "{executed:#?}");
}

#[test]
fn an_edit_to_a_dependency_costs_no_more_than_a_cold_start() {
    let text = format!("{}\npub trait Another {{}}\n", text_of(&TestDB::with_files(FIXTURE), DEP));

    assert_edit_costs_no_more_than_a_cold_start(DEP, &text);
}

/// Each step of a run of edits costs no more than a cold start with the edits so far, whatever
/// the edits before it were: a restore does not leave something behind that a later edit pays
/// for.
#[test]
fn a_run_of_edits_costs_no_more_than_a_cold_start_at_each_step() {
    let (_live, mut restored, _) = live_and_restored();
    let main = text_of(&restored, MAIN);
    let steps: Vec<(u32, String)> = vec![
        (MAIN, main.replace("{ 1 }", "{ 3 }")),
        (INNER, "pub fn inside() -> u32 { 4 }\npub struct New;\n".to_owned()),
        (OTHER, "pub struct Alone;\nimpl Alone { pub fn renamed(&self) {} }\n".to_owned()),
        (MAIN, main.replace("make!();", "make!();\nmake!();")),
        (MAIN, main.clone()),
    ];

    let mut so_far: Vec<(u32, &str)> = Vec::new();
    for (step, (file, text)) in steps.iter().enumerate() {
        edit(&mut restored, *file, text);
        so_far.push((*file, text));
        assert_no_dearer_than_a_cold_start(&restored, &so_far, &format!("step {step}"));
    }
}

/// The cost of the first edit to a file after a restore, written down. The queries that read the
/// file are run again whether or not what they read from it has changed, because what a restored
/// query remembers is the file and not the item tree it was made from. A body edit does not change
/// the item tree, so a database that was never saved stops there; this one does not.
///
/// If this fails because the saved queries no longer execute, that is an improvement: save the item
/// tree, and change what is asserted.
#[test]
fn a_body_edit_after_a_restore_runs_what_read_the_file() {
    let (mut live, mut restored, _) = live_and_restored();
    let text = with_a_body_edit(&text_of(&live, MAIN));
    edit(&mut live, MAIN, &text);
    edit(&mut restored, MAIN, &text);

    let (_, live_executed) = ask(&live);
    let (_, restored_executed) = ask(&restored);

    for query in SAVED {
        assert_eq!(count(&live_executed, query), 0, "the live database re-executed {query}");
    }
    let main_only: Vec<_> =
        SAVED.iter().map(|query| (*query, count(&restored_executed, query))).collect();
    assert_eq!(
        main_only,
        [
            ("crate_local_def_map", 1),
            ("block_def_map", 0),
            ("inherent_impls_for_crate", 1),
            ("trait_impls_for_crate", 1),
        ],
        "{restored_executed:#?}"
    );
}

/// What a restored database loses is the cutoff for the first edit to a file. After it, the file
/// is read as it is in a database that was never saved, and the next edit costs the same.
#[test]
fn the_second_body_edit_after_a_restore_costs_what_it_costs_a_live_database() {
    let (mut live, mut restored, _) = live_and_restored();
    let first = with_a_body_edit(&text_of(&live, MAIN));
    let second = first.replace("1 + 1", "1 + 2");
    assert_ne!(first, second);

    edit(&mut live, MAIN, &first);
    edit(&mut restored, MAIN, &first);
    ask(&live);
    ask(&restored);

    edit(&mut live, MAIN, &second);
    edit(&mut restored, MAIN, &second);
    let (live_answer, live_executed) = ask(&live);
    let (restored_answer, restored_executed) = ask(&restored);

    assert_eq!(restored_answer, live_answer);
    assert_eq!(restored_executed, live_executed);
}

/// What executes after the first body edit, written down: a change in this list is a change in
/// how much a restored database has to do, and should be looked at and not just accepted.
#[test]
fn what_a_body_edit_executes_after_a_restore() {
    let text = with_a_body_edit(&text_of(&TestDB::with_files(FIXTURE), MAIN));
    let (_live, mut restored, _) = live_and_restored();
    edit(&mut restored, MAIN, &text);
    let (_, mut executed) = ask(&restored);
    executed.dedup();

    let expected: Expect = expect![[r#"
        [
            "AstId < ast :: Macro >::decl_macro_expander_",
            "AttrFlags::query_",
            "EditionedFileId::parse_",
            "HirFileId::ast_id_map_",
            "ImplSignature::of_",
            "ImplSignature::with_source_map_",
            "MacroCallId::macro_arg_",
            "MacroCallId::parse_macro_expansion_",
            "MacroId::definition_",
            "StructSignature::of_",
            "StructSignature::with_source_map_",
            "TraitSignature::of_",
            "TraitSignature::with_source_map_",
            "UnstableFeatures::query_",
            "crate_extern_prelude",
            "crate_lang_items",
            "crate_local_def_map",
            "expand_pure_macro_of",
            "file_item_tree_query",
            "impl_self_ty_with_diagnostics",
            "impl_trait_with_diagnostics",
            "inherent_impls_for_crate",
            "lang_items",
            "real_span_map",
            "trait_impls_for_crate",
        ]"#]];
    expected.assert_eq(&format!("{executed:#?}"));
}
