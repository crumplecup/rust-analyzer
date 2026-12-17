//! The lifetime of what is interned.
//!
//! An interned value is stored with no lifetime (its payload is `Payload<'static>`), and handed out
//! as a handle of the borrow `'db` of the database it was made with. That the payload says `'db` where it
//! is read is advisory: it names how long the interner's values live, and an interned value lives until
//! `collect_ty_garbage`, which needs `salsa::Sole` and so cannot run while any `'db` borrow of the database
//! is alive.
//!
//! The change of the lifetime is made by salsa's [`salsa::Erasure`], on bounds that the compiler checks: a payload is a
//! [`salsa::Family`] of the lifetime, and the collection visits every field of it ([`GenericTypeVisitable`] is the
//! contract that says so, which [`salsa::Erasure::walked`] asks for), so what a handle of `'db` holds is kept as long as
//! the handle is. The elements of a slice are [`salsa::Covariant`], which is read shorter as a coercion.

use rustc_type_ir::GenericTypeVisitable;
use salsa::{Erasure, Family};

/// Makes the marker of a payload, as a family of the lifetime that names the borrow of the interner:
/// `payload!(TyPayload<'a> = WithCachedTypeInfo<TyKind<'a>>);`.
macro_rules! payload {
    ($name:ident <$l:lifetime> = $ty:ty) => {
        pub(crate) struct $name;

        impl salsa::Family for $name {
            type At<$l> = $ty;
        }
    };
}
pub(crate) use payload;

/// Makes the marker of an element of a slice, which is covariant in the lifetime: the impl of `salsa::Covariant` is
/// `x`, which the compiler accepts only if it is so.
macro_rules! element {
    ($name:ident <$l:lifetime> = $ty:ty) => {
        $crate::next_solver::relife::element!(@ $name<$l> = $ty; {
            <<$name as salsa::Family>::At<'a> as salsa::frozen::Immutable>::immutable()
        });
    };
    // An element that holds no lifetime: nothing of a shorter one can be written into it.
    ($name:ident <$l:lifetime> = $ty:ty, static_type) => {
        $crate::next_solver::relife::element!(@ $name<$l> = $ty; { salsa::frozen::static_type::<$ty>() });
    };
    (@ $name:ident <$l:lifetime> = $ty:ty; $evidence:block) => {
        $crate::next_solver::relife::payload!($name<$l> = $ty);

        impl salsa::Frozen for $name {
            #[inline]
            fn frozen<'a>() -> salsa::NoInteriorMutability<<Self as salsa::Family>::At<'a>> {
                $evidence
            }
        }

        impl salsa::Covariant for $name {
            #[inline]
            fn shrink<'s, 'l: 'd, 'd: 's>(
                x: &'s <Self as salsa::Family>::At<'l>,
            ) -> &'s <Self as salsa::Family>::At<'d> {
                x
            }

            #[inline]
            fn shrink_slice<'s, 'l: 'd, 'd: 's>(
                x: &'s [<Self as salsa::Family>::At<'l>],
            ) -> &'s [<Self as salsa::Family>::At<'d>] {
                x
            }
        }
    };
}
pub(crate) use element;

/// A handle to an interned value, of the borrow `'db`, whose payload is stored with no lifetime.
pub(crate) trait Handle<'db>: Sized + 'db
where
    for<'a> <Self::Payload as Family>::At<'a>: GenericTypeVisitable<salsa::Marker> + 'a,
{
    /// The payload, as a family of the lifetime that the interner's values are named with.
    type Payload: Family + salsa::Frozen;

    /// The payload as it is stored.
    fn stored(&self) -> &<Self::Payload as Family>::At<'static>;

    /// The evidence that the value is alive for `'db`, which the handle carries.
    fn held(&self) -> salsa::Held<'db>;

    /// The payload, named with the borrow that this handle is of: the handle is the proof that what it
    /// holds is alive for it.
    #[inline]
    fn payload(&self) -> &<Self::Payload as Family>::At<'db> {
        Erasure::<Self::Payload>::walked().restore_held(self.stored(), self.held())
    }

    /// A payload to be stored: with no lifetime, as the store keeps it. What it holds is alive for as
    /// long as the store keeps it, which is until the interner's values are freed.
    #[inline]
    fn erase(
        payload: <Self::Payload as Family>::At<'db>,
    ) -> <Self::Payload as Family>::At<'static> {
        Erasure::<Self::Payload>::walked().erase(payload)
    }
}

/// A handle to an interned slice, of the borrow `'db`, whose elements are stored with no lifetime.
pub(crate) trait SliceHandle<'db>: Copy + 'db
where
    for<'a> <Self::Element as Family>::At<'a>: GenericTypeVisitable<salsa::Marker> + 'a,
{
    /// An element, as a family of the lifetime that the interner's values are named with.
    type Element: Family + salsa::Frozen;

    /// The elements as they are stored.
    fn stored(self) -> &'db [<Self::Element as Family>::At<'static>];

    /// The elements, named with the borrow that this handle is of: what makes them alive is that the handle is.
    ///
    /// Elements that are [`salsa::Covariant`] are read as a coercion, which needs no evidence; the others
    /// (`rustc_type_ir` aggregates, which are invariant in the lifetime) are read with the handle's evidence.
    fn elements(self) -> &'db [<Self::Element as Family>::At<'db>];

    /// Elements to be stored: with no lifetime, as the store keeps them.
    #[inline]
    fn erase<'s>(
        elements: &'s [<Self::Element as Family>::At<'db>],
    ) -> &'s [<Self::Element as Family>::At<'static>] {
        Erasure::<Self::Element>::walked().erase_slice(elements)
    }
}
