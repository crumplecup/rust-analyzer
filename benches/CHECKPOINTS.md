# Performance checkpoints (the rust-analyzer fork)

This repository and the salsa fork it pins are measured the same way, and are worked on together, so a checkpoint
here is made as one there is (`../salsa/benches/CHECKPOINTS.md` has the method in full): instruction counts, which are the
same from one run to the next, taken at a named commit, against which a later commit is measured. A time is not kept
as a result. A count is compared only with one of a binary built the same way (the same profile and flags).

| | here | in salsa |
|---|---|---|
| the document and the scripts | `benches/CHECKPOINTS.md`, `benches/checkpoint_*.sh` | `benches/CHECKPOINTS.md`, `benches/checkpoint*.sh` |
| the counts of each checkpoint | `benches/checkpoints/<date>-<bench>.tsv` (in git) | `benches/checkpoints/<date>-<bench>.tsv` (in git) |
| the binaries they were taken with | `checkpoint-bins/<date>/` (not in git: the folder is ignored) | `checkpoint-bins/<date>/` (not in git) |

A binary is kept under the name of the commit it was built from (and, here, the salsa commit that this repository pinned
then), so that the next checkpoint is run against it without building the old commit again. Nothing that is wanted later
stays in `target/`: `cargo clean` takes what can be built again, and takes every other file with it. The two repositories
are two halves of one change: a count here is of this commit with the salsa commit in `Cargo.lock`, and the salsa checkpoints
that were taken with a build of this fork (`rust-analyzer-*` in salsa's `checkpoint-bins/`) name the commit of both.

## Where the binaries are

| folder | what is in it |
|---|---|
| `2026-12-13/` | `workload-ra`, the copy of rust-analyzer that `cargo xtask bench-persist` is run on, and `ra-scripts/`, the callgrind and persist scripts of that day (they name files of a `target/` that is gone: a start for new ones) |
| `2026-12-16/` | `hir_ide-*`, the hir-ide test binaries for `checkpoint_hir_ide.sh`: the checkpoint below |

## 2026-12-17: interned slices on the thin pool

Binaries in `checkpoint-bins/2026-12-17/` (all with symbols): `hir_ide-69719b6155-salsa-28989f29` (before: `InternedSlice`),
`hir_ide-8e920635c1-salsa-347fb938` (the slice pool, first cut), `hir_ide+slice_cost-wip-insert_at` (the slice pool with `insert`
taking the storage; the commit after `8e920635c1`), and `hir_ide+slice_cost-*` of the first two, which have the `slice_cost` bench
(`benchmark_interned_slices`: `read_loop` and `intern_loop`, 20 slices of 0 to 4 types per round; count at 100 and 1100 rounds and
divide the difference by 20,000). The counts are in `checkpoints/2026-12-17-hir_ide.tsv` (`before`, `after`, `after2`, and the
`old`/`new` lines of the slice bench).

| bench | before | slice pool | with `insert_at` |
|---|---:|---:|---:|
| slice read (per slice, with the loop) | 11.25 | 11.25 | 11.25 |
| slice intern, already interned (per slice) | 107.15 | 113.75 | 111.95 |
| declared type cold / hit | 17,733 / 288 | 17,692 / 288 | 17,694 / 288 |
| lowering queries cold / hit | 17,151 / 318 | 17,154 / 324 | 17,149 / 324 |
| inference results cold / hit | 545,365 / 882 | 558,070 / 882 | 548,519 / 882 |
| MIR bodies cold / hit | 260,064 / 1,478 | 259,974 / 1,486 | 260,320 / 1,483 |

Reading a slice costs the same. What is left of the intern is code generation: `insert` runs 100 instructions in both builds, and the
new one has about four more around the same hash and probe (a zero-length test, an `lea`, a `jmp` pair). The first cut did the
check that the table is made in the caller, at each call (seven more instructions and three argument moves), which `insert_at`
puts back in the callee. `lowering:hit` (+6 per item) is `GenericPredicates::query_with_diagnostics` calling `attach_query` out of
line: no slice is read there; look at `generic_defaults_with_diagnostics` and `attach_query` in the two binaries if it matters.
Follow-up the same day (`after3`/`after4` in the tsv; binaries `hir_ide+slice_cost-wip-noinline`, `-wip-hash1`): what was tried to close
the two gaps, and what each did.

- `insert` without `#[inline(never)]`: no change (111.95). The old `insert_gc` skipped two zero-length tests that the new one runs
  (4 instructions), and `lea`/`jmp` shuffles: code generation, not work; no caller can pass an empty slice, but the compiler does not
  carry that over the call, and a slice's length has no range (only `NonZero` arguments do), so a type for it would not help.
- One function for the hash of an entry (`hash_entry`, used by the lookup and the rehash of a grown table; a test fills the table
  past its first size and finds every slice again): neutral, 111.95. `HeaderWithLength` already hashed only its header, so the
  length was never hashed twice. Kept for the single definition.
- `salsa::attach::attach_query` is `#[inline(always)]` (salsa `b65b7f7e`): lowering hit 324 -> 323, `.text` 51.93 MB -> 51.79 MB
  (smaller). The rest of `lowering:hit` (+5 per item, 1,920 calls of the `GenericPredicates` query in a round) is that the old build's
  wrapper of that query was a single `jmp` into a body that the compiler had folded with the other queries' (callgrind: 1 instruction,
  1,920 total); the new wrapper has its own 37.
- Whole benches on `-wip-hash1`: declared type cold +0.05%, lowering cold +0.06% / hit +1.57%, inference cold +0.70% / hit 0.0%,
  MIR cold +0.12% / hit +0.34%. Slice intern 111.95 (107.15 before), read 11.25 (11.25).

- An explicit empty-slice branch at the top of `insert` (the empty slice has its own cold copy, `insert_empty`): the hot path then
  runs one zero-length test where it ran two, and the two inside the hash and the comparison go. Slice intern **109.55** per slice
  (`after5`; 107.15 before the pool, 111.95 without it), read 11.25 (equal). Whole benches: declared type cold +0.05%, lowering
  cold +0.05% / hit +1.57%, inference cold +0.65%, MIR cold +0.01% / hit +0.34%; `.text` 51,813,646 (+24 KB for the cold copies).
  What is left of the intern gap (+2.4, +2.2%) is that test, which `new_from_slice` has made already: the compiler does not carry
  "not empty" over the call. Binary `hir_ide+slice_cost-wip-emptybranch`.

Found with `valgrind --dump-instr=yes --toggle-collect='*intern_loop*'`, expanding the compressed addresses of the file and
disassembling with `objdump` the instructions that run once per call.

## 2026-12-16: the cost benches, before and after the types hold borrowed handles

    CARGO_PROFILE_RELEASE_DEBUG=1 cargo test --release -p hir-ide --no-run --message-format=json
    benches/checkpoint_hir_ide.sh <hir-ide test binary> <label> [bench...] > benches/checkpoints/<date>-hir_ide.tsv

The binary is the `executable` that cargo names for the `hir-ide` unit tests (the newest file of `target/release/deps` is
not always it: check that `<binary> --list` has the benches). The benches are the tests of `crates/hir-ide/src/tests/*_cost.rs`;
each asks for a result of a few dozen items once (`cold`: making it, and keeping it) and again (`hit`), and the script counts
only the loop of each in one run of valgrind. `DRY=1` runs them without valgrind, to see that a binary has them. Two
binaries are compared with `join -j1 <(cut -f2,3 a.tsv) <(cut -f2,3 b.tsv)`. A binary that does not have a bench is left out of
its file, and the numbers are per item: the same bench has the same items in every commit that has it.

The binaries kept in `checkpoint-bins/2026-12-16/`, and what the file `checkpoints/2026-12-16-hir_ide.tsv` has of each:

| file | rust-analyzer | salsa | has |
|---|---|---|---|
| `hir_ide-e433ab71fd-salsa-4aa3f14e` | `e433ab71fd`, a const's declared type held as a count | `4aa3f14e` | declared type |
| `hir_ide-364fd23572-salsa-4aa3f14e` | `364fd23572`, all the lowering queries migrated | `4aa3f14e` | lowering |
| `hir_ide-364fd23572+infer_cost-salsa-4aa3f14e` | the same with the inference bench file added | `4aa3f14e` | inference |
| `hir_ide-6254210e9d-salsa-7d7e9bd5` | `6254210e9d`, inference holds handles | `7d7e9bd5` | inference |
| `hir_ide-33470bee9b-salsa-52245c5e` | `33470bee9b`, no counted twin of a type is left | `52245c5e` | all four |

The first four have symbols (`CARGO_PROFILE_RELEASE_DEBUG=1`, 502 MB); the last has none (95 MB), which does not change a
count. Measured as a pair against the same kind of build, a release with the same flags:

| bench | | before | after | |
|---|---|---:|---:|---:|
| declared type (`e433ab71fd`) | hit | 289.11 | 289.11 | 0.0% |
| | cold | 17,969 | 17,720 | -1.4% |
| lowering queries (`364fd23572`) | hit | 323.90 | 323.90 | 0.0% |
| | cold | 17,087 | 17,081 | 0.0% |
| inference results (`364fd23572`) | hit | 935.39 | 881.20 | -5.8% |
| | cold | 551,065 | 558,503 | +1.3% |
| MIR bodies (`364fd23572`, a debug build of each) | hit | 13,083 | 12,580 | -3.8% |
| | cold | 3,619,698 | 3,535,977 | -2.3% |

`6254210e9d` measures 881.17 hit and 547,436 cold, so the +1.3% of cold inference came after it. It was looked into and not
explained: the number of calls of every function of the solver is the same in both, and what differs is that
`RawVec::finish_grow` is a call in one and inlined in the other. It was accepted as it is; if it shows up as a cost, start from
those two binaries (`valgrind --toggle-collect='*cold_loop*'` on `benchmark_inference_results` and compare the calls). The
MIR bench is measured in debug builds, which are not kept: its first release count is the one of the last binary above.

The interner that is for a crate (`8e5a6f7d64`..`dad67a25db`, binaries `hir_ide-<commit>-salsa-52245c5e`) is neutral on lowering,
inference and the hit of declared types, and `declared_type:cold` is 18,035 against 17,719 (+1.8%). All of the 39.9k extra
instructions are in one call, the first construction of the table of default types, which is 45% of that count and is not per
item; it does not use the interner, and `6311079305` (17,723) is flat, so it came in with one of the last two commits. It was
accepted as it is. If it shows up as a cost, take the profiles of `hir_ide-6311079305-salsa-52245c5e` and
`hir_ide-dad67a25db-salsa-52245c5e` under `--toggle-collect='*cold_loop*'` on `benchmark_declared_type` and compare the callees
of `default_types::{closure#0}`; or make the bench build the default types before the loop, and count both binaries again.

Two ways to measure that this checkpoint tells of not to use: counts of a debug build against a release build differ
by a factor of twenty and mean nothing; and `ls -t` on `target/release/deps` picked a binary that did not have the bench
that was being measured.
