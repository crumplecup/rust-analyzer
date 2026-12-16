//! Handling of trait solver errors and converting them to errors `hir` can pass to `ide-diagnostics`.
//!
//! Note that we also have [`crate::next_solver::infer::errors`], which takes the raw [`NextSolverError`],
//! and converts it into [`FulfillmentError`] that contains more details.
//!
//! [`NextSolverError`]: crate::next_solver::fulfill::NextSolverError

use macros::SerializeIndexed;
use macros::{TypeFoldable, TypeVisitable};
use rustc_type_ir::{PredicatePolarity, inherent::IntoKind};
use salsa::SalsaValue;

use crate::{
    Span,
    next_solver::{
        ClauseKind, DbInterner, HeldTraitRef, PredicateKind, TraitPredicate,
        infer::{
            errors::{FulfillmentError, FulfillmentErrorCode},
            select::SelectionError,
        },
        saved,
    },
};

#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct SolverDiagnostic<'db> {
    pub span: Span,
    pub kind: SolverDiagnosticKind<'db>,
}

#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    SerializeIndexed,
    serde::Deserialize,
)]
pub enum SolverDiagnosticKind<'db> {
    TraitUnimplemented {
        trait_predicate: HeldTraitPredicate<'db>,
        parent_trait_predicates: Vec<HeldTraitPredicate<'db>>,
    },
}

#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    TypeVisitable,
    TypeFoldable,
    SalsaValue,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct HeldTraitPredicate<'db> {
    pub trait_ref: HeldTraitRef<'db>,
    #[serde(with = "saved::polarity")]
    pub polarity: PredicatePolarity,
}

impl<'db> HeldTraitPredicate<'db> {
    #[inline]
    pub fn get(&self, interner: DbInterner<'db>) -> TraitPredicate<'db> {
        TraitPredicate { polarity: self.polarity, trait_ref: self.trait_ref.get(interner) }
    }
}

impl<'db> SolverDiagnostic<'db> {
    pub fn from_fulfillment_error(error: &FulfillmentError<'db>) -> Option<Self> {
        let span = error.obligation.cause.span();
        if span.is_dummy() {
            return None;
        }

        // FIXME: Handle more error kinds.
        let kind = match &error.code {
            FulfillmentErrorCode::Select(SelectionError::Unimplemented) => {
                match error.obligation.predicate.kind().skip_binder() {
                    PredicateKind::Clause(ClauseKind::Trait(trait_pred)) => {
                        handle_trait_unimplemented(error, trait_pred)?
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(SolverDiagnostic { span, kind })
    }
}

fn handle_trait_unimplemented<'db>(
    error: &FulfillmentError<'db>,
    trait_pred: TraitPredicate<'db>,
) -> Option<SolverDiagnosticKind<'db>> {
    let trait_predicate = HeldTraitPredicate {
        trait_ref: HeldTraitRef::new(trait_pred.trait_ref),
        polarity: trait_pred.polarity,
    };

    let mut parent_trait_predicates = error
        .parent_trait_obligations
        .iter()
        .filter_map(|predicate| predicate.as_trait_clause())
        .map(|trait_predicate| {
            let trait_predicate = trait_predicate.skip_binder();
            HeldTraitPredicate {
                trait_ref: HeldTraitRef::new(trait_predicate.trait_ref),
                polarity: trait_predicate.polarity,
            }
        })
        .collect::<Vec<_>>();
    parent_trait_predicates.reverse();

    Some(SolverDiagnosticKind::TraitUnimplemented { trait_predicate, parent_trait_predicates })
}
