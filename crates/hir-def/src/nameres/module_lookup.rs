//! `ModulesMap::module_data`, the lookup of a module by an id with any lifetime, which code that
//! has something to do when there is none uses in place of taking the lifetime off itself.
//!
//! The ids are made by a query of their own, with no syntax read, so this runs under Miri.

use base_db::EditionedFileId;
use test_fixture::WithFixture;

use super::{ModuleData, ModuleOrigin, ModulesMap};
use crate::{id_lifetimes::made, test_db::TestDB, visibility::Visibility};

fn data(definition: EditionedFileId) -> ModuleData {
    ModuleData::new(ModuleOrigin::CrateRoot { definition }, Visibility::Public, None)
}

#[test]
fn a_module_that_is_in_the_map_is_found_and_one_that_is_not_is_not() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let krate = db.fetch_test_crate();
    let krate_data = krate.data(&db);
    let file = EditionedFileId::new(&db, krate_data.root_file_id, krate_data.edition);
    let ids = made(&db, krate);

    let mut map = ModulesMap::new();
    // Putting a module in the map takes the id with its lifetime off: that is how `DefMap` makes
    // it, and is not what is tested here.
    // SAFETY: the ids are of `db`, and the map is not kept past it.
    unsafe {
        map.inner.insert(ids.root.to_static(), data(file));
        map.inner.insert(ids.in_block.to_static(), data(file));
    }

    assert!(map.module_data(ids.root).is_some());
    assert!(map.module_data(ids.in_block).is_some());
    assert!(map.module_data(ids.child).is_none(), "a module that was not put in is not found");
    // What `Index` says it is, it is the same data.
    assert!(std::ptr::eq(map.module_data(ids.root).unwrap(), &map[ids.root]));
}

#[test]
fn a_module_is_found_by_the_id_that_a_query_gave_again() {
    let db = TestDB::with_files("//- /main.rs crate:main\n");
    let krate = db.fetch_test_crate();
    let krate_data = krate.data(&db);
    let file = EditionedFileId::new(&db, krate_data.root_file_id, krate_data.edition);

    let mut map = ModulesMap::new();
    // SAFETY: as above.
    unsafe { map.inner.insert(made(&db, krate).root.to_static(), data(file)) };

    // Not run again: it is the same id.
    assert!(map.module_data(made(&db, krate).root).is_some());
}
