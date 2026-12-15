//! The lifetime of what is interned.
//!
//! An interned value is stored with no lifetime (its payload is `Payload<'static>`), and handed out
//! as a handle of the borrow `'db` of the database it was made with. That the payload says `'db` where it
//! is read is advisory: it names how long the interner's values live, and an interned value lives until
//! `collect_ty_garbage`, which needs `salsa::Sole` and so cannot run while any `'db` borrow of the database
//! is alive. This module is where that argument is made, once, for every kind of payload.

use std::mem::ManuallyDrop;

/// A handle to an interned value, of the borrow `'db`, whose payload is stored with no lifetime.
///
/// # Safety
///
/// `Payload<'a>` must be the same type for every `'a` but for the lifetimes that only name the
/// borrow of the interner: it must hold no reference that is not to another interned value or to
/// data that it owns, so that what it holds is alive as long as the handle is. The handle must be
/// of a value in a store that is freed only by `collect_ty_garbage`.
pub(crate) unsafe trait Handle<'db>: Sized {
    /// The payload, of the lifetime that the interner's values are named with.
    type Payload<'a>;

    /// The payload as it is stored.
    fn stored(&self) -> &Self::Payload<'static>;

    /// The payload, named with the borrow that this handle is of: the handle is the proof that what it
    /// holds is alive for it, and the result borrows the handle.
    #[inline]
    fn payload(&self) -> &Self::Payload<'db> {
        let stored: *const Self::Payload<'static> = self.stored();
        // SAFETY: By the trait's contract, the payloads differ in no more than the lifetime that names
        // the borrow, and the handle is alive for `'db`, so is what it holds.
        unsafe { &*stored.cast::<Self::Payload<'db>>() }
    }

    /// A payload to be stored: with no lifetime, as the store keeps it. What it holds is alive for as
    /// long as the store keeps it, which is until the interner's values are freed.
    #[inline]
    fn erase(payload: Self::Payload<'db>) -> Self::Payload<'static> {
        let payload = ManuallyDrop::new(payload);
        // SAFETY: By the trait's contract, the two are the same type in all but the lifetime that names
        // the borrow, so they have the same layout, and `payload` is moved out of once, not dropped.
        unsafe { std::ptr::read((&raw const *payload).cast::<Self::Payload<'static>>()) }
    }
}

/// A handle to an interned slice, of the borrow `'db`, whose elements are stored with no lifetime.
///
/// # Safety
///
/// As [`Handle`]: `Db` and `Static` must be the same type but for the lifetimes that only name the
/// borrow of the interner, and the handle must be of a value in a store that is freed only by
/// `collect_ty_garbage`.
pub(crate) unsafe trait SliceHandle<'db, Db, Static: 'db>: Copy {
    /// The elements as they are stored.
    fn stored(self) -> &'db [Static];

    /// The elements, named with the borrow that this handle is of: the handle is the proof that they are alive.
    #[inline]
    fn elements(self) -> &'db [Db] {
        let stored: *const [Static] = self.stored();
        // SAFETY: By the trait's contract, the two are the same type in all but the lifetime that names
        // the borrow, and the handle is alive for `'db`, so are its elements.
        unsafe { &*(stored as *const [Db]) }
    }

    /// Elements to be stored: with no lifetime, as the store keeps them.
    #[inline]
    fn erase(elements: &[Db]) -> &[Static] {
        let elements: *const [Db] = elements;
        // SAFETY: By the trait's contract, the two are the same type in all but the lifetime that names
        // the borrow, so they have the same layout. The elements are copied into the store, which owns them.
        unsafe { &*(elements as *const [Static]) }
    }
}
