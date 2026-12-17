//! The lifetime of what is interned.
//!
//! An interned value is stored with no lifetime (its payload is `Payload<'static>`), and handed out
//! as a handle of the borrow `'db` of the database it was made with. That the payload says `'db` where it
//! is read is advisory: it names how long the interner's values live, and an interned value lives until
//! `collect_ty_garbage`, which needs `salsa::Sole` and so cannot run while any `'db` borrow of the database
//! is alive.
//!
//! The change of the lifetime is made by salsa's [`salsa::Erasure`], and the proof that it is allowed is made
//! here, once, for every kind of payload: a payload is a family of the lifetime ([`PayloadOf`]), and the collection
//! visits every field of it ([`GenericTypeVisitable`] is the contract that says so, and the bound of `PayloadOf::At`
//! checks that the payload has it), so what a handle of `'db` holds is kept as long as the handle is.

use std::marker::PhantomData;

use intern::GarbageCollector;
use rustc_type_ir::GenericTypeVisitable;
use salsa::Erasure;

/// A payload (or an element of the payload of a slice) as a family of the lifetime that names the borrow of the
/// interner: `At<'a>` is the type at each lifetime, and the collection visits every field of it.
pub(crate) trait PayloadOf {
    type At<'a>: GenericTypeVisitable<GarbageCollector> + 'a;
}

/// Makes the marker of a payload: `payload!(TyPayload<'a> = WithCachedTypeInfo<TyKind<'a>>);`.
macro_rules! payload {
    ($name:ident <$l:lifetime> = $ty:ty) => {
        pub(crate) struct $name;

        impl $crate::next_solver::relife::PayloadOf for $name {
            type At<$l> = $ty;
        }
    };
}
pub(crate) use payload;

/// A payload as a family of salsa's.
pub(crate) struct Visiting<P>(PhantomData<fn() -> P>);

impl<P: PayloadOf> salsa::Family for Visiting<P> {
    type At<'a> = P::At<'a>;
}

// SAFETY: `PayloadOf::At` is `GenericTypeVisitable` for the collector at every lifetime, which is an unsafe trait
// whose contract is that every field is visited, so the walk that the collection makes from a value that it keeps
// reaches every handle that the value holds.
unsafe impl<P: PayloadOf> salsa::Walked for Visiting<P> {}

/// A handle to an interned value, of the borrow `'db`, whose payload is stored with no lifetime.
pub(crate) trait Handle<'db>: Sized + 'db {
    /// The payload, as a family of the lifetime that the interner's values are named with.
    type Payload: PayloadOf;

    /// The payload as it is stored.
    fn stored(&self) -> &<Self::Payload as PayloadOf>::At<'static>;

    /// The evidence that the value is alive for `'db`, which the handle carries.
    fn held(&self) -> salsa::Held<'db>;

    /// The payload, named with the borrow that this handle is of: the handle is the proof that what it
    /// holds is alive for it.
    #[inline]
    fn payload(&self) -> &<Self::Payload as PayloadOf>::At<'db> {
        Erasure::<Visiting<Self::Payload>>::walked().restore_held(self.stored(), self.held())
    }

    /// A payload to be stored: with no lifetime, as the store keeps it. What it holds is alive for as
    /// long as the store keeps it, which is until the interner's values are freed.
    #[inline]
    fn erase(
        payload: <Self::Payload as PayloadOf>::At<'db>,
    ) -> <Self::Payload as PayloadOf>::At<'static> {
        Erasure::<Visiting<Self::Payload>>::walked().erase(payload)
    }
}

/// A handle to an interned slice, of the borrow `'db`, whose elements are stored with no lifetime.
pub(crate) trait SliceHandle<'db>: Copy + 'db {
    /// An element, as a family of the lifetime that the interner's values are named with.
    type Element: PayloadOf;

    /// The elements as they are stored.
    fn stored(self) -> &'db [<Self::Element as PayloadOf>::At<'static>];

    /// The evidence that the value is alive for `'db`, which the handle carries.
    fn held(self) -> salsa::Held<'db>;

    /// The elements, named with the borrow that this handle is of: the handle is the proof that they are alive.
    #[inline]
    fn elements(self) -> &'db [<Self::Element as PayloadOf>::At<'db>] {
        Erasure::<Visiting<Self::Element>>::walked().restore_held_slice(self.stored(), self.held())
    }

    /// Elements to be stored: with no lifetime, as the store keeps them.
    #[inline]
    fn erase<'s>(
        elements: &'s [<Self::Element as PayloadOf>::At<'db>],
    ) -> &'s [<Self::Element as PayloadOf>::At<'static>] {
        Erasure::<Visiting<Self::Element>>::walked().erase_slice(elements)
    }
}
