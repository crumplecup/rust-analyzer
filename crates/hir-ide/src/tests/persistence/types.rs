//! A type that inference settled on is written as it is, and is the same type when it is read.
//!
//! The types are built here and written through serde as a stored type, which is how a saved
//! database holds them, and read again with a database attached that nothing is asked of, which is
//! how a restore reads them. Equal types are the same interned value, so what is read is compared
//! with what was written by `==`.

use base_db::all_crates;
use hir_def::{
    AdtId, CallableDefId, ConstId, FunctionId, ModuleDefId, StaticId, TraitId, TypeAliasId,
    expr_store::Body,
    hir::{ClosureKind, Expr},
    nameres::crate_def_map,
};
use rustc_abi::{ExternAbi, Size};
use rustc_type_ir::{
    BoundConst, BoundRegion, BoundRegionKind, BoundTy, BoundTyKind, BoundVar, BoundVarIndexKind,
    DebruijnIndex, ExistentialPredicate, ExistentialProjection, ExistentialTraitRef, FloatTy,
    FnSigTys, InferTy, IntTy, TyVid, UintTy, UniverseIndex,
    inherent::{AdtDef as _, IntoKind as _},
};
use test_fixture::WithFixture;
use test_utils::{bench, skip_slow_tests};

use crate::next_solver::ImplTraitIdx;

use crate::{
    ImplTraitId, InferBodyId,
    db::{
        AnonConstId, GeneralConstId, InternedClosure, InternedClosureId,
        InternedCoroutineClosureId, InternedCoroutineId, InternedOpaqueTyId,
        signature_anon_consts_and_diagnostics,
    },
    next_solver::{
        AdtDef, AliasTy, AliasTyKind, Binder, BoundExistentialPredicates, BoundVarKinds,
        BoundVariableKind, CallableIdWrapper, ClosureIdWrapper, Const, ConstKind, Consts,
        CoroutineClosureIdWrapper, CoroutineIdWrapper, DbInterner, ErrorGuaranteed, ExprConst,
        FnHeader, FnSigKind, FreeTyAliasId, GeneralConstIdWrapper, GenericArg, GenericArgs,
        InherentAssocTyId, LateParamRegion, Mutability, OpaqueTyIdWrapper, PatList, Pattern,
        PatternKind, PlaceholderConst, PlaceholderRegion, PlaceholderType, Region, RegionKind,
        RestoreError, ScalarInt, SolverDefId, TermId, TraitAssocTermId, TraitAssocTyId,
        TraitIdWrapper, Ty, TyKind, TypeAliasIdWrapper, Tys, UnevaluatedConst, ValTree,
        ValTreeKind, ValueConst, abi::Safety, restore_ty, saved_row_ty,
    },
    test_db::TestDB,
};

/// The items of a crate that the types are made of.
struct Items {
    adts: Vec<AdtId>,
    function: FunctionId,
    alias: TypeAliasId,
    tr: TraitId,
    konst: ConstId,
    static_: StaticId,
}

const FIXTURE: &str = r#"
//- /main.rs crate:main
pub struct Plain;
pub struct Generic<T>(T);
pub enum Choice { A, B }
pub union Bits { a: u32, b: f32 }
#[repr(packed)]
pub struct Packed(u8);
pub trait Tr { type Assoc; }
pub type Alias = u8;
pub fn function() {}
pub const CONST: u8 = 1;
pub static STATIC: u8 = 2;
"#;

fn items(db: &TestDB) -> Items {
    let mut adts = Vec::new();
    let (mut function, mut alias, mut tr, mut konst, mut static_) = (None, None, None, None, None);
    for &krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, krate);
        for (_, data) in def_map.modules() {
            for (_, per_ns) in data.scope.entries() {
                match per_ns.take_types() {
                    Some(ModuleDefId::AdtId(it)) => adts.push(it),
                    Some(ModuleDefId::TypeAliasId(it)) => alias = Some(it),
                    Some(ModuleDefId::TraitId(it)) => tr = Some(it),
                    _ => {}
                }
                match per_ns.take_values() {
                    Some(ModuleDefId::FunctionId(it)) => function = Some(it),
                    Some(ModuleDefId::ConstId(it)) => konst = Some(it),
                    Some(ModuleDefId::StaticId(it)) => static_ = Some(it),
                    _ => {}
                }
            }
        }
    }
    Items {
        adts,
        function: function.expect("the function"),
        alias: alias.expect("the alias"),
        tr: tr.expect("the trait"),
        konst: konst.expect("the const"),
        static_: static_.expect("the static"),
    }
}

fn ty<'db>(evidence: salsa::Uncollected<'db>, kind: TyKind<'db>) -> Ty<'db> {
    Ty::new_uncollected(evidence, kind)
}

fn region<'db>(evidence: salsa::Uncollected<'db>, kind: RegionKind<'db>) -> Region<'db> {
    Region::new_uncollected(evidence, kind)
}

fn args<'db>(ev: salsa::Uncollected<'db>, args: &[GenericArg<'db>]) -> GenericArgs<'db> {
    GenericArgs::new_from_slice(ev, args)
}

/// Written, and read as a restore reads: it is the same type.
fn assert_round_trips<'db>(db: &'db TestDB, types: &[Ty<'db>]) {
    for &it in types {
        let bytes = rmp_serde::to_vec(&it).expect("a type can be saved");
        let back = restore_ty(&bytes, db).expect("a type can be restored");
        assert_eq!(back, it, "{it:?} was not restored as it was saved");
    }
}

fn sig<'db>(ev: salsa::Uncollected<'db>, tys: &[Ty<'db>]) -> FnSigTys<DbInterner<'db>> {
    FnSigTys { inputs_and_output: Tys::new_from_slice(ev, tys) }
}

fn object<'db>(
    ev: salsa::Uncollected<'db>,
    predicates: &[ExistentialPredicate<DbInterner<'db>>],
    vars: BoundVarKinds<'db>,
) -> Ty<'db> {
    let predicates: Vec<_> =
        predicates.iter().map(|&it| Binder::bind_with_vars(it, vars)).collect();
    ty(
        ev,
        TyKind::Dynamic(
            BoundExistentialPredicates::new_from_slice(ev, &predicates),
            region(ev, RegionKind::ReStatic),
        ),
    )
}

fn restoring(db: &TestDB, op: impl FnOnce()) {
    crate::attach_db(db, op);
}

#[test]
fn the_types_of_the_language_are_restored_as_they_were_saved() {
    let db = TestDB::default();
    let ev = salsa::Uncollected::of_database(&db);
    let u8 = ty(ev, TyKind::Uint(UintTy::U8));
    let i128 = ty(ev, TyKind::Int(IntTy::I128));
    let slice = ty(ev, TyKind::Slice(u8));
    let reference = ty(ev, TyKind::Ref(region(ev, RegionKind::ReStatic), slice, Mutability::Not));
    let tuple = ty(ev, TyKind::Tuple(Tys::new_from_slice(ev, &[u8, i128, reference])));
    let error_len = Const::new_uncollected(ev, ConstKind::Error(ErrorGuaranteed));
    restoring(&db, || {
        assert_round_trips(
            &db,
            &[
                ty(ev, TyKind::Bool),
                ty(ev, TyKind::Char),
                ty(ev, TyKind::Str),
                ty(ev, TyKind::Never),
                ty(ev, TyKind::Float(FloatTy::F128)),
                i128,
                reference,
                ty(ev, TyKind::Ref(region(ev, RegionKind::ReErased), u8, Mutability::Mut)),
                ty(ev, TyKind::RawPtr(tuple, Mutability::Mut)),
                ty(ev, TyKind::Array(tuple, error_len)),
                tuple,
                ty(ev, TyKind::Tuple(Tys::new_from_slice(ev, &[]))),
                ty(ev, TyKind::Error(ErrorGuaranteed)),
            ],
        );
    });
}

#[test]
fn a_type_of_an_item_is_restored_as_it_was_saved_with_what_its_signature_said() {
    let db = TestDB::with_files(FIXTURE);
    let ev = salsa::Uncollected::of_database(&db);
    let items = items(&db);
    restoring(&db, || {
        let interner = crate::tests::test_interner(&db);
        let u8 = ty(ev, TyKind::Uint(UintTy::U8));
        let mut types = Vec::new();
        for &id in &items.adts {
            let def = AdtDef::new(id, interner);
            types.push(ty(ev, TyKind::Adt(def, args(ev, &[]))));
            types.push(ty(
                ev,
                TyKind::Adt(def, args(ev, &[u8.into(), region(ev, RegionKind::ReStatic).into()])),
            ));
        }
        let function = CallableIdWrapper(CallableDefId::FunctionId(items.function));
        types.push(ty(ev, TyKind::FnDef(function, args(ev, &[u8.into()]))));
        types.push(ty(ev, TyKind::Foreign(TypeAliasIdWrapper(items.alias))));
        for kind in [
            AliasTyKind::Projection { def_id: TraitAssocTyId(items.alias) },
            AliasTyKind::Inherent { def_id: InherentAssocTyId(items.alias) },
            AliasTyKind::Free { def_id: FreeTyAliasId(items.alias) },
        ] {
            types.push(ty(
                ev,
                TyKind::Alias(AliasTy::new_from_args(interner, kind, args(ev, &[u8.into()]))),
            ));
        }
        assert_round_trips(&db, &types);

        // What the signature said when the type was saved is what is restored, whatever it says
        // now: a packed struct is restored as one.
        let packed = items
            .adts
            .iter()
            .copied()
            .map(|id| AdtDef::new(id, interner))
            .find(|def| def.is_packed())
            .expect("the packed struct");
        let bytes = rmp_serde::to_vec(&ty(ev, TyKind::Adt(packed, args(ev, &[])))).unwrap();
        let back = restore_ty(&bytes, &db).unwrap();
        let TyKind::Adt(restored, _) = back.kind() else { panic!("an ADT") };
        assert!(restored.is_packed());
    });
}

#[test]
fn bound_and_placeholder_types_and_regions_and_consts_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let ev = salsa::Uncollected::of_database(&db);
    let items = items(&db);
    restoring(&db, || {
        let param_of = SolverDefId::TraitId(items.tr);
        let bound_ty = |var, kind| BoundTy { var: BoundVar::from_u32(var), kind };
        let bound_region = |var, kind| BoundRegion { var: BoundVar::from_u32(var), kind };
        let innermost = BoundVarIndexKind::Bound(DebruijnIndex::from_u32(1));
        let regions = [
            region(ev, RegionKind::ReBound(innermost, bound_region(0, BoundRegionKind::Anon))),
            region(
                ev,
                RegionKind::ReBound(
                    BoundVarIndexKind::Canonical,
                    bound_region(3, BoundRegionKind::ClosureEnv),
                ),
            ),
            region(
                ev,
                RegionKind::ReBound(innermost, bound_region(1, BoundRegionKind::Named(param_of))),
            ),
            region(
                ev,
                RegionKind::ReLateParam(LateParamRegion {
                    scope: SolverDefId::FunctionId(items.function),
                    bound_region: bound_region(2, BoundRegionKind::Anon),
                }),
            ),
            region(
                ev,
                RegionKind::RePlaceholder(PlaceholderRegion::new(
                    UniverseIndex::from_u32(2),
                    bound_region(0, BoundRegionKind::Anon),
                )),
            ),
        ];
        let consts = [
            ConstKind::Bound(innermost, BoundConst::new(BoundVar::from_u32(4))),
            ConstKind::Placeholder(PlaceholderConst::new(
                UniverseIndex::from_u32(1),
                BoundConst::new(BoundVar::from_u32(5)),
            )),
            ConstKind::Expr(ExprConst),
        ];
        let mut types = vec![
            ty(ev, TyKind::Bound(innermost, bound_ty(0, BoundTyKind::Anon))),
            ty(
                ev,
                TyKind::Bound(
                    BoundVarIndexKind::Canonical,
                    bound_ty(1, BoundTyKind::Param(param_of)),
                ),
            ),
            ty(
                ev,
                TyKind::Placeholder(PlaceholderType::new(
                    UniverseIndex::from_u32(3),
                    bound_ty(2, BoundTyKind::Anon),
                )),
            ),
        ];
        let u8 = ty(ev, TyKind::Uint(UintTy::U8));
        types.extend(regions.map(|region| ty(ev, TyKind::Ref(region, u8, Mutability::Not))));
        types
            .extend(consts.map(|kind| ty(ev, TyKind::Array(u8, Const::new_uncollected(ev, kind)))));
        assert_round_trips(&db, &types);
    });
}

#[test]
fn what_the_process_numbered_is_not_saved_and_saving_says_so() {
    let db = TestDB::default();
    let ev = salsa::Uncollected::of_database(&db);
    let var = ty(ev, TyKind::Infer(InferTy::TyVar(TyVid::from_u32(0))));
    let error = rmp_serde::to_vec(&var).expect_err("an inference variable is not saved");
    assert!(error.to_string().contains("cannot be saved"), "{error}");
}

#[test]
fn a_type_is_not_restored_where_no_memo_is_decoded() {
    let db = TestDB::default();
    let ev = salsa::Uncollected::of_database(&db);
    let bytes = rmp_serde::to_vec(&ty(ev, TyKind::Bool)).expect("a type can be saved");
    let error = rmp_serde::from_slice::<Ty<'_>>(&bytes).expect_err("no memo is being decoded");
    assert!(error.to_string().contains("value of a memo"), "{error}");
}

/// Function pointers of every header, trait objects, patterns and an unsafe binder: the types that
/// carry a marker field, which restoring them needs an interner for.
fn marker_types<'db>(db: &'db TestDB, items: &Items) -> Vec<Ty<'db>> {
    let ev = salsa::Uncollected::of_database(db);
    let interner = crate::tests::test_interner(db);
    let u8 = ty(ev, TyKind::Uint(UintTy::U8));
    let never = ty(ev, TyKind::Never);
    let vars = BoundVarKinds::new_from_slice(
        interner,
        &[
            BoundVariableKind::Region(BoundRegionKind::Anon),
            BoundVariableKind::Ty(BoundTyKind::Anon),
            BoundVariableKind::Ty(BoundTyKind::Param(SolverDefId::TraitId(items.tr))),
            BoundVariableKind::Region(BoundRegionKind::Named(SolverDefId::FunctionId(
                items.function,
            ))),
            BoundVariableKind::Const,
        ],
    );
    let header =
        |abi, safety, variadic| FnHeader { fn_sig_kind: FnSigKind::new(abi, safety, variadic) };
    let mut types = Vec::new();
    for abi in [ExternAbi::Rust, ExternAbi::C { unwind: false }, ExternAbi::C { unwind: true }] {
        for safety in [Safety::Safe, Safety::Unsafe] {
            for variadic in [false, true] {
                types.push(ty(
                    ev,
                    TyKind::FnPtr(
                        Binder::bind_with_vars(sig(ev, &[u8, never]), vars),
                        header(abi, safety, variadic),
                    ),
                ));
            }
        }
    }
    types.push(ty(
        ev,
        TyKind::FnPtr(
            Binder::bind_with_vars(sig(ev, &[]), BoundVarKinds::new_from_slice(ev, &[])),
            header(ExternAbi::Rust, Safety::Safe, false),
        ),
    ));

    let trait_ref = ExistentialTraitRef::new_from_args(
        interner,
        TraitIdWrapper(items.tr),
        args(ev, &[u8.into()]),
    );
    let projection = ExistentialProjection::new_from_args(
        interner,
        TraitAssocTermId(TermId::TypeAliasId(items.alias)),
        args(ev, &[]),
        u8.into(),
    );
    types.push(object(ev, &[ExistentialPredicate::Trait(trait_ref)], vars));
    types.push(object(
        ev,
        &[
            ExistentialPredicate::Trait(trait_ref),
            ExistentialPredicate::Projection(projection),
            ExistentialPredicate::AutoTrait(TraitIdWrapper(items.tr)),
        ],
        vars,
    ));

    let five = Const::new_uncollected(
        ev,
        ConstKind::Value(ValueConst {
            ty: u8,
            value: ValTree::new(
                ev,
                ValTreeKind::Leaf(ScalarInt::try_from_uint(5u8, Size::from_bytes(1)).unwrap()),
            ),
        }),
    );
    let patterns = [
        PatternKind::NotNull,
        PatternKind::Range { start: five, end: five },
        PatternKind::Or(PatList::new_from_slice(
            interner,
            &[
                Pattern::new(ev, PatternKind::NotNull),
                Pattern::new(ev, PatternKind::Range { start: five, end: five }),
            ],
        )),
    ];
    types.extend(patterns.map(|kind| ty(ev, TyKind::Pat(u8, Pattern::new(ev, kind)))));
    types.push(ty(ev, TyKind::UnsafeBinder(Binder::bind_with_vars(u8, vars).into())));
    types
}

#[test]
fn function_pointers_trait_objects_patterns_and_unsafe_binders_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    restoring(&db, || assert_round_trips(&db, &marker_types(&db, &items)));
}

/// The cost of restoring a stored type, which is what `RestoringInterner` is on the way of: the
/// types are written once, and read `RA_BENCH_ROUNDS` times over (default 20) in `restore_all`.
/// For instructions, run it under callgrind with `--toggle-collect=*restore_all*`, at two numbers of
/// rounds, and divide the difference by the types restored.
#[test]
fn benchmark_restore_stored_types() {
    if skip_slow_tests() {
        return;
    }
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    let saved: Vec<Vec<u8>> = marker_types(&db, &items)
        .iter()
        .map(|it| rmp_serde::to_vec(&it).expect("a type can be saved"))
        .collect();
    let rounds = std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(20);
    restoring(&db, || {
        let restored = {
            let _b = bench("restore stored types");
            restore_all(&db, &saved, rounds)
        };
        assert_eq!(restored, saved.len() * rounds);
    });
}

#[inline(never)]
fn restore_all(db: &TestDB, saved: &[Vec<u8>], rounds: usize) -> usize {
    let mut restored = 0;
    for _ in 0..rounds {
        for bytes in saved {
            let back = restore_ty(bytes, db).expect("a type can be restored");
            std::hint::black_box(&back);
            restored += 1;
        }
    }
    restored
}

#[test]
fn constants_with_values_and_unevaluated_ones_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let ev = salsa::Uncollected::of_database(&db);
    let items = items(&db);
    restoring(&db, || {
        let u8 = ty(ev, TyKind::Uint(UintTy::U8));
        let u128 = ty(ev, TyKind::Uint(UintTy::U128));
        let scalar = |bits: u128, bytes| {
            ValTreeKind::Leaf(ScalarInt::try_from_uint(bits, Size::from_bytes(bytes)).unwrap())
        };
        let value = |ty, kind| {
            Const::new_uncollected(
                ev,
                ConstKind::Value(ValueConst { ty, value: ValTree::new(ev, kind) }),
            )
        };
        let leaf = value(u8, scalar(255, 1));
        let big = value(u128, scalar(u128::MAX, 16));
        let consts = [
            leaf,
            big,
            value(u8, scalar(0, 1)),
            value(u8, ValTreeKind::Branch(Consts::new_from_slice(ev, &[leaf, big]))),
            value(u8, ValTreeKind::Branch(Consts::new_from_slice(ev, &[]))),
            Const::new_uncollected(
                ev,
                ConstKind::Unevaluated(UnevaluatedConst::new(
                    GeneralConstIdWrapper(GeneralConstId::ConstId(items.konst)),
                    args(ev, &[u8.into(), leaf.into()]),
                )),
            ),
            Const::new_uncollected(
                ev,
                ConstKind::Unevaluated(UnevaluatedConst::new(
                    GeneralConstIdWrapper(GeneralConstId::StaticId(items.static_)),
                    args(ev, &[]),
                )),
            ),
        ];
        let types: Vec<_> = consts.iter().map(|&len| ty(ev, TyKind::Array(u8, len))).collect();
        assert_round_trips(&db, &types);
    });
}

const FIXTURE_IDS: &str = r#"
//- /main.rs crate:main edition:2024
pub fn closures() {
    let _ = || 1;
    let _ = async {};
    let _ = async || {};
}
pub fn returns() -> impl Sized { 0u8 }
pub fn array(_: [u8; 1 + 1]) {}
"#;

/// The ids that the solver numbers, made from what the fixture has in it.
struct SolverIds<'db> {
    closure: InternedClosureId<'db>,
    coroutine: InternedCoroutineId<'db>,
    coroutine_closure: InternedCoroutineClosureId<'db>,
    opaque: InternedOpaqueTyId<'db>,
    anon_const: AnonConstId<'db>,
}

fn solver_ids(db: &TestDB) -> SolverIds<'_> {
    let mut functions = Vec::new();
    for &krate in all_crates(db).iter() {
        let def_map = crate_def_map(db, krate);
        for (_, data) in def_map.modules() {
            for (name, per_ns) in data.scope.entries() {
                if let Some(ModuleDefId::FunctionId(it)) = per_ns.take_values() {
                    functions.push((name.as_str().to_owned(), it));
                }
            }
        }
    }
    let function = |name: &str| functions.iter().find(|it| it.0 == name).expect(name).1;

    let closures = function("closures");
    let owner = InferBodyId::DefWithBodyId(closures.into());
    let body = Body::of(db, closures.into());
    let mut closure = None;
    let (mut coroutine, mut coroutine_closure) = (None, None);
    for (expr, it) in body.exprs() {
        let Expr::Closure { closure_kind, .. } = it else { continue };
        let loc = InternedClosure { owner, expr, kind: *closure_kind };
        match closure_kind {
            ClosureKind::Closure => closure = Some(InternedClosureId::new(db, loc)),
            ClosureKind::CoroutineClosure(_) => {
                coroutine_closure = Some(InternedCoroutineClosureId::new(db, loc))
            }
            ClosureKind::OldCoroutine(_) | ClosureKind::Coroutine { .. } => {
                coroutine = Some(InternedCoroutineId::new(db, loc))
            }
        }
    }
    let opaque = InternedOpaqueTyId::new(
        db,
        ImplTraitId::ReturnTypeImplTrait(function("returns"), ImplTraitIdx::from_raw(0u32.into())),
    );
    let anon_const = signature_anon_consts_and_diagnostics(db, function("array").into())
        .iter()
        .flat_map(|(consts, _)| consts.iter().copied())
        .next()
        .expect("the length of the array is an anonymous constant");
    SolverIds {
        closure: closure.expect("a closure"),
        coroutine: coroutine.expect("a coroutine"),
        coroutine_closure: coroutine_closure.expect("a coroutine closure"),
        opaque,
        anon_const,
    }
}

#[test]
fn closures_coroutines_opaque_types_and_anonymous_constants_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE_IDS);
    let ev = salsa::Uncollected::of_database(&db);
    let ids = solver_ids(&db);
    restoring(&db, || {
        let u8 = ty(ev, TyKind::Uint(UintTy::U8));
        let one = args(ev, &[u8.into()]);
        let unevaluated = Const::new_uncollected(
            ev,
            ConstKind::Unevaluated(UnevaluatedConst::new(
                GeneralConstIdWrapper(GeneralConstId::AnonConstId(ids.anon_const)),
                one,
            )),
        );
        assert_round_trips(
            &db,
            &[
                ty(ev, TyKind::Closure(ClosureIdWrapper(ids.closure), one)),
                ty(ev, TyKind::Coroutine(CoroutineIdWrapper(ids.coroutine), one)),
                ty(ev, TyKind::CoroutineWitness(CoroutineIdWrapper(ids.coroutine), one)),
                ty(
                    ev,
                    TyKind::CoroutineClosure(CoroutineClosureIdWrapper(ids.coroutine_closure), one),
                ),
                ty(
                    ev,
                    TyKind::Alias(AliasTy::new_from_args(
                        crate::tests::test_interner(&db),
                        AliasTyKind::Opaque { def_id: OpaqueTyIdWrapper(ids.opaque) },
                        one,
                    )),
                ),
                ty(ev, TyKind::Array(u8, unevaluated)),
            ],
        );
    });
}

#[test]
fn what_the_solver_numbered_means_the_same_in_the_database_that_is_restored() {
    let mut live = TestDB::with_files(FIXTURE_IDS);
    // What the ids are, and what each is of, written out: they hold what they were made from.
    let (raw, meant) = {
        let ids = solver_ids(&live);
        (
            [
                salsa::plumbing::AsId::as_id(&ids.closure),
                salsa::plumbing::AsId::as_id(&ids.opaque),
                salsa::plumbing::AsId::as_id(&ids.anon_const),
            ],
            format!(
                "{:?} {:?} {:?}",
                ids.closure.loc(&live),
                ids.opaque.loc(&live),
                ids.anon_const.loc(&live)
            ),
        )
    };
    let restored = TestDB::restore(&live.save());

    let closure: InternedClosureId<'_> = salsa::plumbing::FromId::from_id(raw[0]);
    let opaque: InternedOpaqueTyId<'_> = salsa::plumbing::FromId::from_id(raw[1]);
    let anon_const: AnonConstId<'_> = salsa::plumbing::FromId::from_id(raw[2]);
    assert_eq!(
        format!(
            "{:?} {:?} {:?}",
            closure.loc(&restored),
            opaque.loc(&restored),
            anon_const.loc(&restored)
        ),
        meant
    );
}

#[test]
fn a_row_that_the_file_does_not_have_is_an_error_that_says_where_and_is_not_a_panic() {
    let db = TestDB::default();
    let bytes = saved_row_ty(7);
    let error = restore_ty(&bytes, &db).expect_err("there is no table of rows");
    let RestoreError::MissingRow(missing) = &error else {
        panic!("{error:?} is not a missing row")
    };
    assert_eq!(missing.row(), 7);
    // Where the row was found missing: a place in the restoring code, and not in this test.
    assert!(missing.location().file().ends_with("saved.rs"), "{}", missing.location());
    assert!(error.to_string().contains("row 7"), "{error}");
    assert!(error.to_string().contains("saved.rs:"), "{error}");
    // The cause is kept on the chain, and is not text.
    let source = std::error::Error::source(&error).expect("the missing row is the source");
    assert!(source.is::<hir_ty::next_solver::MissingRow>());

    // What is not a saved type is another error.
    let garbage = restore_ty(&[0xc1], &db).expect_err("0xc1 is never a value");
    assert!(matches!(garbage, RestoreError::Decode(_)), "{garbage:?}");
}
