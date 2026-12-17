//! Things related to opaques in the next-trait-solver.

use intern::{Interned, InternedRef, impl_internable};
use macros::GenericTypeVisitable;
use rustc_ast_ir::try_visit;
use rustc_type_ir::inherent::SliceLike;

use crate::next_solver::{impl_foldable_for_interned_slice, interned_slice};

use super::relife::Handle;
use super::{DbInterner, SolverDefId, Ty};

pub type OpaqueTypeKey<'db> = rustc_type_ir::OpaqueTypeKey<DbInterner<'db>>;

type PredefinedOpaque<'db> = (OpaqueTypeKey<'db>, Ty<'db>);
interned_slice!(
    PredefinedOpaquesStorage,
    PredefinedOpaques,
    predefined_opaques,
    PredefinedOpaque<'db>,
    PredefinedOpaque<'static>,
    invariant(predefined_opaque_evidence),
);
impl_foldable_for_interned_slice!(PredefinedOpaques);

pub type ExternalConstraintsData<'db> =
    rustc_type_ir::solve::ExternalConstraintsData<DbInterner<'db>>;

interned_slice!(SolverDefIdsStorage, SolverDefIds, def_ids, SolverDefId<'db>, SolverDefId<'static>,);
impl_foldable_for_interned_slice!(SolverDefIds);

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Immutable)]
pub struct ExternalConstraints<'db> {
    interned: InternedRef<'db, ExternalConstraintsInterned>,
}

#[derive(PartialEq, Eq, Hash, GenericTypeVisitable)]
pub(super) struct ExternalConstraintsInterned(ExternalConstraintsData<'static>);

impl_internable!(gc; ExternalConstraintsInterned);

const _: () = {
    const fn is_copy<T: Copy>() {}
    is_copy::<ExternalConstraints<'static>>();
};

crate::next_solver::relife::payload!(ExternalConstraintsPayload<'a> = ExternalConstraintsData<'a>);

type Goal<'db> = rustc_type_ir::solve::Goal<DbInterner<'db>, super::Predicate<'db>>;
type OldRegionConstraint<'db> = rustc_type_ir::RegionConstraint<DbInterner<'db>>;
type RegionConstraint<'db> = rustc_type_ir::region_constraint::RegionConstraint<DbInterner<'db>>;
type ExternalRegionConstraints<'db> =
    rustc_type_ir::solve::ExternalRegionConstraints<DbInterner<'db>>;
type NestedNormalizationGoals<'db> =
    rustc_type_ir::solve::NestedNormalizationGoals<DbInterner<'db>>;

fn opaque_types_evidence<'db>()
-> salsa::NoInteriorMutability<Vec<(OpaqueTypeKey<'db>, super::Ty<'db>)>> {
    salsa::frozen::vec(salsa::frozen::pair(
        OpaqueTypeKeyDef::immutable_of(),
        <super::Ty<'db> as salsa::frozen::Immutable>::immutable(),
    ))
}

fn old_constraints_evidence<'db>() -> salsa::NoInteriorMutability<
    Vec<(OldRegionConstraint<'db>, rustc_type_ir::solve::VisibleForLeakCheck)>,
> {
    salsa::frozen::vec(salsa::frozen::pair(
        OldRegionConstraintDef::immutable_of(),
        salsa::frozen::plain::<rustc_type_ir::solve::VisibleForLeakCheck>(),
    ))
}

fn nested_goals_evidence<'db>()
-> salsa::NoInteriorMutability<Vec<(rustc_type_ir::solve::GoalSource, Goal<'db>)>> {
    salsa::frozen::vec(salsa::frozen::pair(
        salsa::frozen::plain::<rustc_type_ir::solve::GoalSource>(),
        GoalDef::immutable_of(),
    ))
}

fn alias_ty_and_region_binder<'db>() -> salsa::NoInteriorMutability<
    super::Binder<'db, (rustc_type_ir::AliasTy<DbInterner<'db>>, super::Region<'db>)>,
> {
    super::binder::binder_evidence(salsa::frozen::pair(
        super::ty::alias_ty_evidence(),
        <super::Region<'db> as salsa::frozen::Immutable>::immutable(),
    ))
}

#[derive(salsa::Immutable)]
#[immutable(remote = "ExternalConstraintsData<'db>")]
#[allow(dead_code)]
struct ExternalConstraintsDataDef<'db> {
    #[immutable(with = "ExternalRegionConstraintsDef::immutable_of")]
    region_constraints: ExternalRegionConstraints<'db>,
    #[immutable(with = "opaque_types_evidence")]
    opaque_types: Vec<(OpaqueTypeKey<'db>, super::Ty<'db>)>,
    #[immutable(with = "NestedNormalizationGoalsDef::immutable_of")]
    normalization_nested_goals: NestedNormalizationGoals<'db>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "ExternalRegionConstraints<'db>")]
#[allow(dead_code)]
enum ExternalRegionConstraintsDef<'db> {
    Old(
        #[immutable(with = "old_constraints_evidence")]
        Vec<(OldRegionConstraint<'db>, rustc_type_ir::solve::VisibleForLeakCheck)>,
    ),
    NextGen(#[immutable(with = "RegionConstraintDef::immutable_of")] RegionConstraint<'db>),
}

#[derive(salsa::Immutable)]
#[immutable(remote = "OldRegionConstraint<'db>")]
#[allow(dead_code)]
enum OldRegionConstraintDef<'db> {
    Outlives(#[immutable(with = "ArgOutlivesDef::immutable_of")] super::ArgOutlivesPredicate<'db>),
    Eq(
        #[immutable(with = "RegionEqDef::immutable_of")]
        rustc_type_ir::RegionEqPredicate<DbInterner<'db>>,
    ),
}

#[derive(salsa::Immutable)]
#[immutable(remote = "rustc_type_ir::OutlivesPredicate<DbInterner<'db>, super::GenericArg<'db>>")]
#[allow(dead_code)]
pub(super) struct ArgOutlivesDef<'db>(super::GenericArg<'db>, super::Region<'db>);

#[derive(salsa::Immutable)]
#[immutable(remote = "rustc_type_ir::RegionEqPredicate<DbInterner<'db>>")]
#[allow(dead_code)]
struct RegionEqDef<'db>(super::Region<'db>, super::Region<'db>);

#[derive(salsa::Immutable)]
#[immutable(remote = "RegionConstraint<'db>")]
#[allow(dead_code)]
enum RegionConstraintDef<'db> {
    Ambiguity,
    RegionOutlives(super::Region<'db>, super::Region<'db>),
    AliasTyOutlivesViaEnv(
        #[immutable(with = "alias_ty_and_region_binder")]
        super::Binder<'db, (rustc_type_ir::AliasTy<DbInterner<'db>>, super::Region<'db>)>,
    ),
    PlaceholderTyOutlives(super::Ty<'db>, super::Region<'db>),
    And(#[immutable(recursive)] Box<[RegionConstraint<'db>]>),
    Or(#[immutable(recursive)] Box<[RegionConstraint<'db>]>),
}

#[derive(salsa::Immutable)]
#[immutable(remote = "OpaqueTypeKey<'db>")]
#[allow(dead_code)]
pub(super) struct OpaqueTypeKeyDef<'db> {
    def_id: super::OpaqueTyIdWrapper<'db>,
    args: super::GenericArgs<'db>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "Goal<'db>")]
#[allow(dead_code)]
struct GoalDef<'db> {
    param_env: super::ParamEnv<'db>,
    predicate: super::Predicate<'db>,
}

#[derive(salsa::Immutable)]
#[immutable(remote = "rustc_type_ir::solve::NestedNormalizationGoals<DbInterner<'db>>")]
#[allow(dead_code)]
struct NestedNormalizationGoalsDef<'db>(
    #[immutable(with = "nested_goals_evidence")] Vec<(rustc_type_ir::solve::GoalSource, Goal<'db>)>,
);

impl salsa::Frozen for ExternalConstraintsPayload {
    #[inline]
    fn frozen<'a>() -> salsa::NoInteriorMutability<ExternalConstraintsData<'a>> {
        ExternalConstraintsDataDef::immutable_of()
    }
}

impl<'db> Handle<'db> for ExternalConstraints<'db> {
    type Payload = ExternalConstraintsPayload;

    #[inline]
    fn held(&self) -> salsa::Held<'db> {
        self.interned.held()
    }

    #[inline]
    fn stored(&self) -> &ExternalConstraintsData<'static> {
        &self.interned.0
    }
}

impl<'db> ExternalConstraints<'db> {
    #[inline]
    pub fn new(interner: DbInterner<'db>, data: ExternalConstraintsData<'db>) -> Self {
        Self {
            interned: Interned::new_gc(
                ExternalConstraintsInterned(<Self as Handle<'db>>::erase(data)),
                interner.uncollected(),
            ),
        }
    }

    #[inline]
    pub fn inner(&self) -> &ExternalConstraintsData<'db> {
        Handle::payload(self)
    }
}

impl<'db> std::ops::Deref for ExternalConstraints<'db> {
    type Target = ExternalConstraintsData<'db>;

    fn deref(&self) -> &Self::Target {
        self.inner()
    }
}

impl std::fmt::Debug for ExternalConstraints<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner().fmt(f)
    }
}

impl<'db> rustc_type_ir::TypeVisitable<DbInterner<'db>> for ExternalConstraints<'db> {
    fn visit_with<V: rustc_type_ir::TypeVisitor<DbInterner<'db>>>(
        &self,
        visitor: &mut V,
    ) -> V::Result {
        try_visit!(self.region_constraints.visit_with(visitor));
        try_visit!(self.opaque_types.visit_with(visitor));
        self.normalization_nested_goals.visit_with(visitor)
    }
}

impl<'db> rustc_type_ir::TypeFoldable<DbInterner<'db>> for ExternalConstraints<'db> {
    fn try_fold_with<F: rustc_type_ir::FallibleTypeFolder<DbInterner<'db>>>(
        self,
        folder: &mut F,
    ) -> Result<Self, F::Error> {
        Ok(ExternalConstraints::new(
            folder.cx(),
            ExternalConstraintsData {
                region_constraints: self.region_constraints.clone().try_fold_with(folder)?,
                opaque_types: self
                    .opaque_types
                    .iter()
                    .cloned()
                    .map(|opaque| opaque.try_fold_with(folder))
                    .collect::<Result<_, F::Error>>()?,
                normalization_nested_goals: self
                    .normalization_nested_goals
                    .clone()
                    .try_fold_with(folder)?,
            },
        ))
    }
    fn fold_with<F: rustc_type_ir::TypeFolder<DbInterner<'db>>>(self, folder: &mut F) -> Self {
        ExternalConstraints::new(
            folder.cx(),
            ExternalConstraintsData {
                region_constraints: self.region_constraints.clone().fold_with(folder),
                opaque_types: self
                    .opaque_types
                    .iter()
                    .cloned()
                    .map(|opaque| opaque.fold_with(folder))
                    .collect(),
                normalization_nested_goals: self
                    .normalization_nested_goals
                    .clone()
                    .fold_with(folder),
            },
        )
    }
}

fn predefined_opaque_evidence<'db>() -> salsa::NoInteriorMutability<PredefinedOpaque<'db>> {
    salsa::frozen::pair(
        OpaqueTypeKeyDef::immutable_of(),
        <Ty<'db> as salsa::frozen::Immutable>::immutable(),
    )
}
