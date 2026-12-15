//! What a walk of the database says is held, against what is held by a count.
//!
//! Interned values are kept alive by a count (a stored type holds one) and by being found by a walk of
//! what the database keeps (a stored type says where it is). A value that is counted and not found is
//! held outside the database's data. If the walk finds everything that the database holds, that number
//! does not grow with the work the database has done: it is what globals and the caller hold.

use base_db::all_crates;
use hir_def::{DefWithBodyId, ModuleDefId, nameres::crate_def_map};
use test_fixture::WithFixture;

use crate::{InferBodyId, InferenceResult, next_solver::GcReport, test_db::TestDB};

/// A crate of `bodies` functions that each make types of their own.
fn fixture(bodies: usize) -> String {
    let mut text = String::from("//- /main.rs crate:main\npub struct P<A, B>(A, B);\n");
    for n in 0..bodies {
        text += &format!(
            "pub fn f{n}() -> u32 {{ let x = P(P({n}u32, 2u8), [{n}i64; 3]); let c = |a: u32| a + {n}; c(x.0.0) }}\n"
        );
    }
    text
}

fn collect(db: &mut TestDB) -> GcReport {
    let mut exclusive = salsa::Database::exclusive(db);
    crate::next_solver::collect_ty_garbage(&mut exclusive)
}

/// What inference says of every body, written out.
fn inferred(db: &TestDB) -> String {
    crate::attach_db(db, || {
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
                    let result =
                        InferenceResult::of(db, InferBodyId::from(DefWithBodyId::from(function)));
                    out += &format!("{function:?}: {result:?}\n");
                }
            }
        }
        out
    })
}

/// The collection runs with the walk, frees what nothing holds, and what the database kept is read back the
/// same: no value that a memo holds was freed.
#[test]
fn a_collection_with_the_walk_leaves_every_body_as_it_was() {
    let mut db = TestDB::with_files(&fixture(16));
    let before = inferred(&db);
    assert_eq!(before.lines().count(), 16);

    let report = collect(&mut db);
    assert!(report.collected, "this is the only database of its process (run under nextest)");

    assert_eq!(inferred(&db), before);
}
