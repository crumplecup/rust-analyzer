//! Things related to consts in the next-trait-solver.

mod int;
mod valtree;

use std::hash::Hash;

use hir_def::ConstParamId;
use intern::{Interned, InternedRef, impl_internable};
use macros::{GenericTypeVisitable, TypeFoldable, TypeVisitable};
use rustc_abi::TargetDataLayout;
use rustc_ast_ir::visit::VisitorResult;
use rustc_type_ir::{
    BoundVar, BoundVarIndexKind, ConstVid, DebruijnIndex, FlagComputation, Flags,
    GenericTypeVisitable, InferConst, TypeFoldable, TypeSuperFoldable, TypeSuperVisitable,
    TypeVisitable, TypeVisitableExt, WithCachedTypeInfo, inherent::IntoKind, relate::Relate,
};

use crate::{
    ParamEnvAndCrate,
    next_solver::{
        AllocationData, ClauseKind, ParamEnv, impl_foldable_for_interned_slice,
        impl_interned_handle, interned_slice,
    },
};

use super::relife::Handle;
use super::{DbInterner, ErrorGuaranteed, GeneralConstIdWrapper, GenericArgs, Ty};

pub use self::{int::*, valtree::*};

pub type ConstKind<'db> = rustc_type_ir::ConstKind<DbInterner<'db>>;
pub type UnevaluatedConst<'db> = rustc_type_ir::UnevaluatedConst<DbInterner<'db>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Immutable)]
pub struct Const<'db> {
    pub(super) interned: InternedRef<'db, ConstInterned>,
}

#[derive(PartialEq, Eq, Hash, GenericTypeVisitable)]
#[repr(align(4))] // Required for `GenericArg` bit-tagging.
pub(super) struct ConstInterned(pub(super) WithCachedTypeInfo<ConstKind<'static>>);

impl_internable!(gc; ConstInterned);
impl_interned_handle!(ConstInterned, Const);

const _: () = {
    const fn is_copy<T: Copy>() {}
    is_copy::<Const<'static>>();
};

crate::next_solver::relife::payload!(ConstPayload<'a> = WithCachedTypeInfo<ConstKind<'a>>);

impl<'db> Handle<'db> for Const<'db> {
    type Payload = ConstPayload;

    #[inline]
    fn held(&self) -> salsa::Held<'db> {
        self.interned.held()
    }

    #[inline]
    fn stored(&self) -> &WithCachedTypeInfo<ConstKind<'static>> {
        &self.interned.0
    }
}

impl<'db> Const<'db> {
    /// You should avoid using this if you can, since we want `Const` to be defined in `rustc_type_ir` and then this method
    /// will become more difficult to use.
    #[inline]
    pub fn new_uncollected(evidence: salsa::Uncollected<'db>, kind: ConstKind<'db>) -> Self {
        Self { interned: Interned::new_gc(Self::stored_of(kind), evidence) }
    }

    fn stored_of(kind: ConstKind<'db>) -> ConstInterned {
        let flags = FlagComputation::for_const_kind(&kind);
        let cached = WithCachedTypeInfo {
            internee: kind,
            flags: flags.flags,
            outer_exclusive_binder: flags.outer_exclusive_binder,
        };
        ConstInterned(<Self as Handle<'db>>::erase(cached))
    }

    /// A value that is kept for good, for what lives in a static.
    pub fn new_leaked(kind: ConstKind<'static>) -> Const<'static> {
        Const { interned: Interned::new_leaked(Const::<'static>::stored_of(kind)) }
    }

    pub fn new(interner: DbInterner<'db>, kind: ConstKind<'db>) -> Self {
        Self::new_uncollected(interner.uncollected(), kind)
    }

    pub fn inner(&self) -> &WithCachedTypeInfo<ConstKind<'db>> {
        Handle::payload(self)
    }

    pub fn error(interner: DbInterner<'db>) -> Self {
        interner.default_types().consts.error
    }

    pub fn new_param(interner: DbInterner<'db>, param: ParamConst) -> Self {
        Const::new(interner, ConstKind::Param(param))
    }

    pub fn new_placeholder(interner: DbInterner<'db>, placeholder: PlaceholderConst<'db>) -> Self {
        Const::new(interner, ConstKind::Placeholder(placeholder))
    }

    pub fn new_bound(
        interner: DbInterner<'db>,
        index: DebruijnIndex,
        bound: BoundConst<'db>,
    ) -> Self {
        Const::new(interner, ConstKind::Bound(BoundVarIndexKind::Bound(index), bound))
    }

    pub fn new_valtree(interner: DbInterner<'db>, ty: Ty<'db>, kind: ValTreeKind<'db>) -> Self {
        Const::new(
            interner,
            ConstKind::Value(ValueConst { ty, value: ValTree::new(interner.uncollected(), kind) }),
        )
    }

    pub fn new_value(interner: DbInterner<'db>, valtree: ValTree<'db>, ty: Ty<'db>) -> Self {
        Const::new(interner, ConstKind::Value(ValueConst { ty, value: valtree }))
    }

    pub fn new_from_allocation(
        interner: DbInterner<'db>,
        allocation: &AllocationData<'db>,
        param_env: ParamEnvAndCrate<'db>,
    ) -> Self {
        allocation_to_const(
            interner,
            allocation.ty,
            &allocation.memory,
            &allocation.memory_map,
            param_env,
        )
    }

    #[inline]
    /// Creates an interned usize constant.
    pub fn from_target_usize(interner: DbInterner<'db>, n: u64) -> Self {
        let usize_ty = interner.default_types().types.usize;
        let data_layout = interner.db.target_data_layout_or_default(interner.krate());
        Const::new_value(
            interner,
            ValTree::from_scalar_int(
                interner,
                ScalarInt::try_from_target_usize(n, data_layout).unwrap(),
            ),
            usize_ty,
        )
    }

    pub fn is_ct_infer(&self) -> bool {
        matches!(self.kind(), ConstKind::Infer(_))
    }

    pub fn is_error(&self) -> bool {
        matches!(self.kind(), ConstKind::Error(_))
    }

    pub fn is_trivially_wf(self) -> bool {
        match self.kind() {
            ConstKind::Param(_) | ConstKind::Placeholder(_) | ConstKind::Bound(..) => true,
            ConstKind::Infer(_)
            | ConstKind::Unevaluated(..)
            | ConstKind::Value(_)
            | ConstKind::Error(_)
            | ConstKind::Expr(_) => false,
        }
    }

    /// Attempts to convert to a value.
    ///
    /// Note that this does not normalize the constant.
    pub fn try_to_value(self) -> Option<ValueConst<'db>> {
        match self.kind() {
            ConstKind::Value(cv) => Some(cv),
            _ => None,
        }
    }

    /// Convenience method to extract the value of a usize constant,
    /// useful to get the length of an array type.
    ///
    /// Note that this does not evaluate the constant.
    #[inline]
    pub fn try_to_target_usize(self, data_layout: &TargetDataLayout) -> Option<u64> {
        self.try_to_value()?.try_to_target_usize(data_layout)
    }
}

impl<'db> std::fmt::Debug for Const<'db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner().internee.fmt(f)
    }
}

pub type PlaceholderConst<'db> = rustc_type_ir::PlaceholderConst<DbInterner<'db>>;

#[derive(Copy, Clone, Hash, Eq, PartialEq, salsa::Immutable)]
pub struct ParamConst {
    // FIXME: See `ParamTy`.
    #[immutable(plain)]
    pub id: ConstParamId,
    #[immutable(plain)]
    pub index: u32,
}

impl std::fmt::Debug for ParamConst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.index)
    }
}

impl ParamConst {
    pub fn find_const_ty_from_env<'db>(self, env: ParamEnv<'db>) -> Ty<'db> {
        let mut candidates = env.clauses.iter().filter_map(|clause| {
            // `ConstArgHasType` are never desugared to be higher ranked.
            match clause.kind().skip_binder() {
                ClauseKind::ConstArgHasType(param_ct, ty) => {
                    assert!(!(param_ct, ty).has_escaping_bound_vars());

                    match param_ct.kind() {
                        ConstKind::Param(param_ct) if param_ct.index == self.index => Some(ty),
                        _ => None,
                    }
                }
                _ => None,
            }
        });

        // N.B. it may be tempting to fix ICEs by making this function return
        // `Option<Ty<'db>>` instead of `Ty<'db>`; however, this is generally
        // considered to be a bandaid solution, since it hides more important
        // underlying issues with how we construct generics and predicates of
        // items. It's advised to fix the underlying issue rather than trying
        // to modify this function.
        let ty = candidates.next().unwrap_or_else(|| {
            panic!("cannot find `{self:?}` in param-env: {env:#?}");
        });
        assert!(
            candidates.next().is_none(),
            "did not expect duplicate `ConstParamHasTy` for `{self:?}` in param-env: {env:#?}"
        );
        ty
    }
}

#[derive(
    Copy, Clone, Debug, Hash, PartialEq, Eq, TypeVisitable, TypeFoldable, GenericTypeVisitable,
)]
pub struct ExprConst;

// A unit: there is nothing in it.
impl salsa::frozen::Immutable for ExprConst {
    #[inline]
    fn immutable() -> salsa::NoInteriorMutability<Self> {
        salsa::frozen::plain::<Self>()
    }
}

impl rustc_type_ir::inherent::ParamLike for ParamConst {
    fn index(self) -> u32 {
        self.index
    }
}

impl<'db> IntoKind for Const<'db> {
    type Kind = ConstKind<'db>;

    fn kind(self) -> Self::Kind {
        self.inner().internee
    }
}

// SAFETY: manual impl is required in order to handle interned type
unsafe impl<'db, V: super::WorldExposer> GenericTypeVisitable<V> for Const<'db> {
    fn generic_visit_with(&self, visitor: &mut V) {
        if visitor.on_interned(self.interned).is_continue() {
            self.kind().generic_visit_with(visitor);
        }
    }
}

impl<'db> TypeVisitable<DbInterner<'db>> for Const<'db> {
    fn visit_with<V: rustc_type_ir::TypeVisitor<DbInterner<'db>>>(
        &self,
        visitor: &mut V,
    ) -> V::Result {
        visitor.visit_const(*self)
    }
}

impl<'db> TypeSuperVisitable<DbInterner<'db>> for Const<'db> {
    fn super_visit_with<V: rustc_type_ir::TypeVisitor<DbInterner<'db>>>(
        &self,
        visitor: &mut V,
    ) -> V::Result {
        match self.kind() {
            ConstKind::Unevaluated(uv) => uv.visit_with(visitor),
            ConstKind::Value(v) => v.visit_with(visitor),
            ConstKind::Expr(e) => e.visit_with(visitor),
            ConstKind::Error(e) => e.visit_with(visitor),

            ConstKind::Param(_)
            | ConstKind::Infer(_)
            | ConstKind::Bound(..)
            | ConstKind::Placeholder(_) => V::Result::output(),
        }
    }
}

impl<'db> TypeFoldable<DbInterner<'db>> for Const<'db> {
    fn try_fold_with<F: rustc_type_ir::FallibleTypeFolder<DbInterner<'db>>>(
        self,
        folder: &mut F,
    ) -> Result<Self, F::Error> {
        folder.try_fold_const(self)
    }
    fn fold_with<F: rustc_type_ir::TypeFolder<DbInterner<'db>>>(self, folder: &mut F) -> Self {
        folder.fold_const(self)
    }
}

impl<'db> TypeSuperFoldable<DbInterner<'db>> for Const<'db> {
    fn try_super_fold_with<F: rustc_type_ir::FallibleTypeFolder<DbInterner<'db>>>(
        self,
        folder: &mut F,
    ) -> Result<Self, F::Error> {
        let kind = match self.kind() {
            ConstKind::Unevaluated(uv) => ConstKind::Unevaluated(uv.try_fold_with(folder)?),
            ConstKind::Value(v) => ConstKind::Value(v.try_fold_with(folder)?),
            ConstKind::Expr(e) => ConstKind::Expr(e.try_fold_with(folder)?),

            ConstKind::Param(_)
            | ConstKind::Infer(_)
            | ConstKind::Bound(..)
            | ConstKind::Placeholder(_)
            | ConstKind::Error(_) => return Ok(self),
        };
        if kind != self.kind() { Ok(Const::new(folder.cx(), kind)) } else { Ok(self) }
    }
    fn super_fold_with<F: rustc_type_ir::TypeFolder<DbInterner<'db>>>(
        self,
        folder: &mut F,
    ) -> Self {
        let kind = match self.kind() {
            ConstKind::Unevaluated(uv) => ConstKind::Unevaluated(uv.fold_with(folder)),
            ConstKind::Value(v) => ConstKind::Value(v.fold_with(folder)),
            ConstKind::Expr(e) => ConstKind::Expr(e.fold_with(folder)),

            ConstKind::Param(_)
            | ConstKind::Infer(_)
            | ConstKind::Bound(..)
            | ConstKind::Placeholder(_)
            | ConstKind::Error(_) => return self,
        };
        if kind != self.kind() { Const::new(folder.cx(), kind) } else { self }
    }
}

impl<'db> Relate<DbInterner<'db>> for Const<'db> {
    fn relate<R: rustc_type_ir::relate::TypeRelation<DbInterner<'db>>>(
        relation: &mut R,
        a: Self,
        b: Self,
    ) -> rustc_type_ir::relate::RelateResult<DbInterner<'db>, Self> {
        relation.consts(a, b)
    }
}

impl<'db> Flags for Const<'db> {
    fn flags(&self) -> rustc_type_ir::TypeFlags {
        self.inner().flags
    }

    fn outer_exclusive_binder(&self) -> rustc_type_ir::DebruijnIndex {
        self.inner().outer_exclusive_binder
    }
}

impl<'db> rustc_type_ir::inherent::Const<DbInterner<'db>> for Const<'db> {
    fn new_infer(interner: DbInterner<'db>, var: InferConst) -> Self {
        Const::new(interner, ConstKind::Infer(var))
    }

    fn new_var(interner: DbInterner<'db>, var: ConstVid) -> Self {
        Const::new(interner, ConstKind::Infer(InferConst::Var(var)))
    }

    fn new_bound(interner: DbInterner<'db>, debruijn: DebruijnIndex, var: BoundConst<'db>) -> Self {
        Const::new(interner, ConstKind::Bound(BoundVarIndexKind::Bound(debruijn), var))
    }

    fn new_anon_bound(interner: DbInterner<'db>, debruijn: DebruijnIndex, var: BoundVar) -> Self {
        Const::new(
            interner,
            ConstKind::Bound(BoundVarIndexKind::Bound(debruijn), BoundConst::new(var)),
        )
    }

    fn new_canonical_bound(interner: DbInterner<'db>, var: BoundVar) -> Self {
        Const::new(interner, ConstKind::Bound(BoundVarIndexKind::Canonical, BoundConst::new(var)))
    }

    fn new_placeholder(interner: DbInterner<'db>, param: PlaceholderConst<'db>) -> Self {
        Const::new(interner, ConstKind::Placeholder(param))
    }

    fn new_unevaluated(
        interner: DbInterner<'db>,
        uv: rustc_type_ir::UnevaluatedConst<DbInterner<'db>>,
    ) -> Self {
        Const::new(interner, ConstKind::Unevaluated(uv))
    }

    fn new_expr(interner: DbInterner<'db>, expr: ExprConst) -> Self {
        Const::new(interner, ConstKind::Expr(expr))
    }

    fn new_error(interner: DbInterner<'db>, _guar: ErrorGuaranteed) -> Self {
        Const::error(interner)
    }
}

pub type BoundConst<'db> = rustc_type_ir::BoundConst<DbInterner<'db>>;

impl<'db> Relate<DbInterner<'db>> for ExprConst {
    fn relate<R: rustc_type_ir::relate::TypeRelation<DbInterner<'db>>>(
        _relation: &mut R,
        a: Self,
        b: Self,
    ) -> rustc_type_ir::relate::RelateResult<DbInterner<'db>, Self> {
        // Ensure we get back to this when we fill in the fields
        let ExprConst = b;
        Ok(a)
    }
}

impl<'db> rustc_type_ir::inherent::ExprConst<DbInterner<'db>> for ExprConst {
    fn args(self) -> <DbInterner<'db> as rustc_type_ir::Interner>::GenericArgs {
        // Ensure we get back to this when we fill in the fields
        let ExprConst = self;
        GenericArgs::default()
    }
}

interned_slice!(ConstsStorage, Consts, consts, Const<'db>, Const<'static>);
impl_foldable_for_interned_slice!(Consts);

#[derive(salsa::Immutable)]
#[immutable(remote = "ConstKind<'db>")]
#[allow(dead_code)]
enum ConstKindDef<'db> {
    Param(ParamConst),
    Infer(#[immutable(plain)] rustc_type_ir::InferConst),
    Bound(
        #[immutable(plain)] rustc_type_ir::BoundVarIndexKind,
        #[immutable(with = "BoundConstDef::immutable_of")]
        rustc_type_ir::BoundConst<DbInterner<'db>>,
    ),
    Placeholder(
        #[immutable(with = "PlaceholderConstDef::immutable_of")]
        rustc_type_ir::PlaceholderConst<DbInterner<'db>>,
    ),
    Unevaluated(#[immutable(with = "UnevaluatedConstDef::immutable_of")] UnevaluatedConst<'db>),
    Value(ValueConst<'db>),
    Error(#[immutable(plain)] super::ErrorGuaranteed),
    Expr(ExprConst),
}

#[derive(salsa::Immutable)]
#[immutable(remote = "rustc_type_ir::BoundConst<DbInterner<'db>>")]
#[allow(dead_code)]
struct BoundConstDef<'db> {
    #[immutable(plain)]
    var: rustc_type_ir::BoundVar,
    _tcx: std::marker::PhantomData<fn() -> DbInterner<'db>>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "rustc_type_ir::PlaceholderConst<DbInterner<'db>>", rest)]
#[allow(dead_code)]
pub(super) struct PlaceholderConstDef<'db> {
    #[immutable(plain)]
    universe: rustc_type_ir::UniverseIndex,
    #[immutable(with = "BoundConstDef::immutable_of")]
    bound: rustc_type_ir::BoundConst<DbInterner<'db>>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "UnevaluatedConst<'db>")]
#[allow(dead_code)]
struct UnevaluatedConstDef<'db> {
    def: GeneralConstIdWrapper<'db>,
    args: GenericArgs<'db>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "WithCachedTypeInfo<ConstKind<'db>>")]
#[allow(dead_code)]
struct ConstWithInfoDef<'db> {
    #[immutable(with = "ConstKindDef::immutable_of")]
    internee: ConstKind<'db>,
    #[immutable(plain)]
    flags: rustc_type_ir::TypeFlags,
    #[immutable(plain)]
    outer_exclusive_binder: rustc_type_ir::DebruijnIndex,
}

impl salsa::Frozen for ConstPayload {
    #[inline]
    fn frozen<'a>() -> salsa::NoInteriorMutability<WithCachedTypeInfo<ConstKind<'a>>> {
        ConstWithInfoDef::immutable_of()
    }
}
