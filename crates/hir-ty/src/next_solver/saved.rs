//! The types that inference settled on, as they are saved with the database and restored by the
//! next process.
//!
//! A type is interned in a table that the process owns, and `rustc_type_ir`, which its kinds are
//! defined in, has no serde. So a type is saved as a [`SavedTy`]: a tree that owns what it holds,
//! matched in both directions against the kind, so that a variant that is added is a compile
//! error here until it is given a form. Restoring builds the type again, which interns it: it
//! needs no database, and what was shared is shared again in the table.
//!
//! What cannot be saved is said: [`SavedTy::of`] answers `None` for a type that holds something
//! that is numbered by the process (an inference variable), and saving the value fails and says
//! so, where a type that restored as something else would be found by nobody.

use hir_def::{ConstParamId, LifetimeParamId, TypeAliasId, TypeParamId};
use rustc_type_ir::{
    BoundConst, BoundRegion, BoundRegionKind, BoundTy, BoundTyKind, BoundVar, BoundVarIndexKind,
    DebruijnIndex, UniverseIndex, inherent::IntoKind,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    method_resolution::saved::{SavedDef, SavedFloat, SavedInt, SavedUint},
    next_solver::{
        AdtDef, AliasTy, AliasTyKind, CallableIdWrapper, Const, ConstKind, DbInterner,
        EarlyParamRegion, ErrorGuaranteed, ExprConst, FreeTyAliasId, GenericArg, GenericArgKind,
        GenericArgs, InherentAssocTyId, LateParamRegion, Mutability, ParamConst, ParamTy,
        PlaceholderConst, PlaceholderRegion, PlaceholderType, Region, RegionKind, SavedAdtDef,
        StoredTy, Symbol, TraitAssocTyId, Ty, TyKind, TypeAliasIdWrapper, Tys, is_db_attached,
    },
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedTy {
    Bool,
    Char,
    Str,
    Never,
    Int(SavedInt),
    Uint(SavedUint),
    Float(SavedFloat),
    Adt(SavedAdtDef, Vec<SavedArg>),
    Array(Box<SavedTy>, Box<SavedConst>),
    Slice(Box<SavedTy>),
    RawPtr(Box<SavedTy>, SavedMutability),
    Ref(Box<SavedRegion>, Box<SavedTy>, SavedMutability),
    Tuple(Vec<SavedTy>),
    Param(TypeParamId, u32),
    Foreign(TypeAliasId),
    FnDef(SavedDef, Vec<SavedArg>),
    Alias(SavedAliasKind, Vec<SavedArg>),
    Bound(SavedBoundIndex, SavedBoundTy),
    Placeholder(u32, SavedBoundTy),
    Error,
}

/// An alias type's kind, and the alias it is of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedAliasKind {
    Projection(TypeAliasId),
    Inherent(TypeAliasId),
    Free(TypeAliasId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedBoundIndex {
    Bound(u32),
    Canonical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedBoundTy {
    var: u32,
    /// What it is a parameter of, if it is one.
    param: Option<SavedDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedBoundRegion {
    var: u32,
    kind: SavedBoundRegionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedBoundRegionKind {
    Anon,
    NamedForPrinting,
    Named(SavedDef),
    ClosureEnv,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedArg {
    Ty(SavedTy),
    Region(SavedRegion),
    Const(SavedConst),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedRegion {
    EarlyParam(LifetimeParamId, u32),
    Bound(SavedBoundIndex, SavedBoundRegion),
    LateParam(SavedDef, SavedBoundRegion),
    Placeholder(u32, SavedBoundRegion),
    Static,
    Erased,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedConst {
    Param(ConstParamId, u32),
    Bound(SavedBoundIndex, u32),
    Placeholder(u32, u32),
    Expr,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedMutability {
    Not,
    Mut,
}

impl SavedMutability {
    fn of(mutability: Mutability) -> Self {
        match mutability {
            Mutability::Not => Self::Not,
            Mutability::Mut => Self::Mut,
        }
    }

    fn to(self) -> Mutability {
        match self {
            Self::Not => Mutability::Not,
            Self::Mut => Mutability::Mut,
        }
    }
}

/// What is needed to build the types that have a marker field, which take an interner (an alias,
/// an unevaluated constant, an existential predicate) and use it for an assertion that is not made
/// here. It is of the database that is attached to the thread, which for a restore is an empty one
/// that nothing is asked of. Having one is the proof that a database is attached: the only way to
/// get one asks.
#[derive(Clone, Copy)]
pub(crate) struct RestoringInterner<'db>(DbInterner<'db>);

impl<'db> RestoringInterner<'db> {
    pub(crate) fn current() -> Option<Self> {
        is_db_attached().then(|| Self(DbInterner::conjure()))
    }
}

impl SavedTy {
    pub(crate) fn of(ty: Ty<'_>) -> Option<Self> {
        Some(match ty.kind() {
            TyKind::Bool => Self::Bool,
            TyKind::Char => Self::Char,
            TyKind::Str => Self::Str,
            TyKind::Never => Self::Never,
            TyKind::Int(it) => Self::Int(SavedInt::of(it)),
            TyKind::Uint(it) => Self::Uint(SavedUint::of(it)),
            TyKind::Float(it) => Self::Float(SavedFloat::of(it)),
            TyKind::Adt(def, args) => Self::Adt(def.to_saved(), SavedArg::all(args)?),
            TyKind::Array(ty, len) => {
                Self::Array(Box::new(Self::of(ty)?), Box::new(SavedConst::of(len)?))
            }
            TyKind::Slice(ty) => Self::Slice(Box::new(Self::of(ty)?)),
            TyKind::RawPtr(ty, m) => Self::RawPtr(Box::new(Self::of(ty)?), SavedMutability::of(m)),
            TyKind::Ref(region, ty, m) => Self::Ref(
                Box::new(SavedRegion::of(region)?),
                Box::new(Self::of(ty)?),
                SavedMutability::of(m),
            ),
            TyKind::Tuple(tys) => Self::Tuple(
                tys.as_slice().iter().map(|&ty| Self::of(ty)).collect::<Option<Vec<_>>>()?,
            ),
            TyKind::Param(ParamTy { id, index }) => Self::Param(id, index),
            TyKind::Foreign(TypeAliasIdWrapper(id)) => Self::Foreign(id),
            TyKind::FnDef(CallableIdWrapper(id), args) => {
                Self::FnDef(SavedDef::new(&CallableIdWrapper(id).into())?, SavedArg::all(args)?)
            }
            TyKind::Alias(alias) => {
                let kind = match alias.kind {
                    AliasTyKind::Projection { def_id } => SavedAliasKind::Projection(def_id.0),
                    AliasTyKind::Inherent { def_id } => SavedAliasKind::Inherent(def_id.0),
                    AliasTyKind::Free { def_id } => SavedAliasKind::Free(def_id.0),
                    AliasTyKind::Opaque { .. } => return None,
                };
                Self::Alias(kind, SavedArg::all(alias.args)?)
            }
            TyKind::Bound(index, bound) => {
                Self::Bound(SavedBoundIndex::of(index), SavedBoundTy::of(&bound)?)
            }
            TyKind::Placeholder(placeholder) => Self::Placeholder(
                placeholder.universe.as_u32(),
                SavedBoundTy::of(&placeholder.bound)?,
            ),
            TyKind::Error(_) => Self::Error,
            _ => return None,
        })
    }

    pub(crate) fn to<'db>(&self, i: RestoringInterner<'db>) -> Ty<'db> {
        Ty::new_without_interner(match self {
            Self::Bool => TyKind::Bool,
            Self::Char => TyKind::Char,
            Self::Str => TyKind::Str,
            Self::Never => TyKind::Never,
            Self::Int(it) => TyKind::Int(it.to()),
            Self::Uint(it) => TyKind::Uint(it.to()),
            Self::Float(it) => TyKind::Float(it.to()),
            Self::Adt(def, args) => TyKind::Adt(AdtDef::from_saved(*def), SavedArg::args(args, i)),
            Self::Array(ty, len) => TyKind::Array(ty.to(i), len.to(i)),
            Self::Slice(ty) => TyKind::Slice(ty.to(i)),
            Self::RawPtr(ty, m) => TyKind::RawPtr(ty.to(i), m.to()),
            Self::Ref(region, ty, m) => TyKind::Ref(region.to(i), ty.to(i), m.to()),
            Self::Tuple(tys) => {
                let tys: Vec<Ty<'db>> = tys.iter().map(|ty| ty.to(i)).collect();
                TyKind::Tuple(Tys::new_from_slice(&tys))
            }
            Self::Param(id, index) => TyKind::Param(ParamTy { id: *id, index: *index }),
            Self::Foreign(id) => TyKind::Foreign(TypeAliasIdWrapper(*id)),
            Self::FnDef(def, args) => TyKind::FnDef(
                CallableIdWrapper::try_from(def.to()).expect("a function or a constructor"),
                SavedArg::args(args, i),
            ),
            Self::Alias(kind, args) => {
                let kind = match *kind {
                    SavedAliasKind::Projection(id) => {
                        AliasTyKind::Projection { def_id: TraitAssocTyId(id) }
                    }
                    SavedAliasKind::Inherent(id) => {
                        AliasTyKind::Inherent { def_id: InherentAssocTyId(id) }
                    }
                    SavedAliasKind::Free(id) => AliasTyKind::Free { def_id: FreeTyAliasId(id) },
                };
                TyKind::Alias(AliasTy::new_from_args(i.0, kind, SavedArg::args(args, i)))
            }
            Self::Bound(index, bound) => TyKind::Bound(index.to(), bound.to()),
            Self::Placeholder(universe, bound) => TyKind::Placeholder(PlaceholderType::new(
                UniverseIndex::from_u32(*universe),
                bound.to(),
            )),
            Self::Error => TyKind::Error(ErrorGuaranteed),
        })
    }
}

impl SavedBoundIndex {
    fn of(index: BoundVarIndexKind) -> Self {
        match index {
            BoundVarIndexKind::Bound(debruijn) => Self::Bound(debruijn.as_u32()),
            BoundVarIndexKind::Canonical => Self::Canonical,
        }
    }

    fn to(self) -> BoundVarIndexKind {
        match self {
            Self::Bound(debruijn) => BoundVarIndexKind::Bound(DebruijnIndex::from_u32(debruijn)),
            Self::Canonical => BoundVarIndexKind::Canonical,
        }
    }
}

impl SavedBoundTy {
    fn of(bound: &BoundTy<DbInterner<'_>>) -> Option<Self> {
        let param = match bound.kind {
            BoundTyKind::Anon => None,
            BoundTyKind::Param(def) => Some(SavedDef::new(&def)?),
        };
        Some(Self { var: bound.var.as_u32(), param })
    }

    fn to<'db>(&self) -> BoundTy<DbInterner<'db>> {
        let kind = match &self.param {
            None => BoundTyKind::Anon,
            Some(def) => BoundTyKind::Param(def.to()),
        };
        BoundTy { var: BoundVar::from_u32(self.var), kind }
    }
}

impl SavedBoundRegion {
    fn of(bound: &BoundRegion<DbInterner<'_>>) -> Option<Self> {
        let kind = match bound.kind {
            BoundRegionKind::Anon => SavedBoundRegionKind::Anon,
            BoundRegionKind::NamedForPrinting(_) => SavedBoundRegionKind::NamedForPrinting,
            BoundRegionKind::Named(def) => SavedBoundRegionKind::Named(SavedDef::new(&def)?),
            BoundRegionKind::ClosureEnv => SavedBoundRegionKind::ClosureEnv,
        };
        Some(Self { var: bound.var.as_u32(), kind })
    }

    fn to<'db>(&self) -> BoundRegion<DbInterner<'db>> {
        let kind = match &self.kind {
            SavedBoundRegionKind::Anon => BoundRegionKind::Anon,
            SavedBoundRegionKind::NamedForPrinting => BoundRegionKind::NamedForPrinting(Symbol),
            SavedBoundRegionKind::Named(def) => BoundRegionKind::Named(def.to()),
            SavedBoundRegionKind::ClosureEnv => BoundRegionKind::ClosureEnv,
        };
        BoundRegion { var: BoundVar::from_u32(self.var), kind }
    }
}

impl SavedArg {
    fn all(args: GenericArgs<'_>) -> Option<Vec<Self>> {
        args.iter().map(Self::of).collect()
    }

    fn args<'db>(args: &[Self], i: RestoringInterner<'db>) -> GenericArgs<'db> {
        let args: Vec<GenericArg<'db>> = args.iter().map(|arg| arg.to(i)).collect();
        GenericArgs::new_from_slice(&args)
    }

    fn of(arg: GenericArg<'_>) -> Option<Self> {
        Some(match arg.kind() {
            GenericArgKind::Type(ty) => Self::Ty(SavedTy::of(ty)?),
            GenericArgKind::Lifetime(region) => Self::Region(SavedRegion::of(region)?),
            GenericArgKind::Const(konst) => Self::Const(SavedConst::of(konst)?),
        })
    }

    fn to<'db>(&self, i: RestoringInterner<'db>) -> GenericArg<'db> {
        match self {
            Self::Ty(ty) => ty.to(i).into(),
            Self::Region(region) => region.to(i).into(),
            Self::Const(konst) => konst.to(i).into(),
        }
    }
}

impl SavedRegion {
    fn of(region: Region<'_>) -> Option<Self> {
        Some(match region.kind() {
            RegionKind::ReEarlyParam(EarlyParamRegion { id, index }) => Self::EarlyParam(id, index),
            RegionKind::ReBound(index, bound) => {
                Self::Bound(SavedBoundIndex::of(index), SavedBoundRegion::of(&bound)?)
            }
            RegionKind::ReLateParam(LateParamRegion { scope, bound_region }) => {
                Self::LateParam(SavedDef::new(&scope)?, SavedBoundRegion::of(&bound_region)?)
            }
            RegionKind::RePlaceholder(placeholder) => Self::Placeholder(
                placeholder.universe.as_u32(),
                SavedBoundRegion::of(&placeholder.bound)?,
            ),
            RegionKind::ReStatic => Self::Static,
            RegionKind::ReErased => Self::Erased,
            RegionKind::ReError(_) => Self::Error,
            _ => return None,
        })
    }

    fn to<'db>(&self, _: RestoringInterner<'db>) -> Region<'db> {
        Region::new_without_interner(match self {
            Self::EarlyParam(id, index) => {
                RegionKind::ReEarlyParam(EarlyParamRegion { id: *id, index: *index })
            }
            Self::Bound(index, bound) => RegionKind::ReBound(index.to(), bound.to()),
            Self::LateParam(scope, bound_region) => RegionKind::ReLateParam(LateParamRegion {
                scope: scope.to(),
                bound_region: bound_region.to(),
            }),
            Self::Placeholder(universe, bound) => RegionKind::RePlaceholder(
                PlaceholderRegion::new(UniverseIndex::from_u32(*universe), bound.to()),
            ),
            Self::Static => RegionKind::ReStatic,
            Self::Erased => RegionKind::ReErased,
            Self::Error => RegionKind::ReError(ErrorGuaranteed),
        })
    }
}

impl SavedConst {
    fn of(konst: Const<'_>) -> Option<Self> {
        Some(match konst.kind() {
            ConstKind::Param(ParamConst { id, index }) => Self::Param(id, index),
            ConstKind::Bound(index, bound) => {
                Self::Bound(SavedBoundIndex::of(index), bound.var.as_u32())
            }
            ConstKind::Placeholder(placeholder) => {
                Self::Placeholder(placeholder.universe.as_u32(), placeholder.bound.var.as_u32())
            }
            ConstKind::Expr(_) => Self::Expr,
            ConstKind::Error(_) => Self::Error,
            _ => return None,
        })
    }

    fn to<'db>(&self, _: RestoringInterner<'db>) -> Const<'db> {
        Const::new_without_interner(match self {
            Self::Param(id, index) => ConstKind::Param(ParamConst { id: *id, index: *index }),
            Self::Bound(index, var) => {
                ConstKind::Bound(index.to(), BoundConst::new(BoundVar::from_u32(*var)))
            }
            Self::Placeholder(universe, var) => ConstKind::Placeholder(PlaceholderConst::new(
                UniverseIndex::from_u32(*universe),
                BoundConst::new(BoundVar::from_u32(*var)),
            )),
            Self::Expr => ConstKind::Expr(ExprConst),
            Self::Error => ConstKind::Error(ErrorGuaranteed),
        })
    }
}

impl Serialize for StoredTy {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match SavedTy::of(self.as_ref()) {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the type {:?} holds what the process numbered, and cannot be saved",
                self.as_ref()
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for StoredTy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = SavedTy::deserialize(deserializer)?;
        let interner = RestoringInterner::current().ok_or_else(|| {
            serde::de::Error::custom("a type is restored with a database attached, and none is")
        })?;
        Ok(saved.to(interner).store())
    }
}
