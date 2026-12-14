//! A database saved to a file and restored from it: what `analysis-stats --save` writes at the end
//! of a run, and `--restore` starts the next run from, so that what persistence is worth can be
//! measured as a process starts, which is how it is used.
//!
//! The file holds what is kept outside Salsa (the files, the crates, and the paths of the VFS in
//! the order of their ids, which a VFS seeded with them gives the same ids), and then the database.

use std::path::Path;

use anyhow::Context as _;
use ide_db::{
    RootDatabase,
    base_db::{FilesDump, SourceDatabase as _, UniqueCrateData, salsa},
};
use load_cargo::{LoadCargoConfig, load_workspace_into_db_with_vfs};
use proc_macro_api::client::ProcMacroClient;
use project_model::ProjectWorkspace;
use rustc_hash::FxHashMap;
use vfs::{Vfs, VfsPath};

#[derive(serde_derive::Serialize, serde_derive::Deserialize)]
struct Header {
    paths: Vec<String>,
    files: FilesDump,
    crates: Vec<(UniqueCrateData, u64)>,
}

/// What a save did, as `salsa::container` says it.
pub(crate) use ide_db::base_db::salsa::container::{SaveStats, SavedFile};

/// Writes the database, and says what was written. `last` is the file the database was restored
/// from, if it was: what nothing has changed since is copied from it and not encoded again.
pub(crate) fn save(
    db: &mut RootDatabase,
    vfs: &Vfs,
    path: &Path,
    last: Option<&SavedFile>,
) -> anyhow::Result<SaveStats> {
    let header = Header {
        paths: vfs.interned_paths().map(ToString::to_string).collect(),
        files: db.files().dump(),
        crates: db.crates_map().dump(),
    };
    let header = rmp_serde::to_vec(&header)?;
    salsa::container::save(db, &header, last, path)
        .with_context(|| format!("can't write {}", path.display()))
}

/// What a restore gives: the database, the VFS, the proc macro server, and the file it was
/// restored from, which a save of it later is given.
pub(crate) struct Restored {
    pub(crate) db: RootDatabase,
    pub(crate) vfs: Vfs,
    pub(crate) proc_macro: Option<ProcMacroClient>,
    pub(crate) file: SavedFile,
    pub(crate) timing: RestoreTiming,
}

/// Where the time of a restore went.
pub(crate) struct RestoreTiming {
    pub(crate) open: std::time::Duration,
    pub(crate) database: std::time::Duration,
    pub(crate) workspace: std::time::Duration,
    pub(crate) stats: salsa::container::RestoreStats,
}

/// Reads the database, and loads the workspace into it: what has changed since it was saved is
/// what is done again.
pub(crate) fn restore(
    path: &Path,
    ws: ProjectWorkspace,
    extra_env: &FxHashMap<String, Option<String>>,
    load_config: &LoadCargoConfig,
) -> anyhow::Result<Restored> {
    let opening = std::time::Instant::now();
    let file = SavedFile::open(path).with_context(|| format!("can't open {}", path.display()))?;
    let header: Header = rmp_serde::from_slice(&file.host()?)?;
    let open = opening.elapsed();

    let mut db = RootDatabase::empty();
    // The types that are restored are built with the interner of the database that is attached: an
    // empty one, that nothing is asked of.
    let scratch = RootDatabase::empty();
    let restoring = std::time::Instant::now();
    let stats = hir::attach_db(&scratch, || file.restore(&mut db, &|_| true))
        .map_err(|e| anyhow::anyhow!("can't restore the database: {e}"))?;
    let database = restoring.elapsed();
    db.files().restore(header.files);
    db.crates_map().restore(header.crates);

    let mut vfs = Vfs::default();
    for path in header.paths {
        vfs.set_file_contents(VfsPath::new_real_path(path), None);
    }
    let loading = std::time::Instant::now();
    let (vfs, proc_macro) =
        load_workspace_into_db_with_vfs(ws, extra_env, load_config, &mut db, vfs)?;
    let workspace = loading.elapsed();
    Ok(Restored {
        db,
        vfs,
        proc_macro,
        file,
        timing: RestoreTiming { open, database, workspace, stats },
    })
}

/// Says on stderr how large each ingredient of the database is as it is saved, the largest first.
/// It encodes the whole database once more, so it is for finding out where the size of a saved
/// database is.
#[allow(clippy::print_stderr, reason = "this is what the command prints")]
pub(crate) fn print_sizes(db: &mut RootDatabase) {
    let mut sizes = <dyn salsa::Database>::ingredient_sizes(db, &|saved| {
        rmp_serde::to_vec(saved).map_or(0, |bytes| bytes.len())
    });
    let total: usize = sizes.iter().map(|(_, size)| size).sum();
    sizes.sort_by_key(|&(_, size)| std::cmp::Reverse(size));
    eprintln!("Saved size by ingredient ({} MB in all):", total / (1024 * 1024));
    for (name, size) in sizes.iter().take(30) {
        eprintln!(
            "  {:>7.1} MB  {:>5.1}%  {name}",
            *size as f64 / 1048576.0,
            *size as f64 * 100.0 / total as f64
        );
    }
}

/// Says on stderr where the time of a restore went: the file, the database, and the workspace that is loaded into it.
#[allow(clippy::print_stderr, reason = "this is what the command prints")]
pub(crate) fn print_restore(timing: &RestoreTiming) {
    let ms = |d: std::time::Duration| d.as_millis();
    let stats = &timing.stats;
    eprintln!(
        "Restore phases: open {} ms, database {} ms (header {} ms, commit {} ms), workspace {} ms",
        ms(timing.open),
        ms(timing.database),
        stats.start_micros / 1000,
        stats.commit_micros / 1000,
        ms(timing.workspace)
    );
    let read: u64 = stats.ingredients.iter().map(|it| it.read_micros).sum();
    let decode: u64 = stats.ingredients.iter().map(|it| it.decode_micros).sum();
    eprintln!(
        "  {} MB in {} chunks ({} skipped): reading {} ms, building {} ms",
        stats.bytes_read >> 20,
        stats.chunks_restored,
        stats.chunks_skipped,
        read / 1000,
        decode / 1000
    );
    let mut slowest: Vec<_> = stats.ingredients.iter().collect();
    slowest.sort_by_key(|it| std::cmp::Reverse(it.read_micros + it.decode_micros));
    for it in slowest.iter().take(12) {
        eprintln!(
            "    {:>7.1} ms building, {:>6.1} ms reading, {:>6.1} MB  {}",
            it.decode_micros as f64 / 1000.0,
            it.read_micros as f64 / 1000.0,
            it.bytes as f64 / 1048576.0,
            it.name
        );
    }
}

/// Says on stderr which ingredients a save wrote the most of, and how much of each was copied from the file the database was
/// restored from: what is written after a restore of what did not change is what to look for.
#[allow(clippy::print_stderr, reason = "this is what the command prints")]
pub(crate) fn print_written(stats: &SaveStats) {
    let mut written: Vec<_> = stats
        .ingredients
        .iter()
        .map(|it| (it.bytes - it.reused, it))
        .filter(|(written, _)| *written > 0)
        .collect();
    written.sort_by_key(|&(written, _)| std::cmp::Reverse(written));
    let total: u64 = written.iter().map(|(written, _)| written).sum();
    eprintln!(
        "Written by ingredient ({} MB encoded, {} MB copied; the file wrote {} MB, {:?}):",
        total >> 20,
        stats.bytes_reused >> 20,
        stats.bytes_written >> 20,
        stats.mode
    );
    for (written, it) in written.iter().take(20) {
        eprintln!(
            "  {:>7.1} MB written of {:>7.1} MB  (sets {:>6.1} MB, chunks {}/{} copied)  {}",
            *written as f64 / 1048576.0,
            it.bytes as f64 / 1048576.0,
            it.table as f64 / 1048576.0,
            it.chunks_reused,
            it.chunks,
            it.name
        );
    }

    let phases = &stats.phases;
    eprintln!(
        "Save phases: {} ms in all: certify {}, setup {}, ingredients {}, between ingredients {}, teardown {}, finish {}",
        phases.total / 1000,
        phases.certify / 1000,
        phases.before_first / 1000,
        phases.ingredients / 1000,
        phases.between / 1000,
        phases.after_last / 1000,
        phases.finish / 1000
    );
    let mut slowest: Vec<_> = stats.ingredients.iter().collect();
    slowest.sort_by_key(|it| std::cmp::Reverse(it.micros));
    let all: u64 = stats.ingredients.iter().map(|it| it.micros).sum();
    eprintln!("Time by ingredient ({} ms in all):", all / 1000);
    for it in slowest.iter().take(12) {
        eprintln!(
            "  {:>8.1} ms  {:>5.1}%  {}",
            it.micros as f64 / 1000.0,
            it.micros as f64 * 100.0 / all.max(1) as f64,
            it.name
        );
        if let Some(phases) = ide_db::base_db::salsa::save_phases(&it.name) {
            eprintln!("               {phases}");
        }
    }
    // What certifying the memos that are as they were took, which is before any ingredient is written.
    let mut certified: Vec<(u64, String, String)> = stats
        .ingredients
        .iter()
        .filter_map(|it| {
            let phases = ide_db::base_db::salsa::save_phases(&format!("{} certify", it.name))?;
            let millis = phases.split_whitespace().next()?.parse().ok()?;
            Some((millis, it.name.clone(), phases))
        })
        .collect();
    certified.sort_by_key(|(millis, ..)| std::cmp::Reverse(*millis));
    eprintln!("Certifying, by ingredient:");
    for (_, name, phases) in certified.iter().take(6) {
        eprintln!("  {name}: {phases}");
    }
}
