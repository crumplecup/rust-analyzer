use hir_def::TraitId;
use macros::{TypeFoldable, TypeVisitable};
use salsa::SalsaValue;

use crate::next_solver::{
    Binder, BoundVarKinds, Clauses, DbInterner, EarlyBinder, FnSig, FnSigKind, GenericArg,
    GenericArgs, PolyFnSig, StoredBoundVarKinds, StoredClauses, StoredGenericArg,
    StoredGenericArgs, StoredTy, StoredTys, TraitRef, Ty, Tys,
};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, SalsaValue, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct StoredEarlyBinder<T>(T);

impl<T> StoredEarlyBinder<T> {
    #[inline]
    pub fn bind(value: T) -> Self {
        Self(value)
    }

    #[inline]
    pub fn skip_binder(self) -> T {
        self.0
    }

    #[inline]
    pub fn as_ref(&self) -> StoredEarlyBinder<&T> {
        StoredEarlyBinder(&self.0)
    }

    #[inline]
    pub fn get_with<'db, 'a, R>(&'a self, f: impl FnOnce(&'a T) -> R) -> EarlyBinder<'db, R> {
        EarlyBinder::bind(f(&self.0))
    }
}

impl StoredEarlyBinder<StoredTy> {
    #[inline]
    pub fn get(&self) -> EarlyBinder<'_, Ty<'_>> {
        self.get_with(|it| it.borrow())
    }

    /// As [`Self::get`], for the borrow of a database that `interner` is of.
    #[inline]
    pub fn get_in<'db>(&self, interner: DbInterner<'db>) -> EarlyBinder<'db, Ty<'db>> {
        self.get_with(|it| it.as_ref(interner))
    }
}

impl StoredEarlyBinder<StoredGenericArg> {
    #[inline]
    pub fn get(&self) -> EarlyBinder<'_, GenericArg<'_>> {
        self.get_with(|it| it.borrow())
    }

    /// As [`Self::get`], for the borrow of a database that `interner` is of.
    #[inline]
    pub fn get_in<'db>(&self, interner: DbInterner<'db>) -> EarlyBinder<'db, GenericArg<'db>> {
        self.get_with(|it| it.as_ref(interner))
    }
}

impl StoredEarlyBinder<StoredClauses> {
    #[inline]
    pub fn get(&self) -> EarlyBinder<'_, Clauses<'_>> {
        self.get_with(|it| it.borrow())
    }

    /// As [`Self::get`], for the borrow of a database that `interner` is of.
    #[inline]
    pub fn get_in<'db>(&self, interner: DbInterner<'db>) -> EarlyBinder<'db, Clauses<'db>> {
        self.get_with(|it| it.as_ref(interner))
    }
}

impl StoredEarlyBinder<StoredPolyFnSig> {
    #[inline]
    pub fn get<'db>(&'db self) -> EarlyBinder<'db, PolyFnSig<'db>> {
        self.get_with(|it| it.get())
    }
}

impl StoredEarlyBinder<StoredTraitRef> {
    #[inline]
    pub fn get<'db>(&'db self, interner: DbInterner<'db>) -> EarlyBinder<'db, TraitRef<'db>> {
        self.get_with(|it| it.get(interner))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, SalsaValue)]
pub struct StoredPolyFnSig {
    bound_vars: StoredBoundVarKinds,
    sig: StoredFnSig,
}

impl StoredPolyFnSig {
    #[inline]
    pub fn new(sig: PolyFnSig<'_>) -> Self {
        let bound_vars = sig.bound_vars().store();
        Self { bound_vars, sig: StoredFnSig::new(sig.skip_binder()) }
    }

    #[inline]
    pub fn get(&self) -> PolyFnSig<'_> {
        Binder::bind_with_vars(self.sig.get(), self.bound_vars.borrow())
    }
}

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
    PartialEq,
    Eq,
    Hash,
    TypeVisitable,
    TypeFoldable,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct StoredFnSig {
    inputs_and_output: StoredTys,
    #[type_visitable(ignore)]
    #[serde(with = "super::saved::fn_sig_kind")]
    fn_sig_kind: FnSigKind<'static>,
}

impl StoredFnSig {
    #[inline]
    pub fn new(sig: FnSig<'_>) -> Self {
        Self {
            inputs_and_output: sig.inputs_and_output.store(),
            fn_sig_kind: FnSigKind::new(
                sig.fn_sig_kind.abi(),
                sig.fn_sig_kind.safety(),
                sig.fn_sig_kind.c_variadic(),
            ),
        }
    }

    #[inline]
    pub fn get(&self) -> FnSig<'_> {
        FnSig { inputs_and_output: self.inputs_and_output.borrow(), fn_sig_kind: self.fn_sig_kind }
    }
}

/// A [`TraitRef`] that a memo holds as the handle it is made of, which the walk of the database keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SalsaValue)]
pub struct HeldTraitRef<'db> {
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

#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Hash,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct StoredTraitRef {
    #[type_visitable(ignore)]
    def_id: TraitId,
    args: StoredGenericArgs,
}

impl StoredTraitRef {
    #[inline]
    pub fn new(trait_ref: TraitRef<'_>) -> Self {
        Self { def_id: trait_ref.def_id.0, args: trait_ref.args.store() }
    }

    #[inline]
    pub fn get<'db>(&'db self, interner: DbInterner<'db>) -> TraitRef<'db> {
        TraitRef::new_from_args(interner, self.def_id.into(), self.args.as_ref(interner))
    }
}
