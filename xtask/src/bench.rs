//! `cargo xtask bench-compare`: builds of rust-analyzer measured against one another on the same work.
//!
//! What it runs is `rust-analyzer analysis-stats <workload>`, which reports what it costs as
//! `METRIC` lines (the same that `cargo xtask metrics` reads). Each build runs each workload the
//! same number of times, and in turn, with the order rotated each round so that no build is always
//! the first or the last. Each also runs once before the rounds that are counted, since the first run
//! on a tree is not like the ones after it.
//!
//! Instructions are what two builds are compared by: they do not move with what else the machine is
//! doing, where time does. They still move, by up to a percent or two, with how a build happens to
//! lay its code out, which is why the spread of the runs is said beside each ratio: a change of that
//! size between two builds is not one of the code.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, bail};
use xshell::{Shell, cmd};

use crate::{flags, metrics::parse_metrics};

/// What the builds are compared by.
const DECIDING: &str = "total instructions";

/// What is said of each build, in this order, when it reports it.
const SHOWN: &[&str] = &[
    "total instructions",
    "total time",
    "total memory",
    "restore time",
    "save time",
    "saved size",
    "saved size copied",
    "saved size written",
    "saved how",
    "saved chunks",
    "saved chunks copied",
    "item tree time",
    "crate def map time",
    "body lowering time",
    "inference time",
];

struct Build {
    label: String,
    path: PathBuf,
}

impl Build {
    fn parse(arg: &str) -> anyhow::Result<Build> {
        let Some((label, path)) = arg.split_once('=') else {
            bail!("`{arg}` is not `label=path`");
        };
        let path = Path::new(path)
            .canonicalize()
            .with_context(|| format!("there is no build at `{path}`"))?;
        Ok(Build { label: label.to_owned(), path })
    }
}

/// What a build took, for one metric of one workload, in every round.
#[derive(Default)]
struct Samples {
    values: Vec<u64>,
    unit: String,
}

impl Samples {
    fn median(&self) -> f64 {
        let mut values = self.values.clone();
        values.sort_unstable();
        let mid = values.len() / 2;
        if values.len() % 2 == 1 {
            values[mid] as f64
        } else {
            (values[mid - 1] as f64 + values[mid] as f64) / 2.0
        }
    }

    /// How far apart the rounds were, as a share of the median.
    fn spread(&self) -> f64 {
        let (Some(min), Some(max)) = (self.values.iter().min(), self.values.iter().max()) else {
            return 0.0;
        };
        (*max - *min) as f64 / self.median().max(1.0) * 100.0
    }
}

/// Workload, then build, then metric.
type Measurements = BTreeMap<(String, String, String), Samples>;

impl flags::BenchCompare {
    pub(crate) fn run(self, sh: &Shell) -> anyhow::Result<()> {
        let builds =
            self.builds.iter().map(|it| Build::parse(it)).collect::<anyhow::Result<Vec<_>>>()?;
        if builds.is_empty() {
            bail!("give the builds to compare, as `label=path`");
        }
        let labels: Vec<_> = builds.iter().map(|it| it.label.as_str()).collect();
        if labels.iter().enumerate().any(|(i, it)| labels[..i].contains(it)) {
            bail!("two builds have the same label");
        }
        let workloads =
            if self.workload.is_empty() { vec!["self".to_owned()] } else { self.workload.clone() };
        let rounds = self.rounds.unwrap_or(3).max(1);

        let mut measurements = Measurements::new();
        for workload in &workloads {
            let target = workload_path(sh, workload)?;
            // Each build runs once before the rounds that are counted. The first run on a tree
            // is not like the ones after it: it is the one that makes what the others find
            // (the build scripts' output, the files in the cache of the machine).
            for build in &builds {
                eprintln!("[{workload}] warming up: {}", build.label);
                let _env = sh.push_env("RA_METRICS", "1");
                let path = &build.path;
                cmd!(sh, "{path} -q analysis-stats {target}").quiet().ignore_stdout().run()?;
            }
            for round in 0..rounds {
                for turn in 0..builds.len() {
                    let build = &builds[(turn + round) % builds.len()];
                    eprintln!(
                        "[{workload}] round {}/{rounds}: {} ({})",
                        round + 1,
                        build.label,
                        build.path.display()
                    );
                    let _env = sh.push_env("RA_METRICS", "1");
                    let path = &build.path;
                    let output = cmd!(sh, "{path} -q analysis-stats {target}").read()?;
                    let metrics = parse_metrics(&output);
                    if metrics.is_empty() {
                        bail!("`{}` reported no metrics on `{workload}`", build.label);
                    }
                    for (metric, value, unit) in metrics {
                        let key = (workload.clone(), build.label.clone(), metric.to_owned());
                        let samples = measurements.entry(key).or_default();
                        samples.values.push(value);
                        unit.clone_into(&mut samples.unit);
                    }
                }
            }
        }

        report(&labels, &workloads, &measurements, rounds);

        let out = match &self.out {
            Some(out) => PathBuf::from(out),
            None => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                PathBuf::from(format!("target/bench/{now}.json"))
            }
        };
        if let Some(dir) = out.parent() {
            fs::create_dir_all(dir)?;
        }
        let revision = cmd!(sh, "git rev-parse HEAD").read()?;
        fs::write(&out, to_json(&revision, &measurements))?;
        eprintln!("\nWritten to {}", out.display());
        Ok(())
    }
}

/// `self` is this tree, which changes as it is worked on: compare what is measured in one run, not
/// between runs, unless it is of a benchmark of rustc-perf (at a revision that `metrics` pins).
fn workload_path(sh: &Shell, workload: &str) -> anyhow::Result<PathBuf> {
    let root = sh.current_dir();
    let path = if workload == "self" {
        root
    } else {
        let bench =
            root.join("target/metrics/rustc-perf/collector/compile-benchmarks").join(workload);
        if bench.exists() { bench } else { PathBuf::from(workload) }
    };
    path.canonicalize().with_context(|| format!("there is no workload at `{}`", path.display()))
}

fn report(labels: &[&str], workloads: &[String], measurements: &Measurements, rounds: usize) {
    for workload in workloads {
        println!(
            "\n{workload}  ({rounds} rounds, ratio to `{}`, then the spread of the rounds)",
            labels[0]
        );
        let metrics = SHOWN.iter().copied().filter(|metric| {
            measurements.contains_key(&(
                workload.clone(),
                labels[0].to_owned(),
                (*metric).to_owned(),
            ))
        });
        for metric in metrics {
            let mut line = format!("  {metric:<20}");
            let base = measurements
                .get(&(workload.clone(), labels[0].to_owned(), metric.to_owned()))
                .map(Samples::median);
            for label in labels {
                let key = (workload.clone(), (*label).to_owned(), metric.to_owned());
                let Some(samples) = measurements.get(&key) else { continue };
                let median = samples.median();
                let ratio = match base {
                    Some(base) if *label != labels[0] && base > 0.0 => {
                        format!(" {:+.1}%", (median / base - 1.0) * 100.0)
                    }
                    _ => String::new(),
                };
                line += &format!(
                    "  {label} {}{ratio} ±{:.1}%",
                    humanize(median, &samples.unit),
                    samples.spread()
                );
            }
            println!("{line}{}", if metric == DECIDING { "  <- decides" } else { "" });
        }
    }
}

fn humanize(value: f64, unit: &str) -> String {
    match unit {
        "#instr" if value >= 1e9 => format!("{:.2}G", value / 1e9),
        "#instr" => format!("{:.1}M", value / 1e6),
        unit => format!("{value:.0}{unit}"),
    }
}

/// The medians as `cargo xtask metrics` writes its measurements, and every round beside them.
fn to_json(revision: &str, measurements: &Measurements) -> String {
    let mut buf = String::new();
    {
        let mut obj = write_json::object(&mut buf);
        obj.string("revision", revision);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        obj.number("timestamp", timestamp.as_secs() as f64);
        let name = |(workload, label, metric): &(String, String, String)| {
            format!("bench/{workload}/{label}/{metric}")
        };
        let mut medians = obj.object("metrics");
        for (key, samples) in measurements {
            medians.array(&name(key)).number(samples.median()).string(&samples.unit);
        }
        drop(medians);
        let mut rounds = obj.object("rounds");
        for (key, samples) in measurements {
            let mut values = rounds.array(&name(key));
            for value in &samples.values {
                values.number(*value as f64);
            }
        }
    }
    buf
}

impl flags::BenchPersist {
    pub(crate) fn run(self, sh: &Shell) -> anyhow::Result<()> {
        let build = Build::parse(&format!("build={}", self.build))?;
        let rounds = self.rounds.unwrap_or(1).max(1);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let scratch = sh.current_dir().join(format!("target/bench/persist-{now}"));
        let project = scratch.join("project");
        fs::create_dir_all(&scratch)?;
        let source = Path::new(&self.project)
            .canonicalize()
            .with_context(|| format!("there is no project at `{}`", self.project))?;
        eprintln!("copying {} to {}", source.display(), project.display());
        cmd!(sh, "cp -a {source} {project}").run()?;

        let base = scratch.join("base.saved");
        let full = scratch.join("full.saved");
        let run = |args: &[&str]| -> anyhow::Result<Vec<(String, u64, String)>> {
            let _env = sh.push_env("RA_METRICS", "1");
            let path = &build.path;
            let output = cmd!(sh, "{path} -q analysis-stats {project} {args...}").read()?;
            let metrics = parse_metrics(&output);
            if metrics.is_empty() {
                bail!("`{}` reported no metrics", build.path.display());
            }
            Ok(metrics.into_iter().map(|(m, v, u)| (m.to_owned(), v, u.to_owned())).collect())
        };
        let resaved = project.parent().unwrap_or(project.as_path()).join("resaved.saved");
        let (base_s, full_s) = (base.to_string_lossy(), full.to_string_lossy());
        let resaved_s = resaved.to_string_lossy();

        // The first run on a project is not like the ones after it: it builds what the build
        // scripts make. It is not counted.
        eprintln!("warming up");
        run(&[])?;

        let mut labels = vec!["cold".to_owned(), "warm".to_owned(), "resave".to_owned()];
        labels.extend(self.edit.iter().map(|it| format!("edit: {it}")));
        labels.extend(self.edit.iter().map(|it| format!("edit + save: {it}")));
        labels.push("base".to_owned());
        let mut measurements = Measurements::new();
        let mut record = |label: &str, metrics: Vec<(String, u64, String)>| {
            for (metric, value, unit) in metrics {
                let key = ("persist".to_owned(), label.to_owned(), metric);
                let samples = measurements.entry(key).or_default();
                samples.values.push(value);
                samples.unit = unit;
            }
        };
        for round in 0..rounds {
            eprintln!("[round {}/{rounds}] base: the sysroot", round + 1);
            record("base", run(&["--only-sysroot", "--save", &base_s])?);
            eprintln!("[round {}/{rounds}] cold: the project, from the sysroot", round + 1);
            record("cold", run(&["--restore", &base_s, "--save", &full_s])?);
            eprintln!("[round {}/{rounds}] warm: the project, from its save", round + 1);
            record("warm", run(&["--restore", &full_s])?);
            // What is saved again after a restore and nothing else: the chunks that are as they were stay where they are.
            eprintln!(
                "[round {}/{rounds}] resave: the project, from its save, saved again",
                round + 1
            );
            // The database is saved onto the file it was restored from, as a user's is: a copy of the save is made first (it is
            // not what is measured), and it is the one that is restored from and saved to.
            sh.copy_file(&full, &resaved)?;
            record("resave", run(&["--restore", &resaved_s, "--save", &resaved_s])?);
            for edit in &self.edit {
                eprintln!("[round {}/{rounds}] edit: {edit}", round + 1);
                let file = project.join(edit);
                let original = fs::read_to_string(&file)
                    .with_context(|| format!("there is no file `{}`", file.display()))?;
                fs::write(&file, with_statement(&original, edit)?)?;
                let result = run(&["--restore", &full_s]);
                sh.copy_file(&full, &resaved)?;
                let saved = run(&["--restore", &resaved_s, "--save", &resaved_s]);
                fs::write(&file, original)?;
                record(&format!("edit: {edit}"), result?);
                record(&format!("edit + save: {edit}"), saved?);
            }
        }

        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        report(&label_refs, &["persist".to_owned()], &measurements, rounds);
        let out = match &self.out {
            Some(out) => PathBuf::from(out),
            None => PathBuf::from(format!("target/bench/persist-{now}.json")),
        };
        if let Some(dir) = out.parent() {
            fs::create_dir_all(dir)?;
        }
        let revision = cmd!(sh, "git rev-parse HEAD").read()?;
        fs::write(&out, to_json(&revision, &measurements))?;
        eprintln!("\nWritten to {}", out.display());
        Ok(())
    }
}

/// The text with a statement added at the start of the first function that has a body of its own.
fn with_statement(text: &str, file: &str) -> anyhow::Result<String> {
    let mut out = String::with_capacity(text.len() + 32);
    let mut done = false;
    for line in text.split_inclusive('\n') {
        out.push_str(line);
        let trimmed = line.trim_start();
        let is_fn = trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ");
        if !done && is_fn && line.trim_end().ends_with('{') {
            out.push_str("    let _bench_edit = ();\n");
            done = true;
        }
    }
    if !done {
        bail!("`{file}` has no function whose body starts on the line of its signature");
    }
    Ok(out)
}
