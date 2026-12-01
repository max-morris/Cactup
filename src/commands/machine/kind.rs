//! `machine create --kind` (§4.7): the kinds of machine that `create` can
//! start from. Every kind is layered over the copy of `generic`; kinds that
//! fill different slots (a scheduler, a toolchain) combine, and two kinds
//! of one slot are refused.
//!
//! What a kind needs to know about the site is gathered first, by
//! [`probe`] (`sinfo`, `nvidia-smi`), before anything is written, so an
//! interrupted or failed probe leaves no half-made machine behind. [`apply`]
//! then only edits the new machine's files.

use crate::progress::Line;
use crate::walltime::Walltime;
use crate::Res;
use anyhow::{bail, Context};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Scheduler,
    Toolchain,
}

impl Slot {
    fn noun(self) -> &'static str {
        match self {
            Slot::Scheduler => "how jobs run",
            Slot::Toolchain => "the build toolchain",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Kind {
    pub name: &'static str,
    about: &'static str,
    slot: Slot,
}

pub const GENERIC: &Kind = &Kind {
    name: "generic",
    about: "no batch system: jobs run on this host (the default)",
    slot: Slot::Scheduler,
};
pub const SLURM: &Kind =
    &Kind { name: "slurm", about: "Slurm batch jobs, with a queue for each partition", slot: Slot::Scheduler };
pub const CUDA: &Kind =
    &Kind { name: "cuda", about: "CUDA build with nvcc, for NVIDIA GPUs", slot: Slot::Toolchain };

pub const KINDS: &[&Kind] = &[GENERIC, SLURM, CUDA];

/// The kinds and what each one is for, one per line.
fn listing() -> String {
    let width = KINDS.iter().map(|k| k.name.len()).max().unwrap_or(0);
    let mut out = String::from("Kinds:");
    for kind in KINDS {
        out.push_str(&format!("\n  {:width$}  {}", kind.name, kind.about));
    }
    out.push_str("\nCombine kinds with commas: --kind cuda,slurm");
    out
}

/// The `--kind` values, as given: each may hold several kinds separated by
/// commas or whitespace, and `--kind` may repeat. An empty value (a bare
/// `--kind`) asks for the list of kinds.
pub fn parse(values: &[String]) -> Res<Vec<&'static Kind>> {
    let mut kinds: Vec<&'static Kind> = Vec::new();
    for value in values {
        let names: Vec<&str> = value.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
        if names.is_empty() {
            bail!("--kind needs a kind of machine.\n{}", listing());
        }
        for name in names {
            let Some(kind) = KINDS.iter().copied().find(|k| k.name.eq_ignore_ascii_case(name)) else {
                bail!("Unknown machine kind \"{name}\".\n{}", listing());
            };
            if kinds.contains(&kind) {
                continue;
            }
            if let Some(other) = kinds.iter().find(|k| k.slot == kind.slot) {
                bail!(
                    "Kinds \"{}\" and \"{}\" cannot be combined.\nBoth set {}.",
                    other.name,
                    kind.name,
                    kind.slot.noun()
                );
            }
            kinds.push(kind);
        }
    }
    Ok(kinds)
}

/// One Slurm partition, as `sinfo` describes it. A partition whose nodes
/// differ is described by its smallest node, which every job on it fits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Partition {
    pub name: String,
    /// Slurm's default partition (`*` in `sinfo`).
    pub default: bool,
    /// `None`: no limit, or one that cactup cannot read.
    pub max_walltime: Option<Walltime>,
    pub cpus: Option<u32>,
    /// MB per node.
    pub memory: Option<u64>,
    /// GPUs per node; 0 on a partition without them.
    pub gpus: u32,
    /// The GPU types named in the partition's GRES (`gpu:a100:4`).
    pub gpu_types: Vec<String>,
}

/// What the kinds learned about the site, before anything is written.
#[derive(Debug, Default)]
pub struct Facts {
    /// Slurm's partitions; empty when `sinfo` named none.
    pub partitions: Vec<Partition>,
    /// CUDA architectures (`80` for sm_80); empty when none were found.
    pub cuda_archs: Vec<u32>,
    /// One line each, printed once the machine exists.
    pub notes: Vec<String>,
}

/// Ask the site what `kinds` need: Slurm's partitions, the GPUs' CUDA
/// architecture. Never fails for a missing or broken tool, only on Ctrl-C:
/// a kind falls back to a placeholder and says so in a note.
pub fn probe(kinds: &[&Kind]) -> Res<Facts> {
    let mut facts = Facts::default();
    let slurm = kinds.contains(&SLURM);
    let cuda = kinds.contains(&CUDA);
    if !slurm && !cuda {
        return Ok(facts);
    }
    // Progress contract: sinfo can hang on a busy controller.
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let name = "machine create";
    let line = Line::counting(progress.add_child(name), name, crate::progress::Layout::for_names([name]));
    let result = (|| -> Res<()> {
        if slurm {
            line.phase("asking sinfo for partitions");
            match run("sinfo", &["--noheader", "--format=%P|%l|%c|%m|%G"])? {
                Ok(out) => {
                    facts.partitions = parse_sinfo(&out);
                    if facts.partitions.is_empty() {
                        facts.notes.push("sinfo listed no partitions.".into());
                    }
                }
                Err(why) => {
                    facts.notes.push("Could not list the Slurm partitions.".into());
                    facts.notes.push(format!("{why}."));
                }
            }
        }
        if cuda {
            line.phase("asking nvidia-smi for the GPUs");
            // A GPU on this host is the best evidence; on a login node
            // there is usually none, and the partitions' GPU types are next.
            if let Ok(out) = run("nvidia-smi", &["--query-gpu=compute_cap", "--format=csv,noheader"])? {
                facts.cuda_archs = parse_compute_caps(&out);
            }
            if facts.cuda_archs.is_empty() {
                facts.cuda_archs = archs_of_gpu_types(&facts.partitions);
            }
        }
        Ok(())
    })();
    drop(line);
    if let Some(renderer) = renderer {
        renderer.shutdown_and_wait();
    }
    result?;
    Ok(facts)
}

/// How long a probe may take before it counts as broken.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `program` and return its stdout, or why it gave none. The outer
/// error is Ctrl-C alone (interrupt contract); the child is killed then.
fn run(program: &str, args: &[&str]) -> Res<Result<String, String>> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::shell::trace_command(&command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Err(format!("{program} is not installed"))),
        Err(e) => return Ok(Err(format!("{program} did not start ({e})"))),
    };
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let stdout = drain(Box::new(child.stdout.take().expect("stdout piped")));
    let stderr = drain(Box::new(child.stderr.take().expect("stderr piped")));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().with_context(|| format!("Waiting for {program}"))? {
            break status;
        }
        if gix::interrupt::is_triggered() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Interrupted");
        }
        if started.elapsed() > PROBE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Err(format!("{program} did not answer within {} s", PROBE_TIMEOUT.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    // Ctrl-C at a terminal reaches the child too, which may die of it before
    // the loop above saw the flag: that is an interrupt, not a failed probe.
    if gix::interrupt::is_triggered() {
        bail!("Interrupted");
    }
    if !status.success() {
        let why = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
        return Ok(Err(if why.is_empty() { format!("{program} failed ({status})") } else { format!("{program} failed: {why}") }));
    }
    Ok(Ok(stdout))
}

/// `sinfo --noheader --format=%P|%l|%c|%m|%G`: one line per partition and
/// node shape. Lines of one partition are merged into its smallest node.
fn parse_sinfo(out: &str) -> Vec<Partition> {
    let mut partitions: Vec<Partition> = Vec::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.trim().split('|').collect();
        let [name, limit, cpus, memory, gres] = fields[..] else { continue };
        let (name, default) = match name.strip_suffix('*') {
            Some(name) => (name, true),
            None => (name, false),
        };
        if name.is_empty() {
            continue;
        }
        let number = |s: &str| s.trim().trim_end_matches('+').parse::<u64>().ok().filter(|&n| n > 0);
        let (gpus, gpu_types) = parse_gres(gres);
        let shape = Partition {
            name: name.to_owned(),
            default,
            max_walltime: Walltime::parse(limit).ok().filter(|w| w.total_seconds() > 0),
            cpus: number(cpus).map(|n| n as u32),
            memory: number(memory),
            gpus,
            gpu_types,
        };
        match partitions.iter_mut().find(|p| p.name == shape.name) {
            None => partitions.push(shape),
            Some(p) => {
                p.default |= shape.default;
                p.cpus = min_known(p.cpus, shape.cpus);
                p.memory = min_known(p.memory, shape.memory);
                p.gpus = p.gpus.min(shape.gpus);
                for t in shape.gpu_types {
                    if !p.gpu_types.contains(&t) {
                        p.gpu_types.push(t);
                    }
                }
            }
        }
    }
    partitions
}

fn min_known<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// GPUs per node and their types from a GRES string such as
/// `gpu:a100:4(S:0-1),gpu:2` or `(null)`.
fn parse_gres(gres: &str) -> (u32, Vec<String>) {
    let mut count = 0;
    let mut types = Vec::new();
    // Split at the commas outside parentheses: `(S:0,1)` is one socket list.
    let mut depth = 0usize;
    let mut items = vec![String::new()];
    for c in gres.trim().chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(String::new());
                continue;
            }
            _ => {}
        }
        if depth == 0 && c != ')' {
            items.last_mut().expect("never empty").push(c);
        }
    }
    for item in items {
        let parts: Vec<&str> = item.split(':').collect();
        if parts.first() != Some(&"gpu") {
            continue;
        }
        let (kind, n) = match parts[..] {
            [_, n] => (None, n),
            [_, kind, n, ..] => (Some(kind), n),
            _ => continue,
        };
        // A type with no count (`gpu:a100`) is one GPU.
        let n = match n.parse::<u32>() {
            Ok(n) => n,
            Err(_) if kind.is_none() => {
                types.push(n.to_ascii_lowercase());
                1
            }
            Err(_) => continue,
        };
        count += n;
        if let Some(kind) = kind {
            types.push(kind.to_ascii_lowercase());
        }
    }
    (count, types)
}

/// `nvidia-smi --query-gpu=compute_cap`: `8.0` per GPU, so `[80]`.
fn parse_compute_caps(out: &str) -> Vec<u32> {
    let mut archs = Vec::new();
    for line in out.lines() {
        let Some((major, minor)) = line.trim().split_once('.') else { continue };
        let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) else { continue };
        let arch = major * 10 + minor;
        if !archs.contains(&arch) {
            archs.push(arch);
        }
    }
    archs.sort_unstable();
    archs
}

/// The CUDA architecture of well-known GPU names, as Slurm sites spell them
/// in GRES types. Longer names come first: `a100` before `a10`.
const GPU_TYPE_ARCHS: &[(&str, u32)] = &[
    ("gb200", 100),
    ("b200", 100),
    ("b100", 100),
    ("gh200", 90),
    ("h200", 90),
    ("h100", 90),
    ("a100", 80),
    ("a30", 80),
    ("a6000", 86),
    ("a5000", 86),
    ("a4000", 86),
    ("a40", 86),
    ("a10", 86),
    ("l40", 89),
    ("l4", 89),
    ("v100", 70),
    ("t4", 75),
    ("p100", 60),
];

fn archs_of_gpu_types(partitions: &[Partition]) -> Vec<u32> {
    let mut archs = Vec::new();
    for t in partitions.iter().flat_map(|p| &p.gpu_types) {
        if let Some(&(_, arch)) = GPU_TYPE_ARCHS.iter().find(|(name, _)| t.contains(name))
            && !archs.contains(&arch)
        {
            archs.push(arch);
        }
    }
    archs.sort_unstable();
    archs
}

/// The architecture assumed when none was found: the A100's, the most
/// common GPU of the machines in the MDB.
const FALLBACK_CUDA_ARCH: u32 = 80;

const SLURM_SCHEDULER: &str = r#"
submit           = "sbatch @SCRIPTFILE@"
blocking-submit  = "sbatch --wait @SCRIPTFILE@"
allocation-env   = "SLURM_JOB_ID"
get-status       = "squeue -j @JOB_ID@"
unknown-job-pattern = 'slurm_load_jobs error: Invalid job id specified|^ *JOBID '
get-status-many  = "squeue -h -u @USER@ -o '%i %t (%r)'"
stop             = "scancel @JOB_ID@"
submit-pattern   = 'Submitted batch job ([0-9]+)'
status-pattern   = '@JOB_ID@ '
queued-pattern   = ' PD '
running-pattern  = ' (CF|CG|R|TO) '
holding-pattern  = '\(JobHeldUser\)'
exec-host        = "hostname -s"
exec-host-pattern = '(\S+)'
max-walltime     = "24:00:00"
"#;

/// The queue a Slurm machine gets when `sinfo` named no partition: its
/// empty scheduler name leaves the choice to Slurm's default partition.
const PLACEHOLDER_QUEUE: &str = "default";

/// The walltime asked for by a build job, at most the queue's own limit.
const BUILD_WALLTIME: u64 = 2 * 3600;

/// The queues of the new machine, by GPU flag, and its default one.
struct Queues {
    cpu: Vec<String>,
    gpu: Vec<String>,
    default: String,
}

impl Queues {
    /// Where a flavor's jobs go without -q when the machine's default
    /// queue is not one of `allowed`.
    fn default_among(&self, allowed: &[String]) -> Option<String> {
        (!allowed.is_empty() && !allowed.contains(&self.default)).then(|| allowed[0].clone())
    }
}

/// Make the copy of `generic` at `target` (its `meta.toml` already parsed
/// into `table`) the machine that `kinds` describe, from `facts`. The
/// caller writes `table` back.
pub fn apply(kinds: &[&Kind], facts: &mut Facts, target: &Path, table: &mut toml::Table) -> Res<()> {
    if kinds.is_empty() {
        return Ok(());
    }
    let mut description =
        if kinds.contains(&SLURM) { "Slurm cluster" } else { "Single-node workstation, no batch system" }.to_owned();
    if kinds.contains(&CUDA) {
        description.push_str(", CUDA build");
    }
    sub(table, "machine").insert("description".into(), description.into());

    let queues = if kinds.contains(&SLURM) {
        apply_slurm(facts, target, table)?
    } else {
        Queues { cpu: vec!["local".into()], gpu: Vec::new(), default: "local".into() }
    };
    if kinds.contains(&CUDA) {
        apply_cuda(facts, target, table, queues)
    } else if kinds.contains(&SLURM) {
        // The CPU flavor of generic serves the CPU partitions.
        let path = target.join("optionlists").join("default.toml");
        let allowed = queues.cpu.clone();
        let default_queue = queues.default_among(&allowed);
        edit_runs_on(&path, &allowed, None, default_queue.as_deref())
    } else {
        Ok(())
    }
}

fn apply_slurm(facts: &mut Facts, target: &Path, table: &mut toml::Table) -> Res<Queues> {
    let scheduler: toml::Table = SLURM_SCHEDULER.parse().expect("the Slurm scheduler table parses");
    let mut queues_tbl = toml::Table::new();
    let mut queues = Queues { cpu: Vec::new(), gpu: Vec::new(), default: String::new() };

    let partitions = &facts.partitions;
    if partitions.is_empty() {
        let mut q = toml::Table::new();
        q.insert("name".into(), "".into());
        q.insert("default".into(), true.into());
        queues_tbl.insert(PLACEHOLDER_QUEUE.into(), q.into());
        queues.cpu.push(PLACEHOLDER_QUEUE.into());
        queues.default = PLACEHOLDER_QUEUE.into();
        facts.notes.push("Jobs go to Slurm's default partition.".into());
        facts.notes.push(format!("List the partitions under [queues] in '{}'.", target.join("meta.toml").display()));
    } else {
        let main = partitions.iter().find(|p| p.default).unwrap_or(&partitions[0]);
        queues.default = main.name.clone();
        // [hardware] describes the default partition's nodes; the other
        // partitions say only where they differ.
        let hardware = sub(table, "hardware");
        hardware.remove("autodetect");
        if let Some(cpus) = main.cpus {
            hardware.insert("max-cpus-per-node".into(), i64::from(cpus).into());
        }
        if let Some(memory) = main.memory {
            hardware.insert("memory".into(), (memory as i64).into());
        }
        if main.gpus > 0 {
            hardware.insert("max-gpus-per-node".into(), i64::from(main.gpus).into());
        }
        for p in partitions {
            let mut q = toml::Table::new();
            q.insert("gpu".into(), (p.gpus > 0).into());
            if p.name == main.name {
                q.insert("default".into(), true.into());
            }
            if let Some(wall) = p.max_walltime {
                q.insert("max-walltime".into(), wall.canonical().into());
            }
            if p.cpus != main.cpus
                && let Some(cpus) = p.cpus
            {
                q.insert("max-cpus-per-node".into(), i64::from(cpus).into());
            }
            if p.memory != main.memory
                && let Some(memory) = p.memory
            {
                q.insert("memory".into(), (memory as i64).into());
            }
            if p.gpus > 0 {
                if p.gpus != main.gpus {
                    q.insert("max-gpus-per-node".into(), i64::from(p.gpus).into());
                }
                // One rank per GPU, the node's cores split between them, so
                // a job given no layout fills the node it gets.
                if let Some(cpus) = p.cpus {
                    q.insert("default-cpus-per-task".into(), i64::from((cpus / p.gpus).max(1)).into());
                }
                queues.gpu.push(p.name.clone());
            } else {
                queues.cpu.push(p.name.clone());
            }
            queues_tbl.insert(p.name.clone(), q.into());
        }
        let described: Vec<String> = partitions
            .iter()
            .map(|p| {
                let mut s = p.name.clone();
                if p.gpus > 0 {
                    s.push_str(&format!(" ({} GPU{})", p.gpus, if p.gpus == 1 { "" } else { "s" }));
                }
                if p.name == main.name {
                    s.push_str(" [default]");
                }
                s
            })
            .collect();
        facts.notes.insert(0, format!("Slurm partitions: {}.", described.join(", ")));
    }

    // generic's whole [scheduler] goes: its `ps` bookkeeping (`job-ids =
    // "pids"`) is for jobs on this host.
    table.insert("scheduler".into(), scheduler.into());
    table.insert("queues".into(), queues_tbl.into());

    // Compiling stays on this host by default ([build].default-action from
    // generic); `cactup build submit` sends it to a node of this shape. The
    // last note says how to make the queue the default.
    let build_queue = queues.cpu.iter().find(|q| **q == queues.default).or(queues.cpu.first()).unwrap_or(&queues.default).clone();
    let build = sub(table, "build");
    if let Some(p) = partitions.iter().find(|p| p.name == build_queue) {
        build.insert("queue".into(), build_queue.clone().into());
        let wall = p.max_walltime.map_or(BUILD_WALLTIME, |w| w.total_seconds().min(BUILD_WALLTIME));
        build.insert("walltime".into(), Walltime(wall).canonical().into());
        build.insert("nodes".into(), 1.into());
        build.insert("tasks".into(), 1.into());
        if let Some(cpus) = p.cpus {
            build.insert("cpus-per-task".into(), i64::from(cpus).into());
            build.insert("make-jobs".into(), i64::from(cpus).into());
        }
    }

    // The scripts: one of each serving every queue.
    let all: Vec<toml::Value> = partitions
        .iter()
        .map(|p| p.name.clone())
        .chain(partitions.is_empty().then(|| PLACEHOLDER_QUEUE.to_owned()))
        .map(toml::Value::from)
        .collect();
    let route = |test: bool| {
        let mut r = toml::Table::new();
        r.insert("queues".into(), all.clone().into());
        if test {
            r.insert("test".into(), true.into());
        }
        toml::Value::from(r)
    };
    let scripts = |entries: &[(&str, bool)]| {
        let mut t = toml::Table::new();
        for (name, test) in entries {
            t.insert((*name).into(), route(*test));
        }
        toml::Value::from(t)
    };
    table.insert("submitscripts".into(), scripts(&[("default", false), ("test", true)]));
    table.insert("runscripts".into(), scripts(&[("default", false), ("test", true)]));
    table.insert("buildsubmitscripts".into(), scripts(&[("default", false)]));
    for dir in ["submitscripts", "runscripts", "buildsubmitscripts"] {
        let dir = target.join(dir);
        if dir.exists() {
            fs::remove_dir_all(&dir).with_context(|| format!("Failed to remove '{}'", dir.display()))?;
        }
    }
    facts.notes.push(format!(
        "To build in the queue by default, set [build] default-action = \"submit\" in '{}'.",
        target.join("meta.toml").display()
    ));
    for (path, body) in [
        ("submitscripts/default.py", include_str!("kind/slurm/submit.py")),
        ("submitscripts/test.py", include_str!("kind/slurm/submit-test.py")),
        ("runscripts/default.sh", include_str!("kind/slurm/run.sh")),
        ("runscripts/test.sh", include_str!("kind/slurm/run-test.sh")),
        ("buildsubmitscripts/default.py", include_str!("kind/slurm/build-submit.py")),
    ] {
        write_file(&target.join(path), body)?;
    }
    Ok(queues)
}

fn apply_cuda(facts: &mut Facts, target: &Path, table: &mut toml::Table, queues: Queues) -> Res<()> {
    let optionlists = target.join("optionlists");
    let mut queues = queues;
    if queues.gpu.is_empty() {
        if facts.partitions.is_empty() {
            // A workstation, or a Slurm machine with no partitions known:
            // its one queue is where the GPUs are.
            for name in std::mem::take(&mut queues.cpu) {
                if let Some(q) = sub(table, "queues").get_mut(&name).and_then(|q| q.as_table_mut()) {
                    q.insert("gpu".into(), true.into());
                }
                queues.gpu.push(name);
            }
        } else {
            facts.notes.push("No Slurm partition has GPUs.".into());
            facts.notes.push(format!(
                "Mark the GPU partitions with gpu = true in '{}'.",
                target.join("meta.toml").display()
            ));
        }
    }

    // generic's CPU optionlist stays, as the flavor `cpu`.
    let cpu_path = optionlists.join("cpu.toml");
    let generic = fs::read_to_string(optionlists.join("default.toml"))
        .with_context(|| format!("Failed to read '{}'", optionlists.join("default.toml").display()))?;
    write_file(&cpu_path, &generic.replacen("(flavor \"default\")", "(flavor \"cpu\")", 1))?;
    let cpu_default = queues.default_among(&queues.cpu);
    edit_runs_on(&cpu_path, &queues.cpu, None, cpu_default.as_deref())?;

    if facts.cuda_archs.is_empty() {
        facts.cuda_archs.push(FALLBACK_CUDA_ARCH);
        facts.notes.push("Found no GPU to read the CUDA architecture from.".into());
        facts.notes.push(format!(
            "Check sm_{FALLBACK_CUDA_ARCH} against the GPUs in '{}'.",
            optionlists.join("default.toml").display()
        ));
    } else {
        let names: Vec<String> = facts.cuda_archs.iter().map(|a| format!("sm_{a}")).collect();
        facts.notes.push(format!("CUDA architecture: {}.", names.join(", ")));
    }
    let cuda_path = optionlists.join("default.toml");
    write_file(&cuda_path, &cuda_optionlist(&facts.cuda_archs))?;
    let gpu_default = queues.default_among(&queues.gpu);
    edit_runs_on(&cuda_path, &queues.gpu, Some(true), gpu_default.as_deref())
}

/// The CUDA optionlist for `archs` (at least one).
fn cuda_optionlist(archs: &[u32]) -> String {
    let flags = match archs {
        [one] => format!("--gpu-architecture sm_{one}"),
        many => many.iter().map(|a| format!("-gencode=arch=compute_{a},code=sm_{a}")).collect::<Vec<_>>().join(" "),
    };
    let cmake = archs.iter().map(u32::to_string).collect::<Vec<_>>().join(";");
    include_str!("kind/cuda/optionlist.toml")
        .replace("__CUDA_ARCH_FLAGS__", &flags)
        .replace("__CUDA_ARCHS__", &cmake)
}

/// Set an optionlist's `[cactup.runs-on]`, keeping its comments: `queues`
/// (removed when empty, which means any queue), `gpu` when given, and
/// `default-queue` (removed when `None`).
fn edit_runs_on(path: &Path, queues: &[String], gpu: Option<bool>, default_queue: Option<&str>) -> Res<()> {
    let text = fs::read_to_string(path).with_context(|| format!("Failed to read '{}'", path.display()))?;
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("Failed to parse '{}'", path.display()))?;
    let cactup = doc.entry("cactup").or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        toml_edit::Item::Table(t)
    });
    let runs_on = cactup
        .as_table_mut()
        .context("[cactup] is not a table")?
        .entry("runs-on")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .context("[cactup.runs-on] is not a table")?;
    if queues.is_empty() {
        runs_on.remove("queues");
    } else {
        runs_on["queues"] = toml_edit::value(queues.iter().collect::<toml_edit::Array>());
    }
    if let Some(gpu) = gpu {
        runs_on["gpu"] = toml_edit::value(gpu);
    }
    match default_queue {
        Some(q) => runs_on["default-queue"] = toml_edit::value(q),
        None => {
            runs_on.remove("default-queue");
        }
    }
    write_file(path, &doc.to_string())
}

fn sub<'t>(table: &'t mut toml::Table, key: &str) -> &'t mut toml::Table {
    table
        .entry(key)
        .or_insert_with(|| toml::Table::new().into())
        .as_table_mut()
        .expect("meta.toml top-level entries are tables")
}

fn write_file(path: &Path, body: &str) -> Res<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("Failed to create '{}'", parent.display()))?;
    }
    fs::write(path, body).with_context(|| format!("Failed to write '{}'", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Res<Vec<&'static str>> {
        let values: Vec<String> = values.iter().map(|s| s.to_string()).collect();
        Ok(parse(&values)?.into_iter().map(|k| k.name).collect())
    }

    #[test]
    fn kinds_combine_by_comma_space_or_repetition() {
        assert_eq!(names(&["cuda,slurm"]).unwrap(), ["cuda", "slurm"]);
        assert_eq!(names(&["cuda", "slurm"]).unwrap(), ["cuda", "slurm"]);
        assert_eq!(names(&["cuda slurm"]).unwrap(), ["cuda", "slurm"]);
        assert_eq!(names(&[" slurm ,  cuda "]).unwrap(), ["slurm", "cuda"]);
        assert_eq!(names(&["cuda", "CUDA,cuda"]).unwrap(), ["cuda"], "a repeated kind counts once");
        assert!(names(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_bare_kind_lists_the_kinds() {
        for bare in [&[""][..], &["  "], &[","], &["slurm", ""]] {
            let err = names(bare).unwrap_err().to_string();
            assert!(err.starts_with("--kind needs a kind of machine."), "{err}");
            for kind in KINDS {
                assert!(err.contains(kind.name) && err.contains(kind.about), "{err}");
            }
        }
        let err = names(&["slurm,pbs"]).unwrap_err().to_string();
        assert!(err.starts_with("Unknown machine kind \"pbs\"."), "{err}");
        assert!(err.contains("cuda"), "{err}");
    }

    #[test]
    fn kinds_of_one_slot_do_not_combine() {
        let err = names(&["generic", "slurm"]).unwrap_err().to_string();
        assert_eq!(err, "Kinds \"generic\" and \"slurm\" cannot be combined.\nBoth set how jobs run.");
        assert_eq!(names(&["generic,cuda"]).unwrap(), ["generic", "cuda"]);
    }

    #[test]
    fn sinfo_lines_merge_into_partitions() {
        let out = "\
workq*|3-00:00:00|64|256000|(null)
workq*|3-00:00:00|48|192000|(null)
gpu4|2-00:00:00|64|512000|gpu:a100:4(S:0-1)
gpu2|infinite|64|512000|gpu:a100:2(S:0,1)
debug|30:00|64+|256000|(null)
junk line
";
        let parts = parse_sinfo(out);
        let names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["workq", "gpu4", "gpu2", "debug"]);
        let workq = &parts[0];
        assert!(workq.default);
        assert_eq!((workq.cpus, workq.memory, workq.gpus), (Some(48), Some(192000), 0), "the smallest node");
        assert_eq!(workq.max_walltime, Some(Walltime(3 * 86400)));
        assert_eq!((parts[1].gpus, parts[1].gpu_types.as_slice()), (4, &["a100".to_owned()][..]));
        assert_eq!(parts[2].gpus, 2);
        assert_eq!(parts[2].max_walltime, None, "infinite is no limit");
        assert_eq!(parts[3].max_walltime, Some(Walltime(30 * 60)));
        assert_eq!(parts[3].cpus, Some(64));
    }

    #[test]
    fn gres_strings() {
        assert_eq!(parse_gres("(null)"), (0, vec![]));
        assert_eq!(parse_gres("gpu:4"), (4, vec![]));
        assert_eq!(parse_gres("gpu:h100:4(S:0-3)"), (4, vec!["h100".into()]));
        assert_eq!(parse_gres("gpu:a100:2(S:0,1),nvme:1"), (2, vec!["a100".into()]));
        assert_eq!(parse_gres("gpu:A40:1,gpu:t4:1"), (2, vec!["a40".into(), "t4".into()]));
        assert_eq!(parse_gres("gpu:a100"), (1, vec!["a100".into()]));
    }

    #[test]
    fn cuda_architectures_from_nvidia_smi_or_gpu_names() {
        assert_eq!(parse_compute_caps("8.0\n8.0\n9.0\n"), [80, 90]);
        assert_eq!(parse_compute_caps("12.1\n"), [121]);
        assert!(parse_compute_caps("[N/A]\n").is_empty());
        let part = |types: &[&str]| Partition { gpu_types: types.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        assert_eq!(archs_of_gpu_types(&[part(&["a100"]), part(&["a10", "h100_80gb"])]), [80, 86, 90]);
        assert!(archs_of_gpu_types(&[part(&["mystery"])]).is_empty());
    }

    #[test]
    fn cuda_optionlist_names_every_architecture() {
        let one = cuda_optionlist(&[80]);
        assert!(one.contains("--gpu-architecture sm_80 --diag-suppress"), "{one}");
        assert!(one.contains("AMREX_CMAKE_CUDA_ARCHITECTURES = \"80\""));
        let two = cuda_optionlist(&[70, 80]);
        assert!(two.contains("-gencode=arch=compute_70,code=sm_70 -gencode=arch=compute_80,code=sm_80"), "{two}");
        assert!(two.contains("AMREX_CMAKE_CUDA_ARCHITECTURES = \"70;80\""));
        assert!(!two.contains("__CUDA"), "every placeholder is filled");
        crate::mdb::optionlist::Optionlist::parse(&two).expect("the CUDA optionlist loads");
    }
}
