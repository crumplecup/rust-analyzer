//! What the declared type of a const or static costs to ask for: once it is made (`hit`), and made
//! (`cold`), which is the part that keeps the type.
//!
//! Run under callgrind. `hit`: `--toggle-collect=*hit_loop*` at two numbers of `RA_BENCH_ROUNDS`, and divide the
//! difference by the rounds and the declarations. `cold`: `--toggle-collect=*cold_loop*`, with `RA_COLD=1`: the
//! signatures are read first, so what is counted is lowering the type and keeping it.

use base_db::all_crates;
use hir_def::{ConstId, ModuleDefId, nameres::crate_def_map};
use hir_ty::db::HirDatabase;
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::test_db::TestDB;

const DECLARATIONS: usize = 128;

fn consts(db: &TestDB) -> Vec<ConstId> {
    let mut found = Vec::new();
    for krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, *krate);
        for (module_id, _) in def_map.modules() {
            super::visit_module(db, def_map, module_id, &mut |def| {
                if let ModuleDefId::ConstId(it) = def {
                    found.push(it);
                }
            });
        }
    }
    found
}

#[inline(never)]
fn hit_loop(db: &TestDB, consts: &[ConstId], rounds: usize) -> usize {
    let mut reached = 0;
    for _ in 0..rounds {
        for &def in consts {
            std::hint::black_box(db.type_for_const(std::hint::black_box(def)));
            reached += 1;
        }
    }
    reached
}

#[inline(never)]
fn cold_loop(db: &TestDB, consts: &[ConstId]) -> usize {
    for &def in consts {
        std::hint::black_box(db.type_for_const(std::hint::black_box(def)));
    }
    consts.len()
}

#[test]
fn benchmark_declared_type() {
    if skip_slow_tests() {
        return;
    }
    let mut text = String::from("//- /main.rs crate:main\n");
    for n in 1..=DECLARATIONS {
        text += &format!("pub const C{n}: [u8; {n}] = [0; {n}];\n");
    }
    let db = TestDB::with_files(&text);
    let consts = consts(&db);
    assert_eq!(consts.len(), DECLARATIONS);
    crate::attach_db(&db, || {
        if std::env::var("RA_COLD").is_ok() {
            // The signatures are read first, so that the type is what is made.
            for &def in &consts {
                std::hint::black_box(hir_def::signatures::ConstSignature::of(&db, def));
            }
            assert_eq!(cold_loop(&db, &consts), DECLARATIONS);
        } else {
            let rounds: usize =
                std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(10);
            // Made once, so that every fetch that is counted is of a memo.
            cold_loop(&db, &consts);
            assert_eq!(hit_loop(&db, &consts, rounds), rounds * DECLARATIONS);
        }
    });
}
