//! What the counted twin of a type costs next to the handle, with one thread and with many.
//!
//! A stored type holds a count of the interned value, so storing, cloning and dropping one is an atomic
//! increment or decrement of a count that every thread that holds the same type shares: the most used
//! types (`bool`, `usize`, the error type) are held by everything. The handle is `Copy` and counts nothing.
//! The instruction counts of the two do not differ much; what is measured here is time, which the shared
//! cache line decides. Run with `RUN_SLOW_TESTS=1`, and `RA_BENCH_ROUNDS` to change the work.

use std::hint::black_box;
use std::time::{Duration, Instant};

use test_utils::skip_slow_tests;

use crate::next_solver::{DbInterner, Ty, TyKind};
use crate::test_db::TestDB;

fn time(threads: usize, rounds: usize, work: impl Fn() + Sync) -> Duration {
    let start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                for _ in 0..rounds {
                    work();
                }
            });
        }
    });
    start.elapsed()
}

#[test]
#[allow(clippy::print_stderr)] // The measurement is the output.
fn benchmark_stored_type_contention() {
    if skip_slow_tests() {
        return;
    }
    let db = TestDB::default();
    let interner = DbInterner::new_no_crate(&db);
    let rounds: usize =
        std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(2_000_000);
    let popular = Ty::new(interner, TyKind::Bool);
    let stored = popular.store();
    let many = std::thread::available_parallelism().map_or(4, |it| it.get()).min(16);

    for threads in [1, many] {
        // What a query result that holds the type costs to be copied: a clone of the counted twin, and its drop.
        let counted = time(threads, rounds, || {
            let held = black_box(&stored).clone();
            black_box(&held);
        });
        // The handle, which is the same value, copied.
        let handle = time(threads, rounds, || {
            let copy = black_box(popular);
            black_box(&copy);
        });
        let per = |it: Duration| it.as_nanos() as f64 / rounds as f64;
        eprintln!(
            "threads {threads:>2}: counted {:>8.2} ns/op, handle {:>8.2} ns/op, ratio {:>6.1}x",
            per(counted),
            per(handle),
            per(counted) / per(handle).max(0.01)
        );
    }
}
