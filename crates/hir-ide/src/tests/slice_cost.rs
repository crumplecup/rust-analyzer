//! What reading an interned slice costs, and what interning one that is already interned costs: `Tys::as_slice()` and
//! `Tys::new_from_slice()`.
//!
//! Run under callgrind with `--toggle-collect=*read_loop*` (and `*intern_loop*`) at two numbers of `RA_BENCH_ROUNDS` and
//! divide the difference by the rounds and the slices.

use rustc_type_ir::{FloatTy, IntTy, UintTy};
use test_fixture::WithFixture;
use test_utils::skip_slow_tests;

use crate::{
    next_solver::{DbInterner, Ty, Tys},
    test_db::TestDB,
};

#[inline(never)]
fn read_loop(slices: &[Tys<'_>], rounds: usize) -> usize {
    let mut reached = 0;
    for _ in 0..rounds {
        for &tys in slices {
            let read = std::hint::black_box(tys).as_slice();
            reached += std::hint::black_box(read).len();
        }
    }
    reached
}

#[inline(never)]
fn intern_loop<'db>(interner: DbInterner<'db>, values: &[Vec<Ty<'db>>], rounds: usize) -> usize {
    let mut reached = 0;
    for _ in 0..rounds {
        for value in values {
            let tys = Tys::new_from_slice(interner, std::hint::black_box(value));
            reached += std::hint::black_box(tys).len();
        }
    }
    reached
}

#[test]
fn benchmark_interned_slices() {
    if skip_slow_tests() {
        return;
    }
    let db = TestDB::with_files("//- /main.rs crate:main\npub struct S;\n");
    let interner = DbInterner::new_with(&db, db.test_crate());
    let tys = [
        Ty::new_int(interner, IntTy::I32),
        Ty::new_uint(interner, UintTy::U8),
        Ty::new_float(interner, FloatTy::F64),
        Ty::new_int(interner, IntTy::I64),
    ];
    let values: Vec<Vec<Ty<'_>>> = (0..=4usize)
        .flat_map(|len| (0..4usize).map(move |start| (len, start)))
        .map(|(len, start)| (0..len).map(|i| tys[(start + i) % tys.len()]).collect())
        .collect();
    let slices: Vec<Tys<'_>> = values.iter().map(|it| Tys::new_from_slice(interner, it)).collect();
    let rounds =
        std::env::var("RA_BENCH_ROUNDS").ok().and_then(|it| it.parse().ok()).unwrap_or(2000);
    let total: usize = values.iter().map(Vec::len).sum();
    assert_eq!(read_loop(&slices, rounds), rounds * total);
    assert_eq!(intern_loop(interner, &values, rounds), rounds * total);
}
