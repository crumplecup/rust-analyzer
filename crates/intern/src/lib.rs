//! Global `Arc`-based object interning infrastructure.
//!
//! Eventually this should probably be replaced with salsa-based interning.

extern crate ra_ap_rustc_type_ir as rustc_type_ir;

mod gc;
mod intern;
mod intern_slice;
mod pool;
mod symbol;

pub use self::gc::{
    Collected, CollectedSlice, GarbageCollector, GcReport, MarkInterned, MarkPooled,
    collect_garbage, register_pool, register_slice_storage, register_storage,
};
pub use self::intern::{InternStorage, Internable, Interned, InternedRef, impl_internable};
pub use self::intern_slice::{
    InternSliceStorage, InternedSlice, InternedSliceRef, SliceInternable, impl_slice_internable,
};
pub use self::pool::{AsFamily, Entry, PoolOwned, PoolRef, PoolStorage, Pooled, impl_pooled};
pub use self::symbol::{Symbol, symbols as sym};
