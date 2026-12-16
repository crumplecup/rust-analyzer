//! A database saved and restored the way a host does it: the raw database of an `AnalysisHost`,
//! what it keeps outside Salsa, and what `Analysis` says of it afterwards. Diagnostics are what is
//! asked, because making them lowers the bodies and infers the types of a crate, which is most of
//! what is saved.

use ide_db::{
    ChangeWithProcMacros, RootDatabase,
    base_db::{
        SourceDatabase,
        salsa::{
            self,
            container::{SaveStats, SavedFile},
        },
    },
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

/// A database saved to a file of chunks, which is removed with it.
struct Saved {
    directory: std::path::PathBuf,
    file: SavedFile,
}

impl Drop for Saved {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.directory).ok();
    }
}

fn save(host: &mut AnalysisHost) -> Saved {
    save_after(host, None).0
}

/// Saves the database, given the file it was restored from if it was.
fn save_after(host: &mut AnalysisHost, last: Option<&Saved>) -> (Saved, SaveStats) {
    static NUMBER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let directory = std::env::temp_dir().join(format!(
        "ra-saved-{}-{}",
        std::process::id(),
        NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let db = host.raw_database_mut();
    let kept_outside = rmp_serde::to_vec(&(db.files().dump(), db.crates_map().dump())).unwrap();
    let path = directory.join("db.saved");
    let stats = salsa::container::save(db, &kept_outside, last.map(|it| &it.file), &path).unwrap();
    let file = SavedFile::open(&path).unwrap();
    (Saved { directory, file }, stats)
}

/// The database `saved` holds, with its files loaded again from `from`, which is where a host reads them from: a
/// file's text is saved as how long it is and a hash of it, and is held in memory again when the file is loaded.
fn restore(saved: &Saved, from: &AnalysisHost, files: &[FileId]) -> AnalysisHost {
    let mut db = RootDatabase::empty();
    // The types that are restored are built with the interner of the database that is attached: an
    // empty one, that nothing is asked of.
    let scratch = RootDatabase::empty();
    hir::attach_db(&scratch, || saved.file.restore(&mut db, &|_| true).unwrap());
    let (dump, crates) = rmp_serde::from_slice(&saved.file.host().unwrap()).unwrap();
    db.files().restore(dump);
    db.crates_map().restore(crates);
    for &file in files {
        let text = from.raw_database().file_text(file).text(from.raw_database());
        db.set_file_text(file, &text);
    }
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

    let restored = restore(&save(&mut live), &live, &files);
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
        let mut restored = restore(&save(&mut live), &live, &files);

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

#[test]
fn a_save_after_a_restore_copies_what_nothing_changed() {
    let (mut live, files) = host();
    let answer = answers(&live, &files);
    let first = save(&mut live);

    let mut restored = restore(&first, &live, &files);
    // Asked for, as a host asks, so that what was restored is verified.
    assert_eq!(answers(&restored, &files), answer);
    let (second, stats) = save_after(&mut restored, Some(&first));
    // Nothing changed, so every chunk is copied. (The bytes that are copied are compared with the bytes that are
    // written, not with the size of the file: the file of this fixture is small, and the index and the header that a
    // save writes are a share of it that a workspace does not have.)
    assert_eq!(stats.chunks_reused, stats.chunks, "{stats:?}");
    assert!(stats.bytes_reused > stats.bytes_written, "most of what is saved is copied: {stats:?}");
    assert_eq!(answers(&restore(&second, &restored, &files), &files), answer);
}

#[test]
fn a_save_after_an_edit_is_as_good_as_a_save_of_a_database_that_never_was_restored() {
    let (mut live, files) = host();
    let first = save(&mut live);
    let (find, with) = ("let x: u32 = \"text\";", "let x: u32 = 1;");

    let mut restored = restore(&first, &live, &files);
    edit(&mut restored, files[0], find, with);
    let after = answers(&restored, &files);
    let (second, stats) = save_after(&mut restored, Some(&first));
    assert!(stats.chunks_reused > 0, "what the edit left is copied: {stats:?}");

    edit(&mut live, files[0], find, with);
    assert_eq!(answers(&live, &files), after);
    assert_eq!(answers(&restore(&second, &restored, &files), &files), after);
}
