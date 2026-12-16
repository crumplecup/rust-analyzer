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

/// A result of inference holds the types of its expressions as handles that are not counted: only the walk keeps
/// them. After a collection, types that churn through the table take the place of what was freed, so a type
/// that was freed while it was held reads back as another or as garbage.
#[test]
fn types_that_only_an_inference_result_holds_are_kept_by_the_walk() {
    use hir_ty::next_solver::{DbInterner, Ty};
    use rustc_type_ir::{UintTy, inherent::Ty as _};

    let bodies = 16;
    let mut db = TestDB::with_files(&fixture(bodies));
    let before = inferred(&db);
    assert_eq!(before.lines().count(), bodies);

    let report = collect(&mut db);
    assert!(report.collected, "this is the only database of its process (run under nextest)");
    // Each body has a closure of its own, and every closure is a type that a result holds.
    assert!(
        report.traced >= bodies,
        "the walk found {} of at least {} types that results hold",
        report.traced,
        bodies
    );

    // What was freed is reused by what is made now.
    crate::attach_db(&db, || {
        let interner = DbInterner::new_no_crate(&db);
        let byte = Ty::new_uint(interner, UintTy::U8);
        for n in 2..4000 {
            let _ = Ty::new_tup(interner, &vec![byte; n]);
        }
    });
    assert!(collect(&mut db).collected);

    assert_eq!(inferred(&db), before);
}

/// The declared types of consts and statics, which a memo holds as a handle that is not counted: only the walk
/// keeps them. Each is of a type of its own, so each is a value that only the walk can be keeping.
fn declared(db: &TestDB) -> String {
    use hir_def::ConstId;
    use hir_ty::db::HirDatabase;
    crate::attach_db(db, || {
        let mut out = String::new();
        for krate in all_crates(db).iter() {
            let def_map = crate_def_map(db, *krate);
            for (module_id, _) in def_map.modules() {
                let mut defs = Vec::new();
                super::visit_module(db, def_map, module_id, &mut |def| match def {
                    ModuleDefId::ConstId(it) => defs.push(Ok::<ConstId, _>(it)),
                    ModuleDefId::StaticId(it) => defs.push(Err(it)),
                    _ => {}
                });
                for def in defs {
                    match def {
                        Ok(it) => out += &format!("{it:?}: {:?}\n", db.type_for_const(it)),
                        Err(it) => out += &format!("{it:?}: {:?}\n", db.type_for_static(it)),
                    }
                }
            }
        }
        out
    })
}

/// A crate of consts and statics, each of an array type of its own length.
fn declarations_of(count: usize) -> String {
    let mut text = String::from("//- /main.rs crate:main\n");
    for n in 1..=count {
        text += &format!("pub const C{n}: [u8; {n}] = [0; {n}];\n");
        text += &format!("pub static S{n}: [u16; {n}] = [0; {n}];\n");
    }
    text
}

#[test]
fn a_type_that_only_a_memo_holds_is_kept_by_the_walk() {
    let count = 40;
    let mut db = TestDB::with_files(&declarations_of(count));
    let before = declared(&db);
    assert_eq!(before.lines().count(), 2 * count);

    let report = collect(&mut db);
    assert!(report.collected, "this is the only database of its process (run under nextest)");
    // Each array type is its own value, and its length is a value too: the walk says at least the types.
    assert!(
        report.traced >= 2 * count,
        "the walk found {} of at least {} types the memos hold",
        report.traced,
        2 * count
    );

    assert_eq!(declared(&db), before);
    // And again: what was kept is still kept.
    assert!(collect(&mut db).collected);
    assert_eq!(declared(&db), before);
}

/// What the walk costs as the database grows, and what marking and sweeping cost after it.
///
/// Run with `RUN_SLOW_TESTS=1` in release mode: `declarations` of consts and statics are the memos that
/// hold a handle each (the walk finds them), and `bodies` are memos of a `'static` type (the walk visits them
/// and finds almost nothing).
#[test]
#[allow(clippy::print_stderr)] // The measurement is the output.
fn benchmark_collection_cost() {
    if test_utils::skip_slow_tests() {
        return;
    }
    let per = |total: std::time::Duration, of: usize| total.as_nanos() as f64 / of.max(1) as f64;
    for declarations in [1_000, 4_000, 16_000] {
        let mut db = TestDB::with_files(&declarations_of(declarations));
        declared(&db);
        let report = collect(&mut db);
        eprintln!(
            "declarations {declarations:>6}: walk {:>9.2?} ({:>7.1} ns/memo), collect {:>9.2?}, traced {}, counted untraced {}",
            report.walk,
            per(report.walk, 2 * declarations),
            report.collect,
            report.traced,
            report.counted_untraced
        );
    }
    for bodies in [250, 1_000, 4_000] {
        let mut db = TestDB::with_files(&fixture(bodies));
        inferred(&db);
        let report = collect(&mut db);
        eprintln!(
            "bodies       {bodies:>6}: walk {:>9.2?} ({:>7.1} ns/memo), collect {:>9.2?}, traced {}, counted untraced {}",
            report.walk,
            per(report.walk, bodies),
            report.collect,
            report.traced,
            report.counted_untraced
        );
    }
}

/// The aliased types and impl self types, which a memo holds as a handle that is not counted.
fn aliased(db: &TestDB) -> String {
    use hir_ty::db::HirDatabase;
    crate::attach_db(db, || {
        let mut out = String::new();
        for krate in all_crates(db).iter() {
            let def_map = crate_def_map(db, *krate);
            for (module_id, scope) in def_map.modules() {
                let _ = scope;
                super::visit_module(db, def_map, module_id, &mut |def| {
                    if let ModuleDefId::TypeAliasId(it) = def {
                        out += &format!(
                            "{it:?}: {:?}\n",
                            db.type_for_type_alias_with_diagnostics(it).value
                        );
                    }
                });
                for imp in def_map[module_id].scope.impls() {
                    out += &format!("{imp:?}: {:?}\n", db.impl_self_ty_with_diagnostics(imp).value);
                }
            }
        }
        out
    })
}

#[test]
fn aliased_and_impl_types_that_only_a_memo_holds_are_kept_by_the_walk() {
    let count = 30;
    let mut text = String::from("//- /main.rs crate:main\npub struct S<const N: usize>;\n");
    for n in 1..=count {
        text += &format!("pub type A{n} = [u32; {n}];\n");
        text += &format!("impl S<{n}> {{}}\n");
    }
    let mut db = TestDB::with_files(&text);
    let before = aliased(&db);
    assert_eq!(before.lines().count(), 2 * count);

    let report = collect(&mut db);
    assert!(report.collected, "this is the only database of its process (run under nextest)");
    assert!(report.traced >= 2 * count, "the walk found {}", report.traced);
    assert_eq!(aliased(&db), before);
}

/// The signatures of functions and the traits that impls implement, which a memo holds as handles.
fn signed(db: &TestDB) -> String {
    use hir_ty::db::HirDatabase;
    crate::attach_db(db, || {
        let mut out = String::new();
        for krate in all_crates(db).iter() {
            let def_map = crate_def_map(db, *krate);
            for (module_id, _) in def_map.modules() {
                super::visit_module(db, def_map, module_id, &mut |def| {
                    if let ModuleDefId::FunctionId(it) = def {
                        out += &format!(
                            "{it:?}: {:?}\n",
                            db.callable_item_signature(hir_def::CallableDefId::FunctionId(it))
                                .skip_binder()
                        );
                    }
                });
                for imp in def_map[module_id].scope.impls() {
                    out += &format!("{imp:?}: {:?}\n", db.impl_trait_with_diagnostics(imp));
                }
            }
        }
        out
    })
}

#[test]
fn signatures_and_trait_refs_that_only_a_memo_holds_are_kept_by_the_walk() {
    let count = 30;
    let mut text =
        String::from("//- /main.rs crate:main\npub trait T<const N: usize> {}\npub struct S;\n");
    for n in 1..=count {
        text += &format!("pub fn f{n}(x: [u8; {n}]) -> [u16; {n}] {{ loop {{}} }}\n");
        text += &format!("impl T<{n}> for S {{}}\n");
    }
    let mut db = TestDB::with_files(&text);
    let before = signed(&db);
    assert_eq!(before.lines().count(), 2 * count);

    let report = collect(&mut db);
    assert!(report.collected, "this is the only database of its process (run under nextest)");
    assert!(report.traced >= 2 * count, "the walk found {}", report.traced);
    assert_eq!(signed(&db), before);
}
