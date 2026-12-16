//! What a result of inference costs to ask for: once made (`cold`), and read back (`hit`).
//!
//! A body is inferred and its result is read the way the callers of it read it: the type of every expression,
//! pattern and binding, and the adjustments of every expression. Only calls that every version of the crate
//! has are made, so that this file measures the version it is built with.
//!
//! Run under callgrind. `hit`: `--toggle-collect=*hit_loop*` at two numbers of `RA_BENCH_ROUNDS`, and divide the
//! difference by the rounds and the bodies. `cold`: `--toggle-collect=*cold_loop*` with `RA_COLD=1`.

use base_db::all_crates;
use hir_def::{DefWithBodyId, FunctionId, ModuleDefId, nameres::crate_def_map};
use hir_ty::{InferBodyId, InferenceResult};
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::test_db::TestDB;

const BODIES: usize = 64;

fn functions(db: &TestDB) -> Vec<FunctionId> {
    let mut found = Vec::new();
    for krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, *krate);
        for (module_id, _) in def_map.modules() {
            super::visit_module(db, def_map, module_id, &mut |def| {
                if let ModuleDefId::FunctionId(it) = def {
                    found.push(it);
                }
            });
        }
    }
    found
}

/// Reads what a result says, as its callers do: the number of types read.
#[inline(never)]
fn read(result: &InferenceResult<'_>) -> usize {
    use std::hint::black_box;
    let mut read = 0;
    for (_, ty) in result.expression_types() {
        black_box(ty);
        read += 1;
    }
    for (_, ty) in result.pattern_types() {
        black_box(ty);
        read += 1;
    }
    for (_, ty) in result.binding_types() {
        black_box(ty);
        read += 1;
    }
    for (_, adjustments) in result.expr_adjustments.iter() {
        black_box(adjustments);
        read += adjustments.len();
    }
    read
}

#[inline(never)]
fn touch(db: &TestDB, functions: &[FunctionId]) -> usize {
    functions
        .iter()
        .map(|&function| {
            let result = InferenceResult::of(
                db,
                InferBodyId::from(DefWithBodyId::from(std::hint::black_box(function))),
            );
            read(result)
        })
        .sum()
}

#[inline(never)]
fn hit_loop(db: &TestDB, functions: &[FunctionId], rounds: usize) -> usize {
    (0..rounds).map(|_| touch(db, functions)).sum()
}

#[inline(never)]
fn cold_loop(db: &TestDB, functions: &[FunctionId]) -> usize {
    touch(db, functions)
}

#[test]
fn benchmark_inference_results() {
    if skip_slow_tests() {
        return;
    }
    let mut text = String::from(
        "//- /main.rs crate:main\npub struct W<T>(T);\nimpl<T: Copy> W<T> { pub fn get(&self) -> T { self.0 } }\n",
    );
    for n in 1..=BODIES {
        text += &format!(
            "pub fn f{n}(w: &W<u32>, v: &[u8]) -> u32 {{\n\
             let a = [{n}u8; 3];\n let r = &a;\n let s: &[u8] = r;\n\
             let c = |x: u32| x + w.get();\n\
             let t = (s.len() as u32, c({n}));\n\
             let o = Some(t.0);\n\
             match o {{ Some(k) => k + t.1 + v.len() as u32, None => 0 }}\n}}\n"
        );
    }
    let db = TestDB::with_files(&text);
    let functions = functions(&db);
    assert_eq!(functions.len(), BODIES + 1);
    crate::attach_db(&db, || {
        if std::env::var("RA_COLD").is_ok() {
            // What inference reads is made first, so that what is counted is inferring and keeping.
            let read = cold_loop(&db, &functions);
            assert!(read > BODIES * 20, "read {read} types");
        } else {
            let rounds: usize =
                std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(10);
            cold_loop(&db, &functions);
            assert!(hit_loop(&db, &functions, rounds) > rounds * BODIES * 20);
        }
    });
}
