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

use hir_def::{AdtId, ConstParamId, LifetimeParamId, TypeParamId};
use rustc_type_ir::inherent::IntoKind;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    method_resolution::saved::{SavedFloat, SavedInt, SavedUint},
    next_solver::{
        AdtDef, Const, ConstKind, EarlyParamRegion, ErrorGuaranteed, GenericArg, GenericArgKind,
        GenericArgs, Mutability, ParamConst, ParamTy, Region, RegionKind, StoredTy, Ty, TyKind,
        Tys,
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
    /// The id, and the flags of the definition as the signature had them (see `AdtDef::to_saved`).
    Adt(AdtId, u8, Vec<SavedArg>),
    Array(Box<SavedTy>, Box<SavedConst>),
    Slice(Box<SavedTy>),
    RawPtr(Box<SavedTy>, bool),
    Ref(Box<SavedRegion>, Box<SavedTy>, bool),
    Tuple(Vec<SavedTy>),
    Param(TypeParamId, u32),
    Error,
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
    Static,
    Erased,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SavedConst {
    Param(ConstParamId, u32),
    Error,
}

fn is_mut(mutability: Mutability) -> bool {
    matches!(mutability, Mutability::Mut)
}

fn mutability(is_mut: bool) -> Mutability {
    if is_mut { Mutability::Mut } else { Mutability::Not }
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
            TyKind::Adt(def, args) => {
                let (id, flags) = def.to_saved();
                Self::Adt(id, flags, SavedArg::all(args)?)
            }
            TyKind::Array(ty, len) => {
                Self::Array(Box::new(Self::of(ty)?), Box::new(SavedConst::of(len)?))
            }
            TyKind::Slice(ty) => Self::Slice(Box::new(Self::of(ty)?)),
            TyKind::RawPtr(ty, m) => Self::RawPtr(Box::new(Self::of(ty)?), is_mut(m)),
            TyKind::Ref(region, ty, m) => {
                Self::Ref(Box::new(SavedRegion::of(region)?), Box::new(Self::of(ty)?), is_mut(m))
            }
            TyKind::Tuple(tys) => Self::Tuple(
                tys.as_slice().iter().map(|&ty| Self::of(ty)).collect::<Option<Vec<_>>>()?,
            ),
            TyKind::Param(ParamTy { id, index }) => Self::Param(id, index),
            TyKind::Error(_) => Self::Error,
            _ => return None,
        })
    }

    pub(crate) fn to<'db>(&self) -> Ty<'db> {
        Ty::new_without_interner(match self {
            Self::Bool => TyKind::Bool,
            Self::Char => TyKind::Char,
            Self::Str => TyKind::Str,
            Self::Never => TyKind::Never,
            Self::Int(it) => TyKind::Int(it.to()),
            Self::Uint(it) => TyKind::Uint(it.to()),
            Self::Float(it) => TyKind::Float(it.to()),
            Self::Adt(id, flags, args) => {
                TyKind::Adt(AdtDef::from_saved(*id, *flags), SavedArg::args(args))
            }
            Self::Array(ty, len) => TyKind::Array(ty.to(), len.to()),
            Self::Slice(ty) => TyKind::Slice(ty.to()),
            Self::RawPtr(ty, m) => TyKind::RawPtr(ty.to(), mutability(*m)),
            Self::Ref(region, ty, m) => TyKind::Ref(region.to(), ty.to(), mutability(*m)),
            Self::Tuple(tys) => {
                let tys: Vec<Ty<'db>> = tys.iter().map(Self::to).collect();
                TyKind::Tuple(Tys::new_from_slice(&tys))
            }
            Self::Param(id, index) => TyKind::Param(ParamTy { id: *id, index: *index }),
            Self::Error => TyKind::Error(ErrorGuaranteed),
        })
    }
}

impl SavedArg {
    fn all(args: GenericArgs<'_>) -> Option<Vec<Self>> {
        args.iter().map(Self::of).collect()
    }

    fn args<'db>(args: &[Self]) -> GenericArgs<'db> {
        let args: Vec<GenericArg<'db>> = args.iter().map(Self::to).collect();
        GenericArgs::new_from_slice(&args)
    }

    fn of(arg: GenericArg<'_>) -> Option<Self> {
        Some(match arg.kind() {
            GenericArgKind::Type(ty) => Self::Ty(SavedTy::of(ty)?),
            GenericArgKind::Lifetime(region) => Self::Region(SavedRegion::of(region)?),
            GenericArgKind::Const(konst) => Self::Const(SavedConst::of(konst)?),
        })
    }

    fn to<'db>(&self) -> GenericArg<'db> {
        match self {
            Self::Ty(ty) => ty.to().into(),
            Self::Region(region) => region.to().into(),
            Self::Const(konst) => konst.to().into(),
        }
    }
}

impl SavedRegion {
    fn of(region: Region<'_>) -> Option<Self> {
        Some(match region.kind() {
            RegionKind::ReEarlyParam(EarlyParamRegion { id, index }) => Self::EarlyParam(id, index),
            RegionKind::ReStatic => Self::Static,
            RegionKind::ReErased => Self::Erased,
            RegionKind::ReError(_) => Self::Error,
            _ => return None,
        })
    }

    fn to<'db>(&self) -> Region<'db> {
        Region::new_without_interner(match self {
            Self::EarlyParam(id, index) => {
                RegionKind::ReEarlyParam(EarlyParamRegion { id: *id, index: *index })
            }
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
            ConstKind::Error(_) => Self::Error,
            _ => return None,
        })
    }

    fn to<'db>(&self) -> Const<'db> {
        Const::new_without_interner(match self {
            Self::Param(id, index) => ConstKind::Param(ParamConst { id: *id, index: *index }),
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
        Ok(SavedTy::deserialize(deserializer)?.to().store())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(kind: RegionKind<'static>) -> Region<'static> {
        Region::new_without_interner(kind)
    }

    fn ty(kind: TyKind<'static>) -> Ty<'static> {
        Ty::new_without_interner(kind)
    }

    /// Every kind that has no id in it, nested.
    fn plain() -> Vec<Ty<'static>> {
        let u8 = ty(TyKind::Uint(rustc_type_ir::UintTy::U8));
        let i128 = ty(TyKind::Int(rustc_type_ir::IntTy::I128));
        let slice = ty(TyKind::Slice(u8));
        let reference = ty(TyKind::Ref(region(RegionKind::ReStatic), slice, Mutability::Not));
        let tuple = ty(TyKind::Tuple(Tys::new_from_slice(&[u8, i128, reference])));
        vec![
            ty(TyKind::Bool),
            ty(TyKind::Char),
            ty(TyKind::Str),
            ty(TyKind::Never),
            ty(TyKind::Float(rustc_type_ir::FloatTy::F128)),
            i128,
            reference,
            ty(TyKind::Ref(region(RegionKind::ReErased), u8, Mutability::Mut)),
            ty(TyKind::RawPtr(tuple, Mutability::Mut)),
            ty(TyKind::Array(
                tuple,
                Const::new_without_interner(ConstKind::Error(ErrorGuaranteed)),
            )),
            tuple,
            ty(TyKind::Tuple(Tys::new_from_slice(&[]))),
            ty(TyKind::Error(ErrorGuaranteed)),
        ]
    }

    #[test]
    fn a_type_that_is_saved_is_built_again_as_the_same_type() {
        for it in plain() {
            let saved = SavedTy::of(it).expect("it holds nothing that the process numbered");
            assert_eq!(saved.to(), it, "{it:?}");
        }
    }

    #[test]
    fn a_stored_type_is_written_and_read_as_the_same_type() {
        for it in plain() {
            let bytes = rmp_serde::to_vec(&it.store()).expect("it can be saved");
            let back: StoredTy = rmp_serde::from_slice(&bytes).expect("it can be read");
            assert_eq!(back.as_ref(), it, "{it:?}");
        }
    }

    #[test]
    fn what_the_process_numbered_is_not_saved_and_says_so() {
        let var =
            ty(TyKind::Infer(rustc_type_ir::InferTy::TyVar(rustc_type_ir::TyVid::from_u32(0))));
        assert!(SavedTy::of(var).is_none());
        let error =
            rmp_serde::to_vec(&var.store()).expect_err("an inference variable is not saved");
        assert!(error.to_string().contains("cannot be saved"), "{error}");
    }
}
