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

use hir_def::{
    CallableDefId, ConstId, ConstParamId, EnumVariantId, FunctionId, GenericDefId, LifetimeParamId,
    StaticId, StructId, TraitId, TypeAliasId, TypeParamId,
};
use macros::SerializeIndexed;
use rustc_abi::{ExternAbi, Size};
use rustc_type_ir::{
    BoundConst, BoundRegion, BoundRegionKind, BoundTy, BoundTyKind, BoundVar, BoundVarIndexKind,
    DebruijnIndex, FnSigTys, PredicatePolarity, UniverseIndex,
    inherent::{IntoKind, SliceLike},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    ImplTraitId,
    db::{
        AnonConstId, GeneralConstId, HirDatabase, InternedClosureId, InternedCoroutineClosureId,
        InternedCoroutineId, InternedOpaqueTyId,
    },
    method_resolution::saved::{SavedDef, SavedFloat, SavedInt, SavedUint},
    next_solver::{
        AdtDef, AliasTy, AliasTyKind, Binder, BoundExistentialPredicates, BoundVarKinds,
        BoundVariableKind, CallableIdWrapper, ClosureIdWrapper, Const, ConstKind, Consts,
        CoroutineClosureIdWrapper, CoroutineIdWrapper, DbInterner, EarlyParamRegion,
        ErrorGuaranteed, ExistentialPredicate, ExistentialProjection, ExistentialTraitRef,
        ExprConst, FnHeader, FnSigKind, FreeTyAliasId, GeneralConstIdWrapper, GenericArg,
        GenericArgKind, GenericArgs, InherentAssocTyId, LateParamRegion, Mutability,
        OpaqueTyIdWrapper, ParamConst, ParamTy, PatList, Pattern, PatternKind, PlaceholderConst,
        PlaceholderRegion, PlaceholderType, Region, RegionKind, SavedAdtDef, ScalarInt, Symbol,
        Term, TermId, TermKind, TraitAssocTermId, TraitAssocTyId, TraitIdWrapper, Ty, TyKind,
        TypeAliasIdWrapper, Tys, UnevaluatedConst, ValTreeKind, ValueConst, abi::Safety,
        is_db_attached,
    },
};

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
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
    FnDef(SavedCallable, Vec<SavedArg>),
    Alias(SavedAliasKind, Vec<SavedArg>),
    Bound(SavedBoundIndex, SavedBoundTy),
    Placeholder(u32, SavedBoundTy),
    FnPtr(SavedFnPtr),
    Closure(SavedClosureId, Vec<SavedArg>),
    CoroutineClosure(SavedCoroutineClosureId, Vec<SavedArg>),
    Coroutine(SavedCoroutineId, Vec<SavedArg>),
    CoroutineWitness(SavedCoroutineId, Vec<SavedArg>),
    Dynamic(Vec<SavedExistential>, Box<SavedRegion>),
    Pat(Box<SavedTy>, SavedPattern),
    UnsafeBinder(Vec<SavedBoundVar>, Box<SavedTy>),
    Error,
    /// A type that is a row of the table of the file (see [`salsa::rows`]): the bytes of the row are a `SavedTy`, whose own
    /// parts that are big are rows too. A type that is in many values is in the file once.
    #[serde(rename = "R")]
    Row(u32),
}

/// The fewest bytes that a type takes for it to be a row: a row is named by about as much as the smallest types are written in.
const MIN_ROW_BYTES: usize = 16;

/// A function pointer: the variables it binds, the types of its inputs and then its output, and
/// how it is called.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedFnPtr {
    vars: Vec<SavedBoundVar>,
    inputs_and_output: Vec<SavedTy>,
    kind: SavedFnSigKind,
}

/// How a function is called: its ABI, whether it is safe to call, and whether it is variadic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedFnSigKind {
    abi: SavedAbi,
    safety: SavedSafety,
    variadic: SavedVariadic,
}

impl SavedFnSigKind {
    fn of(kind: FnSigKind<'_>) -> Self {
        Self {
            abi: SavedAbi(kind.abi().as_packed()),
            safety: SavedSafety::of(kind.safety()),
            variadic: SavedVariadic::of(kind.c_variadic()),
        }
    }

    fn to<'db>(self) -> FnSigKind<'db> {
        FnSigKind::new(ExternAbi::from_packed(self.abi.0), self.safety.to(), self.variadic.to())
    }
}

/// How `rustc_abi` numbers an ABI. It is an index into its list and not its name, so a saved
/// database is read by the version of the crate that wrote it, as it is by the version of
/// rust-analyzer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedAbi(u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedSafety {
    Safe,
    Unsafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedVariadic {
    No,
    Yes,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedBoundVar {
    Ty(Option<SavedDef>),
    Region(SavedBoundRegionKind),
    Const,
}

/// One predicate of a trait object, with the variables it binds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedExistential {
    vars: Vec<SavedBoundVar>,
    predicate: SavedExistentialPredicate,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedExistentialPredicate {
    Trait(TraitId, Vec<SavedArg>),
    Projection(TermId, Vec<SavedArg>, SavedTerm),
    AutoTrait(TraitId),
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedTerm {
    Ty(SavedTy),
    Const(SavedConst),
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedPattern {
    Range(Box<SavedConst>, Box<SavedConst>),
    Or(Vec<SavedPattern>),
    NotNull,
}

/// What a function definition type is of: a function, or the constructor of a struct or of an enum variant, and nothing else
/// (which is why it is not a [`SavedDef`], that has the kinds of definition that a function is not).
#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedCallable {
    Function(FunctionId),
    CtorStruct(StructId),
    CtorEnum(EnumVariantId),
}

impl SavedCallable {
    fn of(id: CallableDefId) -> Self {
        match id {
            CallableDefId::FunctionId(id) => Self::Function(id),
            CallableDefId::StructId(id) => Self::CtorStruct(id),
            CallableDefId::EnumVariantId(id) => Self::CtorEnum(id),
        }
    }

    fn to(self) -> CallableDefId {
        match self {
            Self::Function(id) => CallableDefId::FunctionId(id),
            Self::CtorStruct(id) => CallableDefId::StructId(id),
            Self::CtorEnum(id) => CallableDefId::EnumVariantId(id),
        }
    }
}

/// An alias type's kind, and the alias it is of.
#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedAliasKind {
    Projection(TypeAliasId),
    Inherent(TypeAliasId),
    Free(TypeAliasId),
    Opaque(SavedOpaqueTyId),
}

impl SavedAliasKind {
    /// The definition that the alias is in.
    fn definition(&self, db: &dyn HirDatabase) -> GenericDefId {
        match self {
            Self::Projection(id) | Self::Inherent(id) | Self::Free(id) => (*id).into(),
            Self::Opaque(id) => match id.to().loc(db) {
                ImplTraitId::ReturnTypeImplTrait(function, _) => function.into(),
                ImplTraitId::TypeAliasImplTrait(alias, _) => alias.into(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedBoundRegionKind {
    Anon,
    NamedForPrinting,
    Named(SavedDef),
    ClosureEnv,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedArg {
    Ty(SavedTy),
    Region(SavedRegion),
    Const(SavedConst),
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedRegion {
    EarlyParam(LifetimeParamId, u32),
    Bound(SavedBoundIndex, SavedBoundRegion),
    LateParam(SavedDef, SavedBoundRegion),
    Placeholder(u32, SavedBoundRegion),
    Static,
    Erased,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedConst {
    Param(ConstParamId, u32),
    Bound(SavedBoundIndex, u32),
    Placeholder(u32, u32),
    Expr,
    Value(Box<SavedTy>, SavedValTree),
    Unevaluated(SavedGeneralConst, Vec<SavedArg>),
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedValTree {
    Leaf(SavedScalar),
    Branch(Vec<SavedConst>),
}

/// The bytes of a scalar, and how many of them are its: as it is written.
#[derive(Serialize, Deserialize)]
struct ScalarBytes {
    bits: u128,
    size: u64,
}

/// A scalar. What is read is checked to be one (its bytes fit in its size), so there is no scalar here that is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ScalarBytes", into = "ScalarBytes")]
pub(crate) struct SavedScalar(ScalarInt);

impl From<SavedScalar> for ScalarBytes {
    fn from(scalar: SavedScalar) -> Self {
        Self { bits: scalar.0.to_bits_unchecked(), size: scalar.0.size().bytes() }
    }
}

impl TryFrom<ScalarBytes> for SavedScalar {
    type Error = &'static str;

    fn try_from(bytes: ScalarBytes) -> Result<Self, Self::Error> {
        ScalarInt::try_from_uint(bytes.bits, Size::from_bytes(bytes.size))
            .map(Self)
            .ok_or("the bytes of a saved scalar do not fit in its size")
    }
}

/// The constants that an unevaluated one can be of, and that have an id that is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedGeneralConst {
    Const(ConstId),
    Static(StaticId),
    Anon(SavedAnonConstId),
}

/// A salsa id that the solver numbers, as it is saved: the number, which is the same in the process
/// that restores it, because the interned values it is the number of are saved with it. One type
/// for each kind of id, so that a number is only turned back into the kind that it was made from.
macro_rules! saved_solver_id {
    ($saved:ident, $id:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(transparent)]
        pub(crate) struct $saved(salsa::Id);

        impl $saved {
            fn of(id: $id<'_>) -> Self {
                Self(salsa::plumbing::AsId::as_id(&id))
            }

            fn to<'db>(self) -> $id<'db> {
                salsa::plumbing::FromId::from_id(self.0)
            }
        }
    };
}

saved_solver_id!(SavedClosureId, InternedClosureId);
saved_solver_id!(SavedCoroutineId, InternedCoroutineId);
saved_solver_id!(SavedCoroutineClosureId, InternedCoroutineClosureId);
saved_solver_id!(SavedOpaqueTyId, InternedOpaqueTyId);
saved_solver_id!(SavedAnonConstId, AnonConstId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedMutability {
    Not,
    Mut,
}

/// For the fields of the types of this crate that hold a type of `rustc`, which has no serde: the
/// field is saved as the type of this module that mirrors it (`#[serde(with = "..")]`).
macro_rules! serde_through {
    ($module:ident: $type:ty as $saved:ident) => {
        pub(crate) mod $module {
            use super::*;

            pub(crate) fn serialize<S: Serializer>(
                value: &$type,
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                $saved::of(*value).serialize(serializer)
            }

            pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
                deserializer: D,
            ) -> Result<$type, D::Error> {
                Ok($saved::deserialize(deserializer)?.to())
            }
        }
    };
}

serde_through!(mutability: Mutability as SavedMutability);
serde_through!(safety: Safety as SavedSafety);
serde_through!(polarity: PredicatePolarity as SavedPolarity);
serde_through!(fn_sig_kind: FnSigKind<'static> as SavedFnSigKind);

impl SavedMutability {
    pub(crate) fn of(mutability: Mutability) -> Self {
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
/// that nothing is asked of.
///
/// It is only given to the closure of [`Self::scope`], which is for every `'db`: what is built with it
/// is of a lifetime that the closure cannot name, so it can leave as a stored value (which has none)
/// and in no other form.
/// A saved type names a row that the table of the file it is read from does not have (or has, but not as a type): the file
/// is not whole.
///
/// The location is the place where the row was found missing, as a `#[track_caller]` constructor records it (the
/// accumulators of the database do the same: [`salsa::AccumulatorReadError`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingRow {
    row: u32,
    location: &'static std::panic::Location<'static>,
}

impl MissingRow {
    #[track_caller]
    fn new(row: u32) -> Self {
        Self { row, location: std::panic::Location::caller() }
    }

    /// The number of the row in the table of the file.
    pub fn row(&self) -> u32 {
        self.row
    }

    /// Where the row was found to be missing.
    pub fn location(&self) -> &'static std::panic::Location<'static> {
        self.location
    }
}

impl std::fmt::Display for MissingRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "row {} of a saved type is not a type in the table of the file, at {}",
            self.row, self.location
        )
    }
}

impl std::error::Error for MissingRow {}

/// Why a type could not be restored from bytes: they are not a saved type, or a row that they name is missing.
#[derive(Debug)]
#[non_exhaustive]
pub enum RestoreError {
    Decode(rmp_serde::decode::Error),
    MissingRow(MissingRow),
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "the bytes are not a saved type: {error}"),
            Self::MissingRow(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RestoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            Self::MissingRow(error) => Some(error),
        }
    }
}

/// What restoring a saved value gives: the value, or the row that the file is missing.
type Restore<T> = Result<T, MissingRow>;

#[derive(Clone, Copy)]
pub(crate) struct RestoringInterner<'db>(&'db dyn HirDatabase);

impl<'db> RestoringInterner<'db> {
    /// The evidence that no collection runs for `'db`: a database is borrowed for it.
    fn uncollected(self) -> salsa::Uncollected<'db> {
        salsa::Uncollected::of_database(self.0)
    }
}

impl<'db> super::Uncollects<'db> for RestoringInterner<'db> {
    fn uncollected(self) -> salsa::Uncollected<'db> {
        RestoringInterner::uncollected(self)
    }
}

impl RestoringInterner<'_> {
    /// Runs `f` with the interner to restore with, or gives `None` when no database is attached.
    pub(crate) fn scope<R>(f: impl for<'db> FnOnce(RestoringInterner<'db>) -> R) -> Option<R> {
        is_db_attached().then(|| crate::with_attached_db(|db| f(RestoringInterner(db))))
    }

    /// As [`Self::scope`], with the error that a deserializer gives when there is no database.
    pub(crate) fn scope_or_error<R, E: serde::de::Error>(
        f: impl for<'db> FnOnce(RestoringInterner<'db>) -> Restore<R>,
    ) -> Result<R, E> {
        Self::scope(f)
            .ok_or_else(|| E::custom("a type is restored with a database attached, and none is"))?
            .map_err(E::custom)
    }
}

impl SavedTy {
    /// The type as it is saved: where rows are made (a value that is a memo's is being saved) a type that takes enough bytes is a row,
    /// and what holds it is its number.
    pub(crate) fn of(ty: Ty<'_>) -> Option<Self> {
        let address = ty.interned.as_raw().addr();
        match salsa::rows::known::<Ty<'static>>(address) {
            salsa::rows::Known::Row(row) => return Some(Self::Row(row.get())),
            salsa::rows::Known::Inline | salsa::rows::Known::NoRows => return Self::shallow(ty),
            salsa::rows::Known::Unknown => {}
        }
        let saved = Self::shallow(ty)?;
        let row = rmp_serde::to_vec(&saved)
            .ok()
            .filter(|bytes| bytes.len() >= MIN_ROW_BYTES)
            .and_then(|bytes| salsa::rows::intern(&bytes));
        salsa::rows::remember::<Ty<'static>>(address, row);
        Some(row.map_or(saved, |row| Self::Row(row.get())))
    }

    /// The type as a tree of one level: its parts are what [`Self::of`] makes of them.
    fn shallow(ty: Ty<'_>) -> Option<Self> {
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
                Self::FnDef(SavedCallable::of(id), SavedArg::all(args)?)
            }
            TyKind::Alias(alias) => {
                let kind = match alias.kind {
                    AliasTyKind::Projection { def_id } => SavedAliasKind::Projection(def_id.0),
                    AliasTyKind::Inherent { def_id } => SavedAliasKind::Inherent(def_id.0),
                    AliasTyKind::Free { def_id } => SavedAliasKind::Free(def_id.0),
                    AliasTyKind::Opaque { def_id } => {
                        SavedAliasKind::Opaque(SavedOpaqueTyId::of(def_id.0))
                    }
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
            TyKind::FnPtr(sig, header) => Self::FnPtr(SavedFnPtr {
                vars: SavedBoundVar::all(sig.bound_vars())?,
                inputs_and_output: sig
                    .skip_binder()
                    .inputs_and_output
                    .as_slice()
                    .iter()
                    .map(|&ty| Self::of(ty))
                    .collect::<Option<Vec<_>>>()?,
                kind: SavedFnSigKind::of(header.fn_sig_kind),
            }),
            TyKind::Dynamic(predicates, region) => Self::Dynamic(
                predicates
                    .as_slice()
                    .iter()
                    .map(SavedExistential::of)
                    .collect::<Option<Vec<_>>>()?,
                Box::new(SavedRegion::of(region)?),
            ),
            TyKind::Pat(ty, pattern) => {
                Self::Pat(Box::new(Self::of(ty)?), SavedPattern::of(pattern)?)
            }
            TyKind::UnsafeBinder(inner) => {
                let inner: Binder<'_, Ty<'_>> = inner.into();
                Self::UnsafeBinder(
                    SavedBoundVar::all(inner.bound_vars())?,
                    Box::new(Self::of(inner.skip_binder())?),
                )
            }
            TyKind::Error(_) => Self::Error,
            TyKind::Closure(id, args) => {
                Self::Closure(SavedClosureId::of(id.0), SavedArg::all(args)?)
            }
            TyKind::CoroutineClosure(id, args) => {
                Self::CoroutineClosure(SavedCoroutineClosureId::of(id.0), SavedArg::all(args)?)
            }
            TyKind::Coroutine(id, args) => {
                Self::Coroutine(SavedCoroutineId::of(id.0), SavedArg::all(args)?)
            }
            TyKind::CoroutineWitness(id, args) => {
                Self::CoroutineWitness(SavedCoroutineId::of(id.0), SavedArg::all(args)?)
            }
            TyKind::Infer(_) => return None,
        })
    }

    pub(crate) fn to<'db>(&self, i: RestoringInterner<'db>) -> Restore<Ty<'db>> {
        Ok(Ty::new_uncollected(
            i.uncollected(),
            match self {
                Self::Row(row) => {
                    // Made once for the database: a type that a thousand values name is built the first time and is the same type after.
                    // What the table of rows keeps is outside what the walk finds, so it is kept for good: it is bounded by the rows of the file.
                    let ty = salsa::rows::cached(salsa::rows::RowId::new(*row), |bytes| {
                        let saved: SavedTy = rmp_serde::from_slice(bytes).ok()?;
                        RestoringInterner::scope(|i| saved.to(i).ok().map(Ty::leak)).flatten()
                    })
                    .ok_or_else(|| MissingRow::new(*row))?;
                    return Ok(ty.alive(salsa::Uncollected::of_database(i.0)));
                }
                Self::Bool => TyKind::Bool,
                Self::Char => TyKind::Char,
                Self::Str => TyKind::Str,
                Self::Never => TyKind::Never,
                Self::Int(it) => TyKind::Int(it.to()),
                Self::Uint(it) => TyKind::Uint(it.to()),
                Self::Float(it) => TyKind::Float(it.to()),
                Self::Adt(def, args) => {
                    TyKind::Adt(AdtDef::from_saved(*def), SavedArg::args(args, i)?)
                }
                Self::Array(ty, len) => TyKind::Array(ty.to(i)?, len.to(i)?),
                Self::Slice(ty) => TyKind::Slice(ty.to(i)?),
                Self::RawPtr(ty, m) => TyKind::RawPtr(ty.to(i)?, m.to()),
                Self::Ref(region, ty, m) => TyKind::Ref(region.to(i), ty.to(i)?, m.to()),
                Self::Tuple(tys) => {
                    let tys = tys.iter().map(|ty| ty.to(i)).collect::<Restore<Vec<Ty<'db>>>>()?;
                    TyKind::Tuple(Tys::new_from_slice(i, &tys))
                }
                Self::Param(id, index) => TyKind::Param(ParamTy { id: *id, index: *index }),
                Self::Foreign(id) => TyKind::Foreign(TypeAliasIdWrapper(*id)),
                Self::FnDef(def, args) => {
                    TyKind::FnDef(CallableIdWrapper(def.to()), SavedArg::args(args, i)?)
                }
                Self::Alias(saved_kind, args) => {
                    let kind = match *saved_kind {
                        SavedAliasKind::Projection(id) => {
                            AliasTyKind::Projection { def_id: TraitAssocTyId(id) }
                        }
                        SavedAliasKind::Inherent(id) => {
                            AliasTyKind::Inherent { def_id: InherentAssocTyId(id) }
                        }
                        SavedAliasKind::Free(id) => AliasTyKind::Free { def_id: FreeTyAliasId(id) },
                        SavedAliasKind::Opaque(id) => {
                            AliasTyKind::Opaque { def_id: OpaqueTyIdWrapper(id.to()) }
                        }
                    };
                    let interner = DbInterner::for_definition(i.0, saved_kind.definition(i.0));
                    TyKind::Alias(AliasTy::new_from_args(interner, kind, SavedArg::args(args, i)?))
                }
                Self::Bound(index, bound) => TyKind::Bound(index.to(), bound.to()),
                Self::Placeholder(universe, bound) => TyKind::Placeholder(PlaceholderType::new(
                    UniverseIndex::from_u32(*universe),
                    bound.to(),
                )),
                Self::Closure(id, args) => {
                    TyKind::Closure(ClosureIdWrapper(id.to()), SavedArg::args(args, i)?)
                }
                Self::CoroutineClosure(id, args) => TyKind::CoroutineClosure(
                    CoroutineClosureIdWrapper(id.to()),
                    SavedArg::args(args, i)?,
                ),
                Self::Coroutine(id, args) => {
                    TyKind::Coroutine(CoroutineIdWrapper(id.to()), SavedArg::args(args, i)?)
                }
                Self::CoroutineWitness(id, args) => {
                    TyKind::CoroutineWitness(CoroutineIdWrapper(id.to()), SavedArg::args(args, i)?)
                }
                Self::FnPtr(sig) => {
                    let tys = sig
                        .inputs_and_output
                        .iter()
                        .map(|ty| ty.to(i))
                        .collect::<Restore<Vec<Ty<'db>>>>()?;
                    TyKind::FnPtr(
                        Binder::bind_with_vars(
                            FnSigTys { inputs_and_output: Tys::new_from_slice(i, &tys) },
                            SavedBoundVar::vars(&sig.vars, i),
                        ),
                        FnHeader { fn_sig_kind: sig.kind.to() },
                    )
                }
                Self::Dynamic(predicates, region) => {
                    let predicates =
                        predicates.iter().map(|it| it.to(i)).collect::<Restore<Vec<_>>>()?;
                    TyKind::Dynamic(
                        BoundExistentialPredicates::new_from_slice(i, &predicates),
                        region.to(i),
                    )
                }
                Self::Pat(ty, pattern) => TyKind::Pat(ty.to(i)?, pattern.to(i)?),
                Self::UnsafeBinder(vars, ty) => TyKind::UnsafeBinder(
                    Binder::bind_with_vars(ty.to(i)?, SavedBoundVar::vars(vars, i)).into(),
                ),
                Self::Error => TyKind::Error(ErrorGuaranteed),
            },
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, SerializeIndexed, Deserialize)]
pub(crate) enum SavedPolarity {
    Positive,
    Negative,
}

impl SavedPolarity {
    fn of(polarity: PredicatePolarity) -> Self {
        match polarity {
            PredicatePolarity::Positive => Self::Positive,
            PredicatePolarity::Negative => Self::Negative,
        }
    }

    fn to(self) -> PredicatePolarity {
        match self {
            Self::Positive => PredicatePolarity::Positive,
            Self::Negative => PredicatePolarity::Negative,
        }
    }
}

impl SavedSafety {
    fn of(safety: Safety) -> Self {
        match safety {
            Safety::Safe => Self::Safe,
            Safety::Unsafe => Self::Unsafe,
        }
    }

    fn to(self) -> Safety {
        match self {
            Self::Safe => Safety::Safe,
            Self::Unsafe => Safety::Unsafe,
        }
    }
}

impl SavedVariadic {
    fn of(variadic: bool) -> Self {
        if variadic { Self::Yes } else { Self::No }
    }

    fn to(self) -> bool {
        matches!(self, Self::Yes)
    }
}

impl SavedBoundVar {
    fn all(vars: BoundVarKinds<'_>) -> Option<Vec<Self>> {
        vars.as_slice().iter().map(Self::of).collect()
    }

    fn vars<'db>(vars: &[Self], i: RestoringInterner<'db>) -> BoundVarKinds<'db> {
        let vars: Vec<BoundVariableKind<'db>> = vars.iter().map(Self::to).collect();
        BoundVarKinds::new_from_slice(i, &vars)
    }

    fn of(var: &BoundVariableKind<'_>) -> Option<Self> {
        Some(match *var {
            BoundVariableKind::Ty(BoundTyKind::Anon) => Self::Ty(None),
            BoundVariableKind::Ty(BoundTyKind::Param(def)) => Self::Ty(Some(SavedDef::new(&def)?)),
            BoundVariableKind::Region(kind) => Self::Region(SavedBoundRegionKind::of(kind)?),
            BoundVariableKind::Const => Self::Const,
        })
    }

    fn to<'db>(&self) -> BoundVariableKind<'db> {
        match self {
            Self::Ty(None) => BoundVariableKind::Ty(BoundTyKind::Anon),
            Self::Ty(Some(def)) => BoundVariableKind::Ty(BoundTyKind::Param(def.to())),
            Self::Region(kind) => BoundVariableKind::Region(kind.to()),
            Self::Const => BoundVariableKind::Const,
        }
    }
}

impl SavedExistential {
    fn of(predicate: &Binder<'_, ExistentialPredicate<'_>>) -> Option<Self> {
        let vars = SavedBoundVar::all(predicate.bound_vars())?;
        let predicate = match predicate.skip_binder() {
            ExistentialPredicate::Trait(it) => {
                SavedExistentialPredicate::Trait(it.def_id.0, SavedArg::all(it.args)?)
            }
            ExistentialPredicate::Projection(it) => SavedExistentialPredicate::Projection(
                it.def_id.0,
                SavedArg::all(it.args)?,
                SavedTerm::of(it.term)?,
            ),
            ExistentialPredicate::AutoTrait(it) => SavedExistentialPredicate::AutoTrait(it.0),
        };
        Some(Self { vars, predicate })
    }

    fn to<'db>(
        &self,
        i: RestoringInterner<'db>,
    ) -> Restore<Binder<'db, ExistentialPredicate<'db>>> {
        let predicate = match &self.predicate {
            SavedExistentialPredicate::Trait(id, args) => {
                ExistentialPredicate::Trait(ExistentialTraitRef::new_from_args(
                    DbInterner::for_definition(i.0, *id),
                    TraitIdWrapper(*id),
                    SavedArg::args(args, i)?,
                ))
            }
            SavedExistentialPredicate::Projection(id, args, term) => {
                ExistentialPredicate::Projection(ExistentialProjection::new_from_args(
                    DbInterner::for_definition(
                        i.0,
                        match *id {
                            TermId::TypeAliasId(id) => GenericDefId::from(id),
                            TermId::ConstId(id) => id.into(),
                        },
                    ),
                    TraitAssocTermId(*id),
                    SavedArg::args(args, i)?,
                    term.to(i)?,
                ))
            }
            SavedExistentialPredicate::AutoTrait(id) => {
                ExistentialPredicate::AutoTrait(TraitIdWrapper(*id))
            }
        };
        Ok(Binder::bind_with_vars(predicate, SavedBoundVar::vars(&self.vars, i)))
    }
}

impl SavedTerm {
    fn of(term: Term<'_>) -> Option<Self> {
        Some(match term.kind() {
            TermKind::Ty(ty) => Self::Ty(SavedTy::of(ty)?),
            TermKind::Const(konst) => Self::Const(SavedConst::of(konst)?),
        })
    }

    fn to<'db>(&self, i: RestoringInterner<'db>) -> Restore<Term<'db>> {
        Ok(match self {
            Self::Ty(ty) => ty.to(i)?.into(),
            Self::Const(konst) => konst.to(i)?.into(),
        })
    }
}

impl SavedPattern {
    fn of(pattern: Pattern<'_>) -> Option<Self> {
        Some(match *pattern.inner() {
            PatternKind::Range { start, end } => {
                Self::Range(Box::new(SavedConst::of(start)?), Box::new(SavedConst::of(end)?))
            }
            PatternKind::Or(patterns) => Self::Or(
                patterns.as_slice().iter().map(|&it| Self::of(it)).collect::<Option<Vec<_>>>()?,
            ),
            PatternKind::NotNull => Self::NotNull,
        })
    }

    fn to<'db>(&self, i: RestoringInterner<'db>) -> Restore<Pattern<'db>> {
        Ok(Pattern::new(
            i.uncollected(),
            match self {
                Self::Range(start, end) => {
                    PatternKind::Range { start: start.to(i)?, end: end.to(i)? }
                }
                Self::Or(patterns) => {
                    let patterns =
                        patterns.iter().map(|it| it.to(i)).collect::<Restore<Vec<_>>>()?;
                    PatternKind::Or(PatList::new_from_slice(i, &patterns))
                }
                Self::NotNull => PatternKind::NotNull,
            },
        ))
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

impl SavedBoundRegionKind {
    fn of(kind: BoundRegionKind<DbInterner<'_>>) -> Option<Self> {
        Some(match kind {
            BoundRegionKind::Anon => Self::Anon,
            BoundRegionKind::NamedForPrinting(_) => Self::NamedForPrinting,
            BoundRegionKind::Named(def) => Self::Named(SavedDef::new(&def)?),
            BoundRegionKind::ClosureEnv => Self::ClosureEnv,
        })
    }

    fn to<'db>(&self) -> BoundRegionKind<DbInterner<'db>> {
        match self {
            Self::Anon => BoundRegionKind::Anon,
            Self::NamedForPrinting => BoundRegionKind::NamedForPrinting(Symbol),
            Self::Named(def) => BoundRegionKind::Named(def.to()),
            Self::ClosureEnv => BoundRegionKind::ClosureEnv,
        }
    }
}

impl SavedBoundRegion {
    fn of(bound: &BoundRegion<DbInterner<'_>>) -> Option<Self> {
        Some(Self { var: bound.var.as_u32(), kind: SavedBoundRegionKind::of(bound.kind)? })
    }

    fn to<'db>(&self) -> BoundRegion<DbInterner<'db>> {
        BoundRegion { var: BoundVar::from_u32(self.var), kind: self.kind.to() }
    }
}

impl SavedArg {
    fn all(args: GenericArgs<'_>) -> Option<Vec<Self>> {
        args.iter().map(Self::of).collect()
    }

    fn args<'db>(args: &[Self], i: RestoringInterner<'db>) -> Restore<GenericArgs<'db>> {
        let args = args.iter().map(|arg| arg.to(i)).collect::<Restore<Vec<GenericArg<'db>>>>()?;
        Ok(GenericArgs::new_from_slice(i, &args))
    }

    fn of(arg: GenericArg<'_>) -> Option<Self> {
        Some(match arg.kind() {
            GenericArgKind::Type(ty) => Self::Ty(SavedTy::of(ty)?),
            GenericArgKind::Lifetime(region) => Self::Region(SavedRegion::of(region)?),
            GenericArgKind::Const(konst) => Self::Const(SavedConst::of(konst)?),
        })
    }

    fn to<'db>(&self, i: RestoringInterner<'db>) -> Restore<GenericArg<'db>> {
        Ok(match self {
            Self::Ty(ty) => ty.to(i)?.into(),
            Self::Region(region) => region.to(i).into(),
            Self::Const(konst) => konst.to(i)?.into(),
        })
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

    fn to<'db>(&self, i: RestoringInterner<'db>) -> Region<'db> {
        Region::new_uncollected(
            i.uncollected(),
            match self {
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
            },
        )
    }
}

impl SavedScalar {
    fn of(scalar: ScalarInt) -> Self {
        Self(scalar)
    }

    fn to(self) -> ScalarInt {
        self.0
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
            ConstKind::Value(value) => Self::Value(
                Box::new(SavedTy::of(value.ty)?),
                match value.value.inner() {
                    ValTreeKind::Leaf(scalar) => SavedValTree::Leaf(SavedScalar::of(*scalar)),
                    ValTreeKind::Branch(fields) => SavedValTree::Branch(
                        fields
                            .as_slice()
                            .iter()
                            .map(|&it| Self::of(it))
                            .collect::<Option<Vec<_>>>()?,
                    ),
                },
            ),
            ConstKind::Unevaluated(UnevaluatedConst { def: GeneralConstIdWrapper(def), args }) => {
                let def = match def {
                    GeneralConstId::ConstId(id) => SavedGeneralConst::Const(id),
                    GeneralConstId::StaticId(id) => SavedGeneralConst::Static(id),
                    GeneralConstId::AnonConstId(id) => {
                        SavedGeneralConst::Anon(SavedAnonConstId::of(id))
                    }
                };
                Self::Unevaluated(def, SavedArg::all(args)?)
            }
            ConstKind::Error(_) => Self::Error,
            ConstKind::Infer(_) => return None,
        })
    }

    fn to<'db>(&self, i: RestoringInterner<'db>) -> Restore<Const<'db>> {
        Ok(Const::new_uncollected(
            i.uncollected(),
            match self {
                Self::Param(id, index) => ConstKind::Param(ParamConst { id: *id, index: *index }),
                Self::Bound(index, var) => {
                    ConstKind::Bound(index.to(), BoundConst::new(BoundVar::from_u32(*var)))
                }
                Self::Placeholder(universe, var) => ConstKind::Placeholder(PlaceholderConst::new(
                    UniverseIndex::from_u32(*universe),
                    BoundConst::new(BoundVar::from_u32(*var)),
                )),
                Self::Expr => ConstKind::Expr(ExprConst),
                Self::Value(ty, value) => ConstKind::Value(ValueConst::new(
                    i.uncollected(),
                    ty.to(i)?,
                    match value {
                        SavedValTree::Leaf(scalar) => ValTreeKind::Leaf(scalar.to()),
                        SavedValTree::Branch(fields) => {
                            let fields = fields
                                .iter()
                                .map(|it| it.to(i))
                                .collect::<Restore<Vec<Const<'db>>>>()?;
                            ValTreeKind::Branch(Consts::new_from_slice(i, &fields))
                        }
                    },
                )),
                Self::Unevaluated(def, args) => ConstKind::Unevaluated(UnevaluatedConst::new(
                    GeneralConstIdWrapper(match *def {
                        SavedGeneralConst::Const(id) => GeneralConstId::ConstId(id),
                        SavedGeneralConst::Static(id) => GeneralConstId::StaticId(id),
                        SavedGeneralConst::Anon(id) => GeneralConstId::AnonConstId(id.to()),
                    }),
                    SavedArg::args(args, i)?,
                )),
                Self::Error => ConstKind::Error(ErrorGuaranteed),
            },
        ))
    }
}

impl Serialize for Ty<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match SavedTy::of(*self) {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the type {self:?} holds what the process numbered, and cannot be saved"
            ))),
        }
    }
}

impl<'de, 'db> Deserialize<'de> for Ty<'db> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let evidence = Restored::current()?;
        let saved = SavedTy::deserialize(deserializer)?;
        RestoringInterner::scope_or_error(|i| Ok(saved.to(i)?.alive(evidence.uncollected())))
    }
}

impl Serialize for GenericArgs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match SavedArg::all(*self) {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the arguments {self:?} hold what the process numbered, and cannot be saved"
            ))),
        }
    }
}

impl<'de, 'db> Deserialize<'de> for GenericArgs<'db> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let evidence = Restored::current()?;
        let saved = Vec::<SavedArg>::deserialize(deserializer)?;
        RestoringInterner::scope_or_error(|i| {
            Ok(SavedArg::args(&saved, i)?.alive(evidence.uncollected()))
        })
    }
}

impl Serialize for Tys<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.iter().map(SavedTy::of).collect::<Option<Vec<_>>>() {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the types {self:?} hold what the process numbered, and cannot be saved"
            ))),
        }
    }
}

impl<'de, 'db> Deserialize<'de> for Tys<'db> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let evidence = Restored::current()?;
        let saved = Vec::<SavedTy>::deserialize(deserializer)?;
        RestoringInterner::scope_or_error(|i| {
            let tys = saved.iter().map(|ty| ty.to(i)).collect::<Restore<Vec<Ty<'_>>>>()?;
            Ok(Tys::new_from_slice(i, &tys).alive(evidence.uncollected()))
        })
    }
}

impl Serialize for Term<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match SavedTerm::of(*self) {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the term {self:?} holds what the process numbered, and cannot be saved"
            ))),
        }
    }
}

impl<'de, 'db> Deserialize<'de> for Term<'db> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let evidence = Restored::current()?;
        let saved = SavedTerm::deserialize(deserializer)?;
        RestoringInterner::scope_or_error(|i| {
            Ok(match saved.to(i)?.kind() {
                TermKind::Ty(ty) => ty.alive(evidence.uncollected()).into(),
                TermKind::Const(ct) => ct.alive(evidence.uncollected()).into(),
            })
        })
    }
}

impl Serialize for GenericArg<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match SavedArg::of(*self) {
            Some(saved) => saved.serialize(serializer),
            None => Err(serde::ser::Error::custom(format!(
                "the argument {self:?} holds what the process numbered, and cannot be saved"
            ))),
        }
    }
}

impl<'de, 'db> Deserialize<'de> for GenericArg<'db> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let evidence = Restored::current()?;
        let saved = SavedArg::deserialize(deserializer)?;
        RestoringInterner::scope_or_error(|i| {
            Ok(match saved.to(i)?.kind() {
                GenericArgKind::Type(ty) => ty.alive(evidence.uncollected()).into(),
                GenericArgKind::Lifetime(region) => region.alive(evidence.uncollected()).into(),
                GenericArgKind::Const(ct) => ct.alive(evidence.uncollected()).into(),
            })
        })
    }
}

/// The bytes of a saved type that is the row `row` of the table of the file, for a test of what is restored when the file
/// has no such row.
pub fn saved_row_ty(row: u32) -> Vec<u8> {
    rmp_serde::to_vec(&SavedTy::Row(row)).expect("a row is saved")
}

/// A type as it is read from what was written by serializing it, for the borrow of the database `db`.
/// A memo's value is read with [`Deserialize`], which says it is one; this is for what is read where none is (a test).
pub fn restore_ty<'db>(bytes: &[u8], db: &'db dyn HirDatabase) -> Result<Ty<'db>, RestoreError> {
    let saved: SavedTy = rmp_serde::from_slice(bytes).map_err(RestoreError::Decode)?;
    saved.to(RestoringInterner(db)).map_err(RestoreError::MissingRow)
}

/// Evidence that what is decoded is the value of a memo.
///
/// A handle is made from what was saved as the value of a memo is decoded, and then the memo holds it: the
/// walk of the memos says it to the collection, which frees only what was not said. [`salsa::Restoring`]
/// exists only while salsa decodes a memo's value, which it does with the database borrowed: no collection
/// runs until it has ended.
#[derive(Clone, Copy)]
struct Restored(salsa::Restoring);

impl Restored {
    fn current<E: serde::de::Error>() -> Result<Self, E> {
        salsa::Restoring::current().map(Self).ok_or_else(|| {
            E::custom("a handle is restored as the value of a memo, and this is not one")
        })
    }
}

impl Restored {
    /// What salsa says of a value that it decodes as the value of a memo: no collection runs while it is, and
    /// the walk of the memos says what it holds afterwards.
    fn uncollected<'db>(self) -> salsa::Uncollected<'db> {
        salsa::Uncollected::of_restoring(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scalar_that_does_not_fit_its_size_is_an_error_and_not_a_panic() {
        let too_big = rmp_serde::to_vec(&ScalarBytes { bits: 300, size: 1 }).unwrap();
        assert!(rmp_serde::from_slice::<SavedScalar>(&too_big).is_err());

        let fits = rmp_serde::to_vec(&ScalarBytes { bits: 200, size: 1 }).unwrap();
        let scalar: SavedScalar = rmp_serde::from_slice(&fits).unwrap();
        assert_eq!(rmp_serde::to_vec(&scalar).unwrap(), fits);
    }
}
