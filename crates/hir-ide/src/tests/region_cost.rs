//! What reading the kind of a region costs: `Region::kind()`, which hands the payload out by value.
//!
//! The regions are of every kind that has fields (early param, bound, late param, placeholder) and those that do not
//! (static, var, erased). Run under callgrind with `--toggle-collect=*kind_loop*` at two numbers of `RA_BENCH_ROUNDS`
//! and divide the difference by the rounds and the regions.

use base_db::all_crates;
use hir_def::{AdtId, GenericDefId, LifetimeParamId, ModuleDefId, nameres::crate_def_map};
use la_arena::{Idx, RawIdx};
use rustc_type_ir::{
    BoundRegionKind, BoundVar, DebruijnIndex, RegionVid, UniverseIndex, inherent::IntoKind,
};
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::{
    next_solver::{
        BoundRegion, DbInterner, EarlyParamRegion, PlaceholderRegion, Region, SolverDefId,
    },
    test_db::TestDB,
};

#[inline(never)]
fn kind_loop(regions: &[Region<'_>], rounds: usize) -> usize {
    let mut reached = 0;
    for _ in 0..rounds {
        for &region in regions {
            std::hint::black_box(std::hint::black_box(region).kind());
            reached += 1;
        }
    }
    reached
}

#[test]
fn benchmark_region_kind() {
    if skip_slow_tests() {
        return;
    }
    let db = TestDB::with_files("//- /main.rs crate:main\npub struct S;\n");
    let mut found = None;
    for krate in all_crates(&db).iter() {
        let def_map = crate_def_map(&db, *krate);
        for (module_id, _) in def_map.modules() {
            super::visit_module(&db, def_map, module_id, &mut |def| {
                if let ModuleDefId::AdtId(AdtId::StructId(it)) = def {
                    found = Some(it);
                }
            });
        }
    }
    let strukt = found.expect("the fixture has a struct");
    let interner = DbInterner::new_with(&db, db.test_crate());
    let bound = BoundRegion { var: BoundVar::from_u32(1), kind: BoundRegionKind::Anon };
    let regions = [
        Region::new_early_param(
            interner,
            EarlyParamRegion {
                id: LifetimeParamId {
                    parent: GenericDefId::AdtId(AdtId::StructId(strukt)),
                    local_id: Idx::from_raw(RawIdx::from_u32(0)),
                },
                index: 0,
            },
        ),
        Region::new_bound(interner, DebruijnIndex::from_u32(0), bound),
        Region::new_late_param(interner, SolverDefId::AdtId(AdtId::StructId(strukt)), bound),
        Region::new_placeholder(
            interner,
            PlaceholderRegion::new(UniverseIndex::from_u32(1), bound),
        ),
        <Region<'_> as rustc_type_ir::inherent::Region<DbInterner<'_>>>::new_static(interner),
        Region::new_var(interner, RegionVid::from_u32(3)),
        Region::new_erased(interner),
    ];
    let rounds =
        std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(2000);
    let reached = kind_loop(&regions, rounds);
    assert_eq!(reached, rounds * regions.len());
}
