//! What the signature queries cost to ask for: once made (`hit`), and made (`cold`).
//!
//! The queries are those whose memos hold handles that the walk of the database keeps: the fields of a struct,
//! the self type and the trait of an impl, the signature of a function, the aliased type, the defaults and the
//! predicates of a generic def. Only calls that every version of the crate has are made, so that this file
//! measures the version it is built with.
//!
//! Run under callgrind. `hit`: `--toggle-collect=*hit_loop*` at two numbers of `RA_BENCH_ROUNDS`, and divide the
//! difference by the rounds and the defs. `cold`: `--toggle-collect=*cold_loop*` with `RA_COLD=1`.

use base_db::all_crates;
use hir_def::{
    AdtId, CallableDefId, FunctionId, GenericDefId, ImplId, ModuleDefId, TypeAliasId, VariantId,
    nameres::crate_def_map,
};
use hir_ty::{GenericPredicates, db::HirDatabase};
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::test_db::TestDB;

const GROUPS: usize = 64;

struct Defs {
    structs: Vec<VariantId>,
    generics: Vec<GenericDefId>,
    impls: Vec<ImplId>,
    functions: Vec<FunctionId>,
    aliases: Vec<TypeAliasId>,
}

fn defs(db: &TestDB) -> Defs {
    let mut found = Defs {
        structs: Vec::new(),
        generics: Vec::new(),
        impls: Vec::new(),
        functions: Vec::new(),
        aliases: Vec::new(),
    };
    for krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, *krate);
        for (module_id, _) in def_map.modules() {
            super::visit_module(db, def_map, module_id, &mut |def| match def {
                ModuleDefId::AdtId(AdtId::StructId(it)) => {
                    found.structs.push(VariantId::StructId(it));
                    found.generics.push(GenericDefId::AdtId(AdtId::StructId(it)));
                }
                ModuleDefId::FunctionId(it) => {
                    found.functions.push(it);
                    found.generics.push(GenericDefId::FunctionId(it));
                }
                ModuleDefId::TypeAliasId(it) => found.aliases.push(it),
                _ => {}
            });
            found.impls.extend(def_map[module_id].scope.impls());
        }
    }
    found.generics.extend(found.impls.iter().map(|&it| GenericDefId::ImplId(it)));
    found
}

/// How many queries `touch` makes: the number to divide by (896 of this fixture).
fn queries(defs: &Defs) -> usize {
    defs.structs.len()
        + defs.generics.len() * 3
        + defs.impls.len() * 2
        + defs.functions.len()
        + defs.aliases.len()
}

#[inline(never)]
fn touch(db: &TestDB, defs: &Defs) -> usize {
    use std::hint::black_box;
    for &it in &defs.structs {
        black_box(db.field_types(black_box(it)));
    }
    for &it in &defs.generics {
        black_box(db.generic_defaults(black_box(it)));
        black_box(GenericPredicates::query(db, black_box(it)));
        black_box(db.trait_environment(black_box(it)));
    }
    for &it in &defs.impls {
        black_box(db.impl_self_ty(black_box(it)));
        black_box(db.impl_trait(black_box(it)));
    }
    for &it in &defs.functions {
        black_box(db.callable_item_signature(black_box(CallableDefId::FunctionId(it))));
    }
    for &it in &defs.aliases {
        black_box(db.type_for_type_alias_with_diagnostics(black_box(it)));
    }
    queries(defs)
}

#[inline(never)]
fn hit_loop(db: &TestDB, defs: &Defs, rounds: usize) -> usize {
    (0..rounds).map(|_| touch(db, defs)).sum()
}

#[inline(never)]
fn cold_loop(db: &TestDB, defs: &Defs) -> usize {
    touch(db, defs)
}

#[test]
fn benchmark_lowering_queries() {
    if skip_slow_tests() {
        return;
    }
    let mut text = String::from("//- /main.rs crate:main\npub trait Tr<const N: usize> {}\n");
    for n in 1..=GROUPS {
        text += &format!("pub struct S{n}<T: Clone = u8> {{ a: [u8; {n}], b: T, c: Option<T> }}\n");
        text += &format!("impl<T: Clone> Tr<{n}> for S{n}<T> {{}}\n");
        text += &format!(
            "pub fn f{n}<T: Clone>(x: S{n}<T>, y: [u16; {n}]) -> S{n}<u32> {{ loop {{}} }}\n"
        );
        text += &format!("pub type A{n} = S{n}<u16>;\n");
    }
    let db = TestDB::with_files(&text);
    let defs = defs(&db);
    assert_eq!(defs.structs.len(), GROUPS);
    assert_eq!(defs.impls.len(), GROUPS);
    let per_round = queries(&defs);
    crate::attach_db(&db, || {
        if std::env::var("RA_COLD").is_ok() {
            // What the queries read is made first, so that what is counted is lowering and keeping.
            for &it in &defs.generics {
                std::hint::black_box(hir_def::hir::generics::GenericParams::of(&db, it));
            }
            assert_eq!(cold_loop(&db, &defs), per_round);
        } else {
            let rounds: usize =
                std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(10);
            cold_loop(&db, &defs);
            assert_eq!(hit_loop(&db, &defs, rounds), rounds * per_round);
        }
    });
}
