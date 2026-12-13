//! A database that was saved and restored does no work that the one it was saved from would not.
//!
//! Every test makes a database from a fixture, asks it for the definition map and the impl
//! indexes of every crate, saves it to bytes, and restores those into a new database, as the next
//! process would. What is then counted is the queries that execute: asking the restored database
//! what the first one was asked must execute nothing, and after an edit
//!
//! * the answers are those of a database that starts from nothing,
//! * no query executes more often than it does in that database, and
//! * the queries that are saved (the definition maps and the impl indexes) execute no more often
//!   than they do in a database that was never saved.
//!
//! The last is what saving the item tree, and a query of its own for what each macro and each impl
//! is indexed under, are for. What is saved is read by the queries that are saved, and what is not
//! saved is read through a saved query that answers as it did before, so that editing a file runs
//! the queries that read the file and not those that read them.

use std::collections::BTreeMap;

use base_db::{FileId, SourceDatabase, all_crates};
use expect_test::{Expect, expect};
use hir_def::{DefWithBodyId, ModuleDefId, expr_store::Body, nameres::crate_def_map};
use hir_expand::name::Name;
use test_fixture::WithFixture;
use triomphe::Arc;

use crate::{
    InferBodyId, InferenceResult,
    method_resolution::{InherentImpls, TraitImpls},
    next_solver::{SimplifiedType, SolverDefId},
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

/// What the database says about every crate: its definition map, written out; what the impl
/// indexes hold, by what the impls are for and what they are of, and how many they hold in all;
/// and, if asked, the definition map of every block in the body of every function. Reading these
/// is what makes the queries that are saved run. Finding the blocks needs the bodies, which are not
/// saved, so a restored database is asked for them only to compare its answers, and not to count
/// what it executes to give what it was saved with.
fn answers(db: &TestDB, with_blocks: bool) -> String {
    crate::attach_db(db, || {
        let mut out = String::new();
        let crates = all_crates(db);
        let (mut adts, mut traits) = (Vec::new(), Vec::new());
        for (c, &krate) in crates.iter().enumerate() {
            let def_map = crate_def_map(db, krate);
            out += &def_map.dump(db);
            for (m, (module_id, data)) in def_map.modules().enumerate() {
                for (name, per_ns) in data.scope.entries() {
                    match per_ns.take_types() {
                        Some(ModuleDefId::AdtId(adt)) => {
                            adts.push((format!("{c}:{m}:{}", name.as_str()), adt))
                        }
                        Some(ModuleDefId::TraitId(it)) => {
                            traits.push((format!("{c}:{m}:{}", name.as_str()), it))
                        }
                        _ => {}
                    }
                }
                let mut functions = Vec::new();
                if !with_blocks {
                    continue;
                }
                super::visit_module(db, def_map, module_id, &mut |def| {
                    if let ModuleDefId::FunctionId(function) = def {
                        functions.push(function);
                    }
                });
                for function in functions {
                    for (_, block_def_map) in Body::of(db, function.into()).blocks(db) {
                        out += &format!("block in {c}:{m}\n{}", block_def_map.dump(db));
                    }
                }
            }
        }
        for (c, &krate) in crates.iter().enumerate() {
            let inherent = InherentImpls::for_crate(db, krate);
            let of_traits = TraitImpls::for_crate(db, krate);
            out += &format!(
                "crate {c}: {} inherent, {} trait impls\n",
                inherent.impl_count(),
                of_traits.impl_count()
            );
            for (label, adt) in &adts {
                let self_ty = SimplifiedType::Adt(SolverDefId::AdtId(*adt));
                let n = inherent.for_self_ty(&self_ty).len();
                if n != 0 {
                    out += &format!("crate {c}: inherent impls of {label}: {n}\n");
                }
                for (trait_label, it) in &traits {
                    let (impls, derived) = of_traits.for_trait_and_self_ty(*it, &self_ty);
                    if !impls.is_empty() || !derived.is_empty() {
                        out += &format!(
                            "crate {c}: {trait_label} for {label}: {} + {} derived\n",
                            impls.len(),
                            derived.len()
                        );
                    }
                }
            }
            for (trait_label, it) in &traits {
                let n = of_traits.blanket_impls(*it).len();
                if n != 0 {
                    out += &format!("crate {c}: blanket impls of {trait_label}: {n}\n");
                }
            }
        }
        out
    })
}

/// The answers, and the queries that executed to give them, in a fixed order.
fn ask(db: &TestDB) -> (String, Vec<String>) {
    ask_with(db, true)
}

/// As [`ask`], for what is saved alone: this is what a restored database gives without work.
fn ask_saved(db: &TestDB) -> (String, Vec<String>) {
    ask_with(db, false)
}

fn ask_with(db: &TestDB, with_blocks: bool) -> (String, Vec<String>) {
    let mut answer = String::new();
    let (mut executed, _) = db.log_executed(|| answer = answers(db, with_blocks));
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
    let (answer, executed) = ask_saved(&live);
    assert!(!executed.is_empty(), "the first question should have had work to do");
    let restored = TestDB::restore(&live.save());
    (live, restored, answer)
}

/// What inference says about every function of every crate, written out, and the queries that
/// executed to say it.
fn inferred(db: &TestDB) -> (String, Vec<String>) {
    let mut answer = String::new();
    let (mut executed, _) = db.log_executed(|| {
        answer = crate::attach_db(db, || {
            let mut out = String::new();
            for krate in all_crates(db).iter() {
                let def_map = crate_def_map(db, *krate);
                for (module_id, _) in def_map.modules() {
                    let mut functions = Vec::new();
                    super::visit_module(db, def_map, module_id, &mut |def| {
                        if let ModuleDefId::FunctionId(function) = def {
                            functions.push(function);
                        }
                    });
                    for function in functions {
                        let result = InferenceResult::of(
                            db,
                            InferBodyId::from(DefWithBodyId::from(function)),
                        );
                        out += &format!("{function:?}: {result:?}\n");
                    }
                }
            }
            out
        });
    });
    executed.sort();
    (answer, executed)
}

/// The type that many bodies name is saved once, as a row of the table, and each body names the row: what a restored database
/// says of the bodies is what the live one did.
#[test]
fn a_type_that_many_bodies_share_is_saved_as_a_row_and_is_the_same_type_when_restored() {
    let mut fixture = String::from("//- /main.rs crate:main\npub struct P<A, B>(A, B);\n");
    for n in 0..20 {
        fixture += &format!(
            "pub fn f{n}() {{ let x = P(P(1u32, 2u32), P(P(1u32, 2u32), P(3u8, 4u8))); let _y = x; }}\n"
        );
    }
    let mut live = TestDB::with_files(&fixture);
    let (answer, _) = inferred(&live);
    assert!(answer.contains("P<"), "the bodies have the type to share: {answer}");

    // What the bodies name once is smaller than what they name each time.
    salsa::rows::set_writing(false);
    let without = live.save().salsa_bytes().len();
    salsa::rows::set_writing(true);
    let saved = live.save();
    let with = saved.salsa_bytes().len();
    assert!(
        with < without,
        "the bodies name the rows of the types they share: {with} bytes, {without} without"
    );

    let restored = TestDB::restore(&saved);
    let (again, executed) = inferred(&restored);
    assert_eq!(answer, again, "the types are the same types");
    assert_eq!(count(&executed, "InferenceResult < 'db >::for_body_"), 0, "{executed:?}");
}

/// A variant is saved as its number: a memo has dozens of them, and the name of one is many bytes where the number is one.
#[test]
fn a_variant_is_saved_as_a_number_and_not_as_its_name() {
    let fixture = "//- /main.rs crate:main\nstruct S;\nimpl S { fn m(&self) -> u32 { 1 } }\nfn f(s: S) -> u32 { let x = s.m(); let y = x; y }\n";
    let mut live = TestDB::with_files(fixture);
    let (answer, _) = inferred(&live);
    let saved = live.save();
    let bytes = saved.salsa_bytes();
    for name in ["Unannotated", "MethodCall", "SharedDerived", "BarePath", "NeverToAny"] {
        let found = bytes.windows(name.len()).any(|window| window == name.as_bytes());
        assert!(!found, "the name {name} is in what was saved");
    }
    let (restored_answer, _) = inferred(&TestDB::restore(&saved));
    assert_eq!(restored_answer, answer);
}

/// Inference is the work that is most of an analysis, and a restored database has to be able to
/// answer from what was saved, as it does for the definition maps. It is not saved yet.
#[test]
fn a_restored_database_executes_no_inference_for_what_it_was_asked() {
    let mut live = TestDB::with_files(FIXTURE);
    let (answer, executed) = inferred(&live);
    assert!(
        executed.iter().any(|it| it.contains("InferenceResult")),
        "the first question should have had inference to do: {executed:#?}"
    );
    let restored = TestDB::restore(&live.save());

    let (restored_answer, executed) = inferred(&restored);

    assert_eq!(restored_answer, answer);
    let inference: Vec<_> = executed.iter().filter(|it| it.contains("InferenceResult")).collect();
    assert!(inference.is_empty(), "a restored database inferred again: {inference:#?}");
}

#[test]
fn a_restored_database_executes_nothing_to_answer_what_it_was_asked() {
    let (_live, restored, answer) = live_and_restored();

    let (restored_answer, executed) = ask_saved(&restored);

    assert_eq!(restored_answer, answer);
    assert!(executed.is_empty(), "a restored database re-executed: {executed:#?}");
}

#[test]
fn a_restored_database_that_is_saved_again_still_executes_nothing() {
    let (_live, mut restored, answer) = live_and_restored();
    // Nothing is asked of it before it is saved: what it holds is what it was restored from.
    let mut twice = TestDB::restore(&restored.save());

    let (twice_answer, executed) = ask_saved(&twice);
    assert_eq!(twice_answer, answer);
    assert!(executed.is_empty(), "a database restored twice re-executed: {executed:#?}");

    // And one that was asked, and saved after that.
    let thrice = TestDB::restore(&twice.save());
    let (thrice_answer, executed) = ask_saved(&thrice);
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

    let (restored_answer, executed) = ask_saved(&restored);
    assert_eq!(restored_answer, answer);
    assert!(executed.is_empty(), "setting unchanged text re-executed: {executed:#?}");
}

/// The queries whose results are saved with the database.
const SAVED: &[&str] = &[
    "crate_local_def_map",
    "block_def_map",
    "inherent_impls_for_crate",
    "trait_impls_for_crate",
    // Expanding a macro: for a proc macro, a call to the server.
    "expand_pure_macro_of",
    "expand_proc_macro_of",
];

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

/// The saved queries execute no more often in `restored` than in `live`, which was never saved.
fn assert_saved_queries_no_dearer_than_live(live: &TestDB, restored: &TestDB, context: &str) {
    let (live_answer, live_executed) = ask(live);
    let (restored_answer, restored_executed) = ask(restored);
    assert_eq!(restored_answer, live_answer, "{context}: answers differ from the live database");
    let (live_counts, restored_counts) = (counts(&live_executed), counts(&restored_executed));
    for query in SAVED {
        let (live_n, restored_n) = (
            live_counts.get(query).copied().unwrap_or(0),
            restored_counts.get(query).copied().unwrap_or(0),
        );
        assert!(
            restored_n <= live_n,
            "{context}: {query} executed {restored_n} times, more than {live_n} in the live database\nrestored: {restored_executed:#?}\nlive: {live_executed:#?}"
        );
    }
}

/// Make an edit to a restored database and to the live one it was restored from, and check what
/// it costs: no more than a cold start, and no more of the saved queries than the live database.
fn assert_edit_costs_no_more_than_a_cold_start(file: u32, new_text: &str) -> Vec<String> {
    let (mut live, mut restored, _) = live_and_restored();
    edit(&mut live, file, new_text);
    edit(&mut restored, file, new_text);
    assert_saved_queries_no_dearer_than_live(&live, &restored, "after one edit");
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

/// The first edit to a file after a restore does not run the queries that read what is in the
/// file: the definition map, and the impl indexes of the crate. It runs what is made from the file
/// itself (its syntax, its item tree, its signatures), and the key of each impl in it, which is
/// what the indexes read.
#[test]
fn a_body_edit_after_a_restore_runs_no_saved_aggregate() {
    let (mut live, mut restored, _) = live_and_restored();
    let text = with_a_body_edit(&text_of(&live, MAIN));
    edit(&mut live, MAIN, &text);
    edit(&mut restored, MAIN, &text);

    let (_, live_executed) = ask(&live);
    let (_, restored_executed) = ask(&restored);

    for query in SAVED {
        assert_eq!(count(&live_executed, query), 0, "the live database re-executed {query}");
        assert_eq!(count(&restored_executed, query), 0, "the restored one re-executed {query}");
    }
    // The key of an impl reads the signatures of what it names, which are saved as their
    // fingerprints: an edit that leaves them as they were leaves the keys alone.
    assert_eq!(count(&restored_executed, "inherent_impl_key"), 0, "{restored_executed:#?}");
    assert_eq!(count(&restored_executed, "trait_impl_key"), 0, "{restored_executed:#?}");
}

/// A comment at the top of a file moves everything in it, which a body edit does not.
#[test]
fn a_comment_at_the_top_after_a_restore_runs_no_saved_aggregate() {
    let (mut live, mut restored, _) = live_and_restored();
    let text = format!("// a comment\n{}", text_of(&live, MAIN));
    edit(&mut live, MAIN, &text);
    edit(&mut restored, MAIN, &text);

    assert_saved_queries_no_dearer_than_live(&live, &restored, "a comment at the top");
    let (_, executed) = ask(&restored);
    for query in SAVED {
        assert_eq!(count(&executed, query), 0, "{query} was executed again: {executed:#?}");
    }
}

/// How many inherent impls of `main` are for the struct `name`, and how many impls of `Thing`.
fn impls_for(db: &TestDB, name: &str) -> (usize, usize) {
    crate::attach_db(db, || {
        let module = db.module_for_file(FileId::from_raw(MAIN));
        let krate = module.krate(db);
        let Some(ModuleDefId::AdtId(adt)) =
            module.def_map(db)[module].scope.get(&Name::new_root(name)).take_types()
        else {
            panic!("there is no struct {name}")
        };
        let dep = db.module_for_file(FileId::from_raw(DEP));
        let Some(ModuleDefId::TraitId(thing)) =
            dep.def_map(db)[dep].scope.get(&Name::new_root("Thing")).take_types()
        else {
            panic!("there is no trait Thing")
        };
        let self_ty = SimplifiedType::Adt(SolverDefId::AdtId(adt));
        let inherent = InherentImpls::for_crate(db, krate).for_self_ty(&self_ty).len();
        let traits =
            TraitImpls::for_crate(db, krate).for_trait_and_self_ty(thing, &self_ty).0.len();
        (inherent, traits)
    })
}

/// Not running the indexes is only right if what an impl is indexed under has not changed. When
/// it has, the restored database must follow it, and agree with one that starts from nothing.
#[test]
fn an_edit_that_changes_what_an_impl_is_for_changes_the_index_after_a_restore() {
    let (_live, mut restored, _) = live_and_restored();
    assert_eq!(impls_for(&restored, "Local"), (1, 1));
    assert_eq!(impls_for(&restored, "Made"), (0, 0));

    let text = text_of(&restored, MAIN)
        .replace("impl Thing for Local {}", "impl Thing for Made {}")
        .replace("impl Local {", "impl Made {");
    edit(&mut restored, MAIN, &text);

    assert_eq!(impls_for(&restored, "Local"), (0, 0));
    assert_eq!(impls_for(&restored, "Made"), (1, 1));
    let executed = assert_no_dearer_than_a_cold_start(&restored, &[(MAIN, &text)], "moved impls");
    assert_eq!(count(&executed, "crate_local_def_map"), 0, "{executed:#?}");
}

#[test]
fn an_added_impl_is_in_the_index_after_a_restore() {
    let (_live, mut restored, _) = live_and_restored();
    let text = format!(
        "{}\nimpl Local {{ pub fn another(&self) {{}} }}\nimpl Thing for Made {{}}\n",
        text_of(&restored, MAIN)
    );
    edit(&mut restored, MAIN, &text);

    assert_eq!(impls_for(&restored, "Local"), (2, 1));
    assert_eq!(impls_for(&restored, "Made"), (0, 1));
    assert_no_dearer_than_a_cold_start(&restored, &[(MAIN, &text)], "added impls");
}

/// A body edit in one file leaves the impls of another file in the crate alone. (An edit that adds
/// an item changes the definition map, which what is indexed is found through, and the keys are
/// made again for it, as they should be.)
#[test]
fn a_body_edit_to_a_module_leaves_the_impls_of_the_crate_root_alone_after_a_restore() {
    let (_live, mut restored, _) = live_and_restored();
    let text = text_of(&restored, INNER).replace("{ 2 }", "{ 2 + 2 }");
    assert!(text.contains("2 + 2"));
    edit(&mut restored, INNER, &text);

    let (_, executed) = ask(&restored);

    for query in SAVED {
        assert_eq!(count(&executed, query), 0, "{query} was executed again: {executed:#?}");
    }
    assert_eq!(count(&executed, "inherent_impl_key"), 0, "{executed:#?}");
    assert_eq!(count(&executed, "trait_impl_key"), 0, "{executed:#?}");
}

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
    let (_, mut executed) = ask_saved(&restored);
    executed.dedup();

    let expected: Expect = expect![[r#"
        [
            "AstId < ast :: Macro >::decl_macro_expander_",
            "AttrFlags::query_",
            "EditionedFileId::parse_",
            "HirFileId::ast_id_map_",
            "ImplSignature::signature_",
            "ImplSignature::with_source_map_",
            "MacroCallId::macro_arg_",
            "StructSignature::signature_",
            "StructSignature::with_source_map_",
            "file_item_tree_query",
            "impl_signature_fingerprint",
            "real_span_map",
            "struct_signature_fingerprint",
        ]"#]];
    expected.assert_eq(&format!("{executed:#?}"));
}

mod dimensions;
mod layout_profile;
mod servers;
mod shapes;
mod types;

/// A text that was dropped from memory, to be read from the disk when it is next asked for, is
/// saved as how long it is and a hash of it, as one in memory is: its hash was made before it was dropped.
#[test]
fn a_text_that_was_dropped_from_memory_is_saved_by_its_hash() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let on_disk = std::fs::read_to_string(&path).expect("the manifest of this crate");
    let mut live = TestDB::with_files(FIXTURE);
    edit(&mut live, MAIN, &on_disk);

    let contents = live.file_text(FileId::from_raw(MAIN)).contents(&live);
    assert!(contents.make_cold(path) > 0);
    assert!(!contents.is_resident());

    let saved = live.save();
    let unloaded = TestDB::restore_unloaded(&saved);
    let restored = unloaded.file_text(FileId::from_raw(MAIN)).contents(&unloaded);
    assert!(!restored.is_resident(), "what is restored is how long the text was and a hash of it");
    assert_eq!(restored.len(), on_disk.len());
    assert!(restored.matches(&on_disk));

    let restored = TestDB::restore(&saved);
    assert_eq!(text_of(&restored, MAIN), on_disk);
    assert_eq!(text_of(&live, MAIN), on_disk, "the database that was saved is whole after");
}

/// A file that is not the one that was saved when the files are loaded again is a change, and what read it is run again.
#[test]
fn a_file_that_changed_on_the_disk_after_it_was_saved_is_a_change_when_it_is_loaded() {
    let mut live = TestDB::with_files(FIXTURE);
    let saved = live.save();
    let before = text_of(&live, MAIN);
    let changed: Arc<str> = Arc::from(format!("{before}\n// an edit while the server was down\n"));
    let texts: Vec<_> = saved
        .texts()
        .iter()
        .map(|(file_id, text)| {
            let text =
                if file_id.index() == MAIN { Arc::clone(&changed) } else { Arc::clone(text) };
            (*file_id, text)
        })
        .collect();
    let restored = TestDB::restore_loading(&saved, &texts);
    assert_eq!(text_of(&restored, MAIN), &*changed);
}
