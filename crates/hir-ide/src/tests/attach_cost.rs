//! What a query that is called from outside of a query costs, with and without the caller having
//! attached the database once at its entry (`attach_db`), as the IDE does.
//!
//! The query is fetched `RA_BENCH_ROUNDS` times (default 2000) from `fetch_loop`. For instructions,
//! run under callgrind with `--toggle-collect=*fetch_loop*` at two numbers of rounds, once with
//! `RA_ATTACH=1` (the loop is inside `attach_db`) and once without, and divide the difference by the
//! rounds.

use base_db::all_crates;
use hir_def::nameres::crate_def_map;
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::test_db::TestDB;

#[inline(never)]
fn fetch_loop(db: &TestDB, krate: base_db::Crate, rounds: usize) -> usize {
    let mut reached = 0;
    for _ in 0..rounds {
        // A hit: the map was made before, and nothing changed since.
        std::hint::black_box(crate_def_map(db, std::hint::black_box(krate)));
        reached += 1;
    }
    reached
}

#[test]
fn benchmark_top_level_query_fetch() {
    if skip_slow_tests() {
        return;
    }
    let db = TestDB::with_files("//- /main.rs crate:main\npub struct S;\n");
    let krate = *all_crates(&db).first().expect("the fixture has a crate");
    let rounds =
        std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(2000);
    // Made once, so that every fetch that is counted is of a memo.
    fetch_loop(&db, krate, 1);
    let reached = if std::env::var("RA_ATTACH").is_ok() {
        crate::attach_db(&db, || fetch_loop(&db, krate, rounds))
    } else {
        fetch_loop(&db, krate, rounds)
    };
    assert!(reached >= rounds);
}
