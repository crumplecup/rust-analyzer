//! What a MIR body costs to ask for: once made (`cold`), and read back (`hit`).
//!
//! The body of every function is lowered, and monomorphized with no arguments, and what the callers read of
//! it is read: its blocks and statements. Inference is done first, so that what is counted is lowering and
//! keeping. Run under callgrind as `infer_cost` is: `--toggle-collect=*hit_loop*` at two numbers of
//! `RA_BENCH_ROUNDS`, or `*cold_loop*` with `RA_COLD=1`.

use base_db::all_crates;
use hir_def::{
    DefWithBodyId, FunctionId, ModuleDefId, nameres::crate_def_map, signatures::FunctionSignature,
};
use hir_ty::{
    InferBodyId, InferenceResult, ParamEnvAndCrate, mir::MirBody, next_solver::GenericArgs,
};
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::{db::HirDatabase, test_db::TestDB};

const BODIES: usize = 64;

fn functions(db: &TestDB) -> Vec<FunctionId> {
    let mut found = Vec::new();
    for krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, *krate);
        for (module_id, _) in def_map.modules() {
            super::visit_module(db, def_map, module_id, &mut |def| {
                if let ModuleDefId::FunctionId(it) = def {
                    let name = FunctionSignature::of(db, it).name.as_str().to_owned();
                    // What the fixture says, and not what the minicore says.
                    if name == "get"
                        || name.strip_prefix('f').is_some_and(|n| n.parse::<u32>().is_ok())
                    {
                        found.push(it);
                    }
                }
            });
        }
    }
    found
}

/// Reads what a body says, as its callers do: the number of statements.
#[inline(never)]
fn read(body: &MirBody<'_>) -> usize {
    let mut read = 0;
    for (_, block) in body.basic_blocks.iter() {
        std::hint::black_box(&block.terminator);
        read += block.statements.len() + 1;
    }
    read
}

#[inline(never)]
fn touch(db: &TestDB, functions: &[FunctionId]) -> usize {
    functions
        .iter()
        .map(|&function| {
            let function = std::hint::black_box(function);
            let lowered = db.mir_body(function.into()).as_ref().map_or(0, |body| read(body));
            let krate = hir_def::HasModule::krate(&function, db);
            let monomorphized = db
                .monomorphized_mir_body(
                    function.into(),
                    GenericArgs::empty(),
                    ParamEnvAndCrate { param_env: db.trait_environment(function.into()), krate },
                )
                .as_ref()
                .map_or(0, |body| read(body));
            lowered + monomorphized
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
fn benchmark_mir_bodies() {
    if skip_slow_tests() {
        return;
    }
    let mut text = String::from(
        "//- minicore: sized, copy, add, option, fn, coerce_unsized, slice, index, unsize\n//- /main.rs crate:main\npub struct W<T>(T);\nimpl<T: Copy> W<T> { pub fn get(&self) -> T { self.0 } }\n",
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
        for &function in &functions {
            InferenceResult::of(&db, InferBodyId::from(DefWithBodyId::from(function)));
        }
        if std::env::var("RA_COLD").is_ok() {
            let read = cold_loop(&db, &functions);
            assert!(read > BODIES * 10, "read {read} statements");
        } else {
            let rounds: usize =
                std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(10);
            cold_loop(&db, &functions);
            assert!(hit_loop(&db, &functions, rounds) > rounds * BODIES * 10);
        }
    });
}
