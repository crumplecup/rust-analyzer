use hir_def::TraitId;
use macros::{TypeFoldable, TypeVisitable};
use salsa::SalsaValue;

use crate::next_solver::{
    Binder, BoundVarKinds, DbInterner, FnSig, FnSigKind, GenericArgs, PolyFnSig, TraitRef, Tys,
};

/// A [`PolyFnSig`] that a memo holds as the handles it is made of, which the walk of the database keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SalsaValue)]
pub struct HeldPolyFnSig<'db> {
    bound_vars: BoundVarKinds<'db>,
    inputs_and_output: Tys<'db>,
    fn_sig_kind: FnSigKind<'static>,
}

impl<'db> HeldPolyFnSig<'db> {
    #[inline]
    pub fn new(sig: PolyFnSig<'db>) -> Self {
        let kind = sig.skip_binder().fn_sig_kind;
        Self {
            bound_vars: sig.bound_vars(),
            inputs_and_output: sig.skip_binder().inputs_and_output,
            fn_sig_kind: FnSigKind::new(kind.abi(), kind.safety(), kind.c_variadic()),
        }
    }

    #[inline]
    pub fn get(&self) -> PolyFnSig<'db> {
        Binder::bind_with_vars(
            FnSig { inputs_and_output: self.inputs_and_output, fn_sig_kind: self.fn_sig_kind },
            self.bound_vars,
        )
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct HeldFnSig<'db> {
    inputs_and_output: Tys<'db>,
    #[type_visitable(ignore)]
    #[serde(with = "super::saved::fn_sig_kind")]
    fn_sig_kind: FnSigKind<'static>,
}

impl<'db> HeldFnSig<'db> {
    #[inline]
    pub fn new(sig: FnSig<'db>) -> Self {
        Self {
            inputs_and_output: sig.inputs_and_output,
            fn_sig_kind: FnSigKind::new(
                sig.fn_sig_kind.abi(),
                sig.fn_sig_kind.safety(),
                sig.fn_sig_kind.c_variadic(),
            ),
        }
    }

    #[inline]
    pub fn get(&self) -> FnSig<'db> {
        FnSig { inputs_and_output: self.inputs_and_output, fn_sig_kind: self.fn_sig_kind }
    }
}

/// A [`TraitRef`] that a memo holds as the handle it is made of, which the walk of the database keeps.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct HeldTraitRef<'db> {
    #[type_visitable(ignore)]
    def_id: TraitId,
    args: GenericArgs<'db>,
}

impl<'db> HeldTraitRef<'db> {
    #[inline]
    pub fn new(trait_ref: TraitRef<'db>) -> Self {
        Self { def_id: trait_ref.def_id.0, args: trait_ref.args }
    }

    #[inline]
    pub fn get(&self, interner: DbInterner<'db>) -> TraitRef<'db> {
        TraitRef::new_from_args(interner, self.def_id.into(), self.args)
    }
}

/// The evidence of a `Binder<T>` from that of `T`: the fields of a binder are private, so it is the value that it holds and
/// the bound variables that it names, and that it is no larger than the two.
pub(super) fn binder_evidence<'db, T>(
    value: salsa::NoInteriorMutability<T>,
) -> salsa::NoInteriorMutability<Binder<'db, T>> {
    salsa::frozen::of_parts(
        value,
        <BoundVarKinds<'db> as salsa::frozen::Immutable>::immutable(),
        salsa::same_size!(Binder<'db, T>, (T, BoundVarKinds<'db>)),
    )
}
