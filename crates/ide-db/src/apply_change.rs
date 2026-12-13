//! Applies changes to the IDE state transactionally.

use std::time::{Duration, Instant};

use profile::Bytes;
use salsa::Database as _;

use crate::{ChangeWithProcMacros, RootDatabase};

impl RootDatabase {
    pub fn apply_change(&mut self, change: ChangeWithProcMacros) -> Duration {
        let _p = tracing::info_span!("RootDatabase::apply_change").entered();
        let now = Instant::now();
        self.trigger_cancellation();
        let elapsed = now.elapsed();
        tracing::trace!("apply_change {:?}", change);
        change.apply(self);
        elapsed
    }

    // Feature: Memory Usage
    //
    // Prints what salsa holds, by query and by struct: how many of each there are, and the bytes of their values and of salsa's
    // record of them (and the bytes their values hold on the heap, for the queries that say how to count them). This is salsa's
    // own accounting, and nothing is cleared to take it.
    //
    // | Editor  | Action Name |
    // |---------|-------------|
    // | VS Code | **rust-analyzer: Memory Usage**
    /// What the database holds, largest first: for each query and each struct, a name, the bytes it takes and how many there are.
    ///
    /// The bytes are what salsa counts: the values and its own record of them, and what the values hold on the heap where the
    /// query says how to count that (`heap_size`). The names say which: `query` or `struct`.
    pub fn per_query_memory_usage(&mut self) -> Vec<(String, Bytes, usize)> {
        let db: &mut dyn salsa::Database = self;
        let info = db.memory_usage();
        let mut acc: Vec<(String, Bytes, usize)> = Vec::new();
        for (kind, info) in info
            .queries
            .values()
            .map(|info| ("query", info))
            .chain(info.structs.iter().map(|info| ("struct", info)))
        {
            let bytes = info.size_of_fields()
                + info.size_of_metadata()
                + info.heap_size_of_fields().unwrap_or(0);
            acc.push((
                format!("{kind} {}", info.debug_name()),
                Bytes::new(bytes as isize),
                info.count(),
            ));
        }
        acc.sort_by_key(|it| std::cmp::Reverse(it.1));
        acc
    }
}
