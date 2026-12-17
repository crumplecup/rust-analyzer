//! Global `Arc`-based object interning infrastructure.
//!
//! Eventually this should probably be replaced with salsa-based interning.

extern crate ra_ap_rustc_type_ir as rustc_type_ir;

mod gc;
mod intern;
mod pool;
mod pool_slice;
mod symbol;

pub use self::gc::{
    GarbageCollector, GcReport, MarkPooled, collect_garbage, register_pool, register_pool_slice,
};
pub use self::intern::{InternStorage, Internable, Interned, impl_internable};
pub use self::pool::{AsFamily, Entry, PoolOwned, PoolRef, PoolStorage, Pooled, impl_pooled};
pub use self::pool_slice::{
    ElemFamily, Live, Pointee, PoolSlice, PoolSliceOwned, PoolSliceStorage, PooledSlice,
    impl_pooled_slice,
};
pub use self::symbol::{Symbol, symbols as sym};
