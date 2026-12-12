//! A database saved and restored the way a host does it: the raw database of an `AnalysisHost`,
//! what it keeps outside Salsa, and what `Analysis` says of it afterwards. Diagnostics are what is
//! asked, because making them lowers the bodies and infers the types of a crate, which is most of
//! what is saved.

use ide_db::{
    ChangeWithProcMacros, RootDatabase,
    base_db::{SourceDatabase, salsa},
};
use test_fixture::ChangeFixture;

use crate::{AnalysisHost, AssistResolveStrategy, DiagnosticsConfig, FileId};

const FIXTURE: &str = r#"
//- /main.rs crate:main deps:dep
use dep::Thing;
pub struct A;
impl Thing for A {}
pub fn mismatch() -> u32 { let x: u32 = "text"; x }
pub fn unknown_method() { A.missing(); }
pub fn fine() -> u32 { 1 }
//- /dep.rs crate:dep
pub trait Thing {}
"#;

fn host() -> (AnalysisHost, Vec<FileId>) {
    let mut host = AnalysisHost::default();
    let fixture = ChangeFixture::parse(FIXTURE);
    host.raw_database_mut().enable_proc_attr_macros();
    host.apply_change(fixture.change);
    (host, fixture.files.iter().map(|it| it.file_id()).collect())
}

/// What the host says of every file: its diagnostics.
fn answers(host: &AnalysisHost, files: &[FileId]) -> String {
    let analysis = host.analysis();
    let mut out = String::new();
    for &file in files {
        let diagnostics = analysis
            .full_diagnostics(&DiagnosticsConfig::test_sample(), AssistResolveStrategy::None, file)
            .expect("nothing cancels this");
        for it in diagnostics {
            out += &format!("{file:?} {:?} {:?} {}\n", it.code, it.range, it.message);
        }
    }
    out
}

struct Saved {
    salsa: Vec<u8>,
    files: Vec<u8>,
    crates: Vec<u8>,
}

fn save(host: &mut AnalysisHost) -> Saved {
    let db = host.raw_database_mut();
    Saved {
        files: rmp_serde::to_vec(&db.files().dump()).unwrap(),
        crates: rmp_serde::to_vec(&db.crates_map().dump()).unwrap(),
        salsa: rmp_serde::to_vec(&<dyn salsa::Database>::as_serialize(db)).unwrap(),
    }
}

fn restore(saved: &Saved) -> AnalysisHost {
    let mut db = RootDatabase::empty();
    // The types that are restored are built with the interner of the database that is attached: an
    // empty one, that nothing is asked of.
    let scratch = RootDatabase::empty();
    hir::attach_db(&scratch, || {
        <dyn salsa::Database>::deserialize(
            &mut db,
            &mut rmp_serde::Deserializer::new(saved.salsa.as_slice()),
        )
        .unwrap();
    });
    db.files().restore(rmp_serde::from_slice(&saved.files).unwrap());
    db.crates_map().restore(rmp_serde::from_slice(&saved.crates).unwrap());
    AnalysisHost::with_database(db)
}

fn edit(host: &mut AnalysisHost, file: FileId, find: &str, with: &str) {
    let db = host.raw_database();
    let text = db.file_text(file).text(db).replacen(find, with, 1);
    let mut change = ChangeWithProcMacros::default();
    change.change_file(file, Some(text));
    host.apply_change(change);
}

#[test]
fn a_restored_root_database_answers_as_the_one_it_was_saved_from() {
    let (mut live, files) = host();
    let answer = answers(&live, &files);
    assert!(answer.contains("E0308") && answer.contains("E0599"), "{answer}");

    let restored = restore(&save(&mut live));
    assert_eq!(answers(&restored, &files), answer);
}

#[test]
fn an_edit_after_a_restore_gives_the_answers_of_the_database_that_was_saved() {
    for (find, with) in [
        ("let x: u32 = \"text\";", "let x: u32 = 1;"),
        ("pub fn fine() -> u32 { 1 }", "pub fn fine() -> u32 { \"no\" }"),
        ("impl Thing for A {}", ""),
        ("pub struct A;", "pub struct A; pub struct B;"),
    ] {
        let (mut live, files) = host();
        let before = answers(&live, &files);
        let mut restored = restore(&save(&mut live));

        edit(&mut live, files[0], find, with);
        edit(&mut restored, files[0], find, with);
        let (mut cold, _) = host();
        edit(&mut cold, files[0], find, with);

        let live_answer = answers(&live, &files);
        assert_ne!(live_answer, before, "`{with}`: the edit changes nothing");
        assert_eq!(answers(&restored, &files), live_answer, "`{with}`: restored and live differ");
        assert_eq!(answers(&cold, &files), live_answer, "`{with}`: cold and live differ");
    }
}
