//! The ids of modules and blocks that have their lifetime taken off and put back
//! (`to_static`, `to_db`).
//!
//! These are `unsafe` and mean to be a change of a lifetime and nothing else. What is tested here
//! makes the ids in a query of its own, with no syntax read, and so can be run under Miri, which
//! cannot run what parses a file (rowan, which does that, is not clean under it): they are made,
//! stripped, put back, used as the keys of a map, hashed and printed.

use base_db::{Crate, EditionedFileId, SourceDatabase};
use hir_expand::{
    HirFileId, InFile,
    name::Name,
    stable::{StableCx, StableHash},
};
use rustc_hash::FxHashMap;
use span::FileAstId;
use syntax::ast;
use test_fixture::WithFixture;

use crate::{BlockIdLt, LoweringMode, ModuleId, ModuleIdLt, test_db::TestDB};

#[derive(Debug, Clone, Copy, PartialEq, Eq, salsa::SalsaValue)]
pub(crate) struct Made<'db> {
    pub(crate) root: ModuleIdLt<'db>,
    pub(crate) block: BlockIdLt<'db>,
    pub(crate) in_block: ModuleIdLt<'db>,
    pub(crate) child: ModuleIdLt<'db>,
}

/// An id of a block expression with nothing behind it: nothing here reads the file.
fn block_ast_id() -> FileAstId<ast::BlockExpr> {
    // A `FileAstId` is its number and nothing else; only the parser makes them otherwise.
    let bytes = rmp_serde::to_vec(&(1u32, ())).unwrap();
    rmp_serde::from_slice(&bytes).unwrap()
}

#[salsa::tracked]
pub(crate) fn made<'db>(db: &'db dyn SourceDatabase, krate: Crate) -> Made<'db> {
    let token = LoweringMode::Analysis.allow_tracked_structs().unwrap();
    let data = krate.data(db);
    let file = HirFileId::from(EditionedFileId::new(db, data.root_file_id, data.edition));
    let root = ModuleIdLt::new(db, krate, None, None, Name::new_root("root"));
    let block = BlockIdLt::new(db, InFile::new(file, block_ast_id()), root, token);
    let in_block = ModuleIdLt::new(db, krate, Some(block), None, Name::new_root("in_block"));
    let child = ModuleIdLt::new(db, krate, None, Some(root), Name::new_root("child"));
    Made { root, block, in_block, child }
}

fn hash_of(db: &TestDB, module: ModuleIdLt<'_>) -> u64 {
    let mut cx = StableCx::new(db);
    module.stable_hash(&mut cx);
    cx.finish().hash
}

#[test]
fn an_id_that_has_its_lifetime_taken_off_is_the_same_id_when_it_is_put_back() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let made = made(&db, db.fetch_test_crate());

    for module in [made.root, made.in_block, made.child] {
        // SAFETY: from `db`, and used here and not kept past it.
        let stripped = unsafe { module.to_static() };
        let back = unsafe { stripped.to_db(&db) };
        assert_eq!(back, module);
        assert_eq!(back.krate(&db), module.krate(&db));
        assert_eq!(back.block(&db), module.block(&db));
        assert_eq!(
            back.name(&db).map(|it| it.as_str().to_owned()),
            module.name(&db).map(|it| it.as_str().to_owned())
        );
    }
    let stripped_block = unsafe { made.block.to_static() };
    assert_eq!(unsafe { stripped_block.to_db(&db) }, made.block);
    assert_eq!(unsafe { stripped_block.to_db(&db) }.module(&db), made.root);
}

/// How `DefMap` holds its modules: by the id with the lifetime off, found by one that is made again
/// from the same database.
#[test]
fn ids_with_the_lifetime_off_are_found_by_those_that_are_made_again() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let made = made(&db, db.fetch_test_crate());

    let mut by_id: FxHashMap<ModuleId, &str> = FxHashMap::default();
    unsafe {
        by_id.insert(made.root.to_static(), "root");
        by_id.insert(made.in_block.to_static(), "in_block");
        by_id.insert(made.child.to_static(), "child");
    }
    // The query is not run again: what it made is what is given back.
    let again = self::made(&db, db.fetch_test_crate());
    assert_eq!(unsafe { by_id[&again.root.to_static()] }, "root");
    assert_eq!(unsafe { by_id[&again.in_block.to_static()] }, "in_block");
    assert_eq!(unsafe { by_id[&again.child.to_static()] }, "child");
    assert_eq!(by_id.len(), 3);
}

#[test]
fn a_module_is_hashed_by_what_it_is_in_the_same_way_each_time() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let made = made(&db, db.fetch_test_crate());
    // Hashed as they are: no lifetime is taken off to do it.
    let (root, in_block, child) = (made.root, made.in_block, made.child);

    assert_eq!(hash_of(&db, root), hash_of(&db, root));
    assert_eq!(hash_of(&db, in_block), hash_of(&db, in_block));
    let hashes = [hash_of(&db, root), hash_of(&db, in_block), hash_of(&db, child)];
    assert!(
        hashes[0] != hashes[1] && hashes[1] != hashes[2] && hashes[0] != hashes[2],
        "a module in a block, and one below another, are not the root: {hashes:x?}"
    );
}

#[test]
fn what_is_printed_of_a_module_and_a_block_is_the_id() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let made = made(&db, db.fetch_test_crate());
    salsa::attach(&db, || {
        assert!(format!("{:?}", made.block).starts_with("BlockId("), "{:?}", made.block);
        assert!(!format!("{:?}", made.in_block).is_empty());
    });
}
