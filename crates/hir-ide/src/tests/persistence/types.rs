//! A type that inference settled on is written as it is, and is the same type when it is read.
//!
//! The types are built here and written through serde as a stored type, which is how a saved
//! database holds them, and read again with a database attached that nothing is asked of, which is
//! how a restore reads them. Equal types are the same interned value, so what is read is compared
//! with what was written by `==`.

use base_db::all_crates;
use hir_def::{
    AdtId, CallableDefId, ConstId, FunctionId, ModuleDefId, StaticId, TraitId, TypeAliasId,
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

use crate::{
    db::GeneralConstId,
    next_solver::{
        AdtDef, AliasTy, AliasTyKind, Binder, BoundExistentialPredicates, BoundVarKinds,
        BoundVariableKind, CallableIdWrapper, Const, ConstKind, Consts, DbInterner,
        ErrorGuaranteed, ExprConst, FnHeader, FnSigKind, FreeTyAliasId, GeneralConstIdWrapper,
        GenericArg, GenericArgs, InherentAssocTyId, LateParamRegion, Mutability, PatList, Pattern,
        PatternKind, PlaceholderConst, PlaceholderRegion, PlaceholderType, Region, RegionKind,
        ScalarInt, SolverDefId, StoredTy, TermId, TraitAssocTermId, TraitAssocTyId, TraitIdWrapper,
        Ty, TyKind, TypeAliasIdWrapper, Tys, UnevaluatedConst, ValTreeKind, ValueConst,
        abi::Safety,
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

fn ty(kind: TyKind<'_>) -> Ty<'_> {
    Ty::new_without_interner(kind)
}

fn region(kind: RegionKind<'_>) -> Region<'_> {
    Region::new_without_interner(kind)
}

fn args<'db>(args: &[GenericArg<'db>]) -> GenericArgs<'db> {
    GenericArgs::new_from_slice(args)
}

/// Written, and read as a restore reads: it is the same type.
fn assert_round_trips(types: &[Ty<'_>]) {
    for &it in types {
        let bytes = rmp_serde::to_vec(&it.store()).expect("a type can be saved");
        let back: StoredTy = rmp_serde::from_slice(&bytes).expect("a type can be restored");
        assert_eq!(back.as_ref(), it, "{it:?} was not restored as it was saved");
    }
}

fn sig<'db>(tys: &[Ty<'db>]) -> FnSigTys<DbInterner<'db>> {
    FnSigTys { inputs_and_output: Tys::new_from_slice(tys) }
}

fn object<'db>(
    predicates: &[ExistentialPredicate<DbInterner<'db>>],
    vars: BoundVarKinds<'db>,
) -> Ty<'db> {
    let predicates: Vec<_> =
        predicates.iter().map(|&it| Binder::bind_with_vars(it, vars)).collect();
    ty(TyKind::Dynamic(
        BoundExistentialPredicates::new_from_slice(&predicates),
        region(RegionKind::ReStatic),
    ))
}

fn restoring(db: &TestDB, op: impl FnOnce()) {
    crate::attach_db(db, op);
}

#[test]
fn the_types_of_the_language_are_restored_as_they_were_saved() {
    let db = TestDB::default();
    let u8 = ty(TyKind::Uint(UintTy::U8));
    let i128 = ty(TyKind::Int(IntTy::I128));
    let slice = ty(TyKind::Slice(u8));
    let reference = ty(TyKind::Ref(region(RegionKind::ReStatic), slice, Mutability::Not));
    let tuple = ty(TyKind::Tuple(Tys::new_from_slice(&[u8, i128, reference])));
    let error_len = Const::new_without_interner(ConstKind::Error(ErrorGuaranteed));
    restoring(&db, || {
        assert_round_trips(&[
            ty(TyKind::Bool),
            ty(TyKind::Char),
            ty(TyKind::Str),
            ty(TyKind::Never),
            ty(TyKind::Float(FloatTy::F128)),
            i128,
            reference,
            ty(TyKind::Ref(region(RegionKind::ReErased), u8, Mutability::Mut)),
            ty(TyKind::RawPtr(tuple, Mutability::Mut)),
            ty(TyKind::Array(tuple, error_len)),
            tuple,
            ty(TyKind::Tuple(Tys::new_from_slice(&[]))),
            ty(TyKind::Error(ErrorGuaranteed)),
        ]);
    });
}

#[test]
fn a_type_of_an_item_is_restored_as_it_was_saved_with_what_its_signature_said() {
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    restoring(&db, || {
        let interner = DbInterner::new_no_crate(&db);
        let u8 = ty(TyKind::Uint(UintTy::U8));
        let mut types = Vec::new();
        for &id in &items.adts {
            let def = AdtDef::new(id, interner);
            types.push(ty(TyKind::Adt(def, args(&[]))));
            types.push(ty(TyKind::Adt(
                def,
                args(&[u8.into(), region(RegionKind::ReStatic).into()]),
            )));
        }
        let function = CallableIdWrapper(CallableDefId::FunctionId(items.function));
        types.push(ty(TyKind::FnDef(function, args(&[u8.into()]))));
        types.push(ty(TyKind::Foreign(TypeAliasIdWrapper(items.alias))));
        for kind in [
            AliasTyKind::Projection { def_id: TraitAssocTyId(items.alias) },
            AliasTyKind::Inherent { def_id: InherentAssocTyId(items.alias) },
            AliasTyKind::Free { def_id: FreeTyAliasId(items.alias) },
        ] {
            types.push(ty(TyKind::Alias(AliasTy::new_from_args(
                interner,
                kind,
                args(&[u8.into()]),
            ))));
        }
        assert_round_trips(&types);

        // What the signature said when the type was saved is what is restored, whatever it says
        // now: a packed struct is restored as one.
        let packed = items
            .adts
            .iter()
            .copied()
            .map(|id| AdtDef::new(id, interner))
            .find(|def| def.is_packed())
            .expect("the packed struct");
        let bytes = rmp_serde::to_vec(&ty(TyKind::Adt(packed, args(&[]))).store()).unwrap();
        let back: StoredTy = rmp_serde::from_slice(&bytes).unwrap();
        let TyKind::Adt(restored, _) = back.as_ref().kind() else { panic!("an ADT") };
        assert!(restored.is_packed());
    });
}

#[test]
fn bound_and_placeholder_types_and_regions_and_consts_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    restoring(&db, || {
        let param_of = SolverDefId::TraitId(items.tr);
        let bound_ty = |var, kind| BoundTy { var: BoundVar::from_u32(var), kind };
        let bound_region = |var, kind| BoundRegion { var: BoundVar::from_u32(var), kind };
        let innermost = BoundVarIndexKind::Bound(DebruijnIndex::from_u32(1));
        let regions = [
            region(RegionKind::ReBound(innermost, bound_region(0, BoundRegionKind::Anon))),
            region(RegionKind::ReBound(
                BoundVarIndexKind::Canonical,
                bound_region(3, BoundRegionKind::ClosureEnv),
            )),
            region(RegionKind::ReBound(
                innermost,
                bound_region(1, BoundRegionKind::Named(param_of)),
            )),
            region(RegionKind::ReLateParam(LateParamRegion {
                scope: SolverDefId::FunctionId(items.function),
                bound_region: bound_region(2, BoundRegionKind::Anon),
            })),
            region(RegionKind::RePlaceholder(PlaceholderRegion::new(
                UniverseIndex::from_u32(2),
                bound_region(0, BoundRegionKind::Anon),
            ))),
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
            ty(TyKind::Bound(innermost, bound_ty(0, BoundTyKind::Anon))),
            ty(TyKind::Bound(
                BoundVarIndexKind::Canonical,
                bound_ty(1, BoundTyKind::Param(param_of)),
            )),
            ty(TyKind::Placeholder(PlaceholderType::new(
                UniverseIndex::from_u32(3),
                bound_ty(2, BoundTyKind::Anon),
            ))),
        ];
        let u8 = ty(TyKind::Uint(UintTy::U8));
        types.extend(regions.map(|region| ty(TyKind::Ref(region, u8, Mutability::Not))));
        types.extend(consts.map(|kind| ty(TyKind::Array(u8, Const::new_without_interner(kind)))));
        assert_round_trips(&types);
    });
}

#[test]
fn what_the_process_numbered_is_not_saved_and_saving_says_so() {
    let var = ty(TyKind::Infer(InferTy::TyVar(TyVid::from_u32(0))));
    let error = rmp_serde::to_vec(&var.store()).expect_err("an inference variable is not saved");
    assert!(error.to_string().contains("cannot be saved"), "{error}");
}

#[test]
fn a_type_is_not_restored_where_no_database_is_attached() {
    let bytes = rmp_serde::to_vec(&ty(TyKind::Bool).store()).expect("a type can be saved");
    let error = rmp_serde::from_slice::<StoredTy>(&bytes).expect_err("no database is attached");
    assert!(error.to_string().contains("database attached"), "{error}");
}

#[test]
fn function_pointers_trait_objects_patterns_and_unsafe_binders_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    restoring(&db, || {
        let interner = DbInterner::new_no_crate(&db);
        let u8 = ty(TyKind::Uint(UintTy::U8));
        let never = ty(TyKind::Never);
        let vars = BoundVarKinds::new_from_slice(&[
            BoundVariableKind::Region(BoundRegionKind::Anon),
            BoundVariableKind::Ty(BoundTyKind::Anon),
            BoundVariableKind::Ty(BoundTyKind::Param(SolverDefId::TraitId(items.tr))),
            BoundVariableKind::Region(BoundRegionKind::Named(SolverDefId::FunctionId(
                items.function,
            ))),
            BoundVariableKind::Const,
        ]);
        let header =
            |abi, safety, variadic| FnHeader { fn_sig_kind: FnSigKind::new(abi, safety, variadic) };
        let mut types = Vec::new();
        for abi in [ExternAbi::Rust, ExternAbi::C { unwind: false }, ExternAbi::C { unwind: true }]
        {
            for safety in [Safety::Safe, Safety::Unsafe] {
                for variadic in [false, true] {
                    types.push(ty(TyKind::FnPtr(
                        Binder::bind_with_vars(sig(&[u8, never]), vars),
                        header(abi, safety, variadic),
                    )));
                }
            }
        }
        types.push(ty(TyKind::FnPtr(
            Binder::bind_with_vars(sig(&[]), BoundVarKinds::new_from_slice(&[])),
            header(ExternAbi::Rust, Safety::Safe, false),
        )));

        let trait_ref = ExistentialTraitRef::new_from_args(
            interner,
            TraitIdWrapper(items.tr),
            args(&[u8.into()]),
        );
        let projection = ExistentialProjection::new_from_args(
            interner,
            TraitAssocTermId(TermId::TypeAliasId(items.alias)),
            args(&[]),
            u8.into(),
        );
        types.push(object(&[ExistentialPredicate::Trait(trait_ref)], vars));
        types.push(object(
            &[
                ExistentialPredicate::Trait(trait_ref),
                ExistentialPredicate::Projection(projection),
                ExistentialPredicate::AutoTrait(TraitIdWrapper(items.tr)),
            ],
            vars,
        ));

        let five = Const::new_without_interner(ConstKind::Value(ValueConst::new(
            u8,
            ValTreeKind::Leaf(ScalarInt::try_from_uint(5u8, Size::from_bytes(1)).unwrap()),
        )));
        let patterns = [
            PatternKind::NotNull,
            PatternKind::Range { start: five, end: five },
            PatternKind::Or(PatList::new_from_slice(&[
                Pattern::new(interner, PatternKind::NotNull),
                Pattern::new(interner, PatternKind::Range { start: five, end: five }),
            ])),
        ];
        types.extend(patterns.map(|kind| ty(TyKind::Pat(u8, Pattern::new(interner, kind)))));
        types.push(ty(TyKind::UnsafeBinder(Binder::bind_with_vars(u8, vars).into())));
        assert_round_trips(&types);
    });
}

#[test]
fn constants_with_values_and_unevaluated_ones_are_restored_as_they_were_saved() {
    let db = TestDB::with_files(FIXTURE);
    let items = items(&db);
    restoring(&db, || {
        let u8 = ty(TyKind::Uint(UintTy::U8));
        let u128 = ty(TyKind::Uint(UintTy::U128));
        let scalar = |bits: u128, bytes| {
            ValTreeKind::Leaf(ScalarInt::try_from_uint(bits, Size::from_bytes(bytes)).unwrap())
        };
        let value =
            |ty, kind| Const::new_without_interner(ConstKind::Value(ValueConst::new(ty, kind)));
        let leaf = value(u8, scalar(255, 1));
        let big = value(u128, scalar(u128::MAX, 16));
        let consts = [
            leaf,
            big,
            value(u8, scalar(0, 1)),
            value(u8, ValTreeKind::Branch(Consts::new_from_slice(&[leaf, big]))),
            value(u8, ValTreeKind::Branch(Consts::new_from_slice(&[]))),
            Const::new_without_interner(ConstKind::Unevaluated(UnevaluatedConst::new(
                GeneralConstIdWrapper(GeneralConstId::ConstId(items.konst)),
                args(&[u8.into(), leaf.into()]),
            ))),
            Const::new_without_interner(ConstKind::Unevaluated(UnevaluatedConst::new(
                GeneralConstIdWrapper(GeneralConstId::StaticId(items.static_)),
                args(&[]),
            ))),
        ];
        let types: Vec<_> = consts.iter().map(|&len| ty(TyKind::Array(u8, len))).collect();
        assert_round_trips(&types);
    });
}
