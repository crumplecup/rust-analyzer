//! What a database does about the proc macro server: it is not there yet when a restored database
//! is asked something, it dies and is started again, it is built again, or the macro panics.
//!
//! A server is a process that a loader starts, so it is not saved with the database. What is saved
//! is what it expanded, and which server it was (its identity: the dylib, and which macro). A
//! failure of the server is not something to keep: it says nothing of what the macro does.

use test_fixture::ScriptedServer;

use super::{ask_saved, count};
use crate::test_db::TestDB;
use base_db::{FileId, SourceDatabase};

const FIXTURE: &str = r##"
//- proc_macros: scripted
//- minicore: derive
//- /main.rs crate:main
use proc_macros::Scripted;
#[derive(Scripted)]
pub struct A;
#[derive(Scripted)]
pub struct B;
pub fn unrelated() -> u32 { 1 }
"##;

/// The same, with the input of the derive on `A` changed.
const EDITED: &str = r##"
//- proc_macros: scripted
//- minicore: derive
//- /main.rs crate:main
use proc_macros::Scripted;
#[derive(Scripted)]
pub struct A { pub x: u32 }
#[derive(Scripted)]
pub struct B;
pub fn unrelated() -> u32 { 1 }
"##;

/// A loader's work: the files, the crate graph and the proc macros of the server, set.
fn load(db: &mut TestDB, server: &std::sync::Arc<ScriptedServer>, fixture: &str) -> FileId {
    let fixture = server.load(fixture);
    let main = fixture.files[0].file_id();
    fixture.change.apply(db);
    main
}

fn built(server: &std::sync::Arc<ScriptedServer>, fixture: &str) -> TestDB {
    let mut db = TestDB::default();
    load(&mut db, server, fixture);
    db
}

fn main_file(db: &TestDB) -> FileId {
    base_db::all_crates(db)
        .iter()
        .map(|krate| krate.data(db).root_file_id)
        .find(|&file| db.file_text(file).text(db).contains("fn unrelated"))
        .expect("the crate with the derives")
}

/// A database as it is after the process that made it was ended and another one began, before the
/// loader has started the server.
fn after_a_restart(db: &mut TestDB) -> TestDB {
    TestDB::restore(&db.save())
}

fn made_by(answer: &str, name: &str) -> bool {
    answer.contains(&format!("{name} : type value"))
}

#[test]
fn a_restored_database_does_not_call_the_server() {
    let server = ScriptedServer::new("1");
    let mut live = built(&server, FIXTURE);
    let (answer, _) = ask_saved(&live);
    assert!(made_by(&answer, "ABy1") && made_by(&answer, "BBy1"), "{answer}");
    assert_eq!(server.calls(), 2);

    let mut restored = after_a_restart(&mut live);
    let new_server = ScriptedServer::new("1");
    load(&mut restored, &new_server, FIXTURE);
    let (restored_answer, executed) = ask_saved(&restored);
    assert_eq!(restored_answer, answer);
    assert_eq!(new_server.calls(), 0, "executed: {executed:#?}");
}

#[test]
fn a_failure_of_the_server_before_it_is_attached_is_not_kept() {
    let server = ScriptedServer::new("1");
    let mut live = built(&server, FIXTURE);
    ask_saved(&live);

    // The saved database is asked something it did not expand, before the server is started.
    let mut restored = after_a_restart(&mut live);
    let main = main_file(&restored);
    let loader_server = ScriptedServer::new("1");
    // The loader sets the files first, as it does, and the macros when the server is up.
    let text = restored
        .file_text(main)
        .text(&restored)
        .replace("pub struct A;", "pub struct A { pub x: u32 }");
    restored.set_file_text(main, &text);
    let (before, _) = ask_saved(&restored);
    assert!(!made_by(&before, "ABy1"), "the server was not there: {before}");

    load(&mut restored, &loader_server, EDITED);
    let (after, executed) = ask_saved(&restored);
    assert!(made_by(&after, "ABy1"), "the failure was kept: {after}\n{executed:#?}");
    assert_eq!(loader_server.calls(), 1, "only the derive that was edited is expanded");
}

#[test]
fn a_server_that_dies_and_is_started_again_does_not_leave_its_failures() {
    let server = ScriptedServer::new("1");
    let mut live = built(&server, FIXTURE);
    ask_saved(&live);
    let mut restored = after_a_restart(&mut live);
    let server = ScriptedServer::new("1");
    load(&mut restored, &server, FIXTURE);
    ask_saved(&restored);
    assert_eq!(server.calls(), 0);

    server.go_down();
    load(&mut restored, &server, EDITED);
    let (down, _) = ask_saved(&restored);
    assert!(!made_by(&down, "ABy1"), "{down}");

    // The loader starts the server again and sets what it set before.
    let again = ScriptedServer::new("1");
    load(&mut restored, &again, EDITED);
    let (up, executed) = ask_saved(&restored);
    assert!(made_by(&up, "ABy1") && made_by(&up, "BBy1"), "{up}\n{executed:#?}");
    assert_eq!(again.calls(), 1, "only the derive whose expansion failed is expanded again");
    assert_eq!(count(&executed, "expand_proc_macro_of"), 1);
}

/// A server that is started again runs the same dylib, so what the one before it expanded is
/// what it would expand: that is kept, and the next expansion is the new server's.
#[test]
fn a_server_that_is_started_again_keeps_what_the_one_before_it_expanded() {
    let server = ScriptedServer::new("1");
    let mut db = built(&server, FIXTURE);
    ask_saved(&db);
    assert_eq!(server.calls(), 2);
    server.go_down();

    let again = ScriptedServer::new("1");
    load(&mut db, &again, FIXTURE);
    let (answer, executed) = ask_saved(&db);
    assert!(made_by(&answer, "ABy1") && made_by(&answer, "BBy1"), "{answer}");
    assert_eq!(again.calls(), 0, "nothing was expanded again: {executed:#?}");
    assert_eq!(count(&executed, "expand_proc_macro_of"), 0, "{executed:#?}");

    // What is expanded now is expanded by the server that is running, and only what changed.
    load(&mut db, &again, EDITED);
    let (after, _) = ask_saved(&db);
    assert!(made_by(&after, "ABy1") && made_by(&after, "BBy1"), "{after}");
    assert_eq!(again.calls(), 1);
    assert_eq!(server.calls(), 2, "the server that died was asked again");
}

#[test]
fn a_server_that_dies_in_a_database_that_was_not_restored_does_not_leave_its_failures() {
    let server = ScriptedServer::new("1");
    let mut db = built(&server, FIXTURE);
    ask_saved(&db);
    server.go_down();
    load(&mut db, &server, EDITED);
    let (down, _) = ask_saved(&db);
    assert!(!made_by(&down, "ABy1"), "{down}");

    let again = ScriptedServer::new("1");
    load(&mut db, &again, EDITED);
    let (up, executed) = ask_saved(&db);
    assert!(made_by(&up, "ABy1") && made_by(&up, "BBy1"), "{up}");
    assert_eq!(again.calls(), 1, "only the derive whose expansion failed is expanded again");
    assert_eq!(count(&executed, "expand_proc_macro_of"), 1, "{executed:#?}");
}

#[test]
fn a_server_that_is_built_again_expands_what_it_expanded_before() {
    let server = ScriptedServer::new("1");
    let mut live = built(&server, FIXTURE);
    ask_saved(&live);
    let mut restored = after_a_restart(&mut live);

    let rebuilt = ScriptedServer::new("2");
    load(&mut restored, &rebuilt, FIXTURE);
    let (answer, _) = ask_saved(&restored);
    assert!(made_by(&answer, "ABy2") && made_by(&answer, "BBy2"), "{answer}");
    assert!(!made_by(&answer, "ABy1"), "what the old dylib made was kept: {answer}");
    assert_eq!(rebuilt.calls(), 2);
}

#[test]
fn a_macro_that_panics_is_not_asked_again_by_a_restored_database() {
    let server = ScriptedServer::new("1");
    server.make_the_macro_panic(true);
    let mut live = built(&server, FIXTURE);
    let (answer, _) = ask_saved(&live);
    assert!(!made_by(&answer, "ABy1"), "{answer}");
    assert_eq!(server.calls(), 2);

    let mut restored = after_a_restart(&mut live);
    let new_server = ScriptedServer::new("1");
    new_server.make_the_macro_panic(true);
    load(&mut restored, &new_server, FIXTURE);
    ask_saved(&restored);
    assert_eq!(new_server.calls(), 0, "a panic is what the macro does with this input");
}

#[test]
fn a_failure_that_was_saved_is_not_kept_when_a_server_is_attached() {
    let server = ScriptedServer::new("1");
    server.go_down();
    let mut live = built(&server, FIXTURE);
    let (answer, _) = ask_saved(&live);
    assert!(!made_by(&answer, "ABy1"), "{answer}");

    let mut restored = after_a_restart(&mut live);
    let new_server = ScriptedServer::new("1");
    load(&mut restored, &new_server, FIXTURE);
    let (answer, _) = ask_saved(&restored);
    assert!(made_by(&answer, "ABy1") && made_by(&answer, "BBy1"), "{answer}");
    assert_eq!(new_server.calls(), 2);

    // And now that they went well they are kept.
    let mut again = after_a_restart(&mut restored);
    let third = ScriptedServer::new("1");
    load(&mut again, &third, FIXTURE);
    let (answer, _) = ask_saved(&again);
    assert!(made_by(&answer, "ABy1") && made_by(&answer, "BBy1"), "{answer}");
    assert_eq!(third.calls(), 0);
}
