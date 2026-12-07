//! `machine create --kind` (§4.7): the kinds of machine that `create` can
//! start from. Every kind is layered over the copy of `generic`. Each kind
//! fills a slot (how jobs run, what the build targets); kinds of different
//! slots combine, and two kinds of one slot are refused. A slot that
//! `--kind` leaves open is inferred from the site: `slurm` where `sinfo`
//! answers, `cuda` where NVIDIA GPUs are found.
//!
//! What the kinds need to know about the site is gathered first, by
//! [`probe`] (`sinfo`, `nvidia-smi`), before anything is written, so an
//! interrupted or failed probe leaves no half-made machine behind.
//! [`resolve`] then settles every slot, and [`apply`] only edits the new
//! machine's files.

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
            Slot::Toolchain => "what the build targets",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Kind {
    pub name: &'static str,
    about: &'static str,
    slot: Slot,
}

pub const GENERIC: &Kind =
    &Kind { name: "generic", about: "no batch system: jobs run on this host", slot: Slot::Scheduler };
pub const SLURM: &Kind =
    &Kind { name: "slurm", about: "Slurm batch jobs, with a queue for each partition", slot: Slot::Scheduler };
pub const CPU: &Kind = &Kind { name: "cpu", about: "a CPU build only", slot: Slot::Toolchain };
pub const CUDA: &Kind = &Kind {
    name: "cuda",
    about: "a CPU build, and a CUDA build with nvcc for the NVIDIA GPUs",
    slot: Slot::Toolchain,
};

pub const KINDS: &[&Kind] = &[GENERIC, SLURM, CPU, CUDA];

/// The kinds and what each one is for, one per line.
fn listing() -> String {
    let width = KINDS.iter().map(|k| k.name.len()).max().unwrap_or(0);
    let mut out = String::from("Kinds:");
    for kind in KINDS {
        out.push_str(&format!("\n  {:width$}  {}", kind.name, kind.about));
    }
    out.push_str("\nCombine kinds with commas: --kind cuda,slurm");
    out.push_str("\nKinds not given are inferred: slurm where sinfo answers, cuda where NVIDIA GPUs are found.");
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

/// Who made a partition's GPUs, as far as its GRES types and node features
/// tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    /// AMD or Intel: no CUDA there.
    Other,
    /// Nothing names the GPUs (`gpu:4`, no features).
    Unknown,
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
    /// The node features (`sinfo %f`), lowercased.
    pub features: Vec<String>,
    /// What its nodes' CPUs run, from their features: the least of its
    /// node shapes.
    pub isa: Isa,
}

/// What a node's CPUs run, as far as its features name them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Isa {
    #[default]
    Unknown,
    Arm,
    /// An x86-64 microarchitecture level, 1 (any x86-64 CPU) to 4.
    X86(u8),
}

/// The feature words of an x86-64 CPU, by the level that it runs. Names
/// that span generations (`skylake` is also a client part without
/// AVX-512) take the lower one: too low costs speed, too high a crash.
const X86_LEVELS: &[(u8, &[&str])] = &[
    (
        4,
        &[
            "skx", "cascadelake", "clx", "cooperlake", "cpx", "icelake", "icx", "sapphirerapids", "spr",
            "emeraldrapids", "emr", "graniterapids", "gnr", "genoa", "bergamo", "turin", "zen4", "zen5", "znver4",
            "znver5",
        ],
    ),
    (
        3,
        &[
            "haswell", "hsw", "broadwell", "bdw", "skylake", "skl", "kabylake", "coffeelake", "avx2", "epyc",
            "naples", "rome", "milan", "zen", "zen2", "zen3", "znver1", "znver2", "znver3",
        ],
    ),
    (2, &["nehalem", "westmere", "sandybridge", "snb", "ivybridge", "ivb", "avx"]),
];

/// The feature words of an Arm CPU.
const ARM_WORDS: &[&str] = &[
    "aarch64", "arm", "arm64", "armv8", "armv9", "grace", "a64fx", "neoverse", "thunderx", "thunderx2", "altra",
    "graviton", "graviton2", "graviton3", "graviton4",
];

impl Isa {
    /// The CPUs of one node shape, from its features. Several words
    /// describe the one CPU (`intel,cascadelake,avx512`): the highest wins.
    pub fn of_features(features: &[String]) -> Isa {
        let mut level = None;
        let mut arm = false;
        for word in features.iter().flat_map(|s| s.split(|c: char| !c.is_ascii_alphanumeric())) {
            arm |= ARM_WORDS.contains(&word);
            let of_word = if word.starts_with("avx512") {
                Some(4)
            } else {
                X86_LEVELS.iter().find(|(_, words)| words.contains(&word)).map(|(l, _)| *l)
            };
            level = level.max(of_word);
        }
        match (arm, level) {
            (true, None) => Isa::Arm,
            (false, Some(level)) => Isa::X86(level),
            _ => Isa::Unknown,
        }
    }

    /// Two node shapes of one partition: what both run.
    fn least(self, other: Isa) -> Isa {
        match (self, other) {
            (Isa::X86(a), Isa::X86(b)) => Isa::X86(a.min(b)),
            (Isa::Arm, Isa::Arm) => Isa::Arm,
            _ => Isa::Unknown,
        }
    }
}

/// The x86-64 level of this host's CPU, from `/proc/cpuinfo`. It runs a
/// build in the foreground, and the test programs of its configure step.
fn host_x86_level() -> Option<u8> {
    if !cfg!(target_arch = "x86_64") {
        return None;
    }
    let info = fs::read_to_string("/proc/cpuinfo").ok()?;
    let flags = info.lines().find(|l| l.starts_with("flags"))?.split_once(':')?.1;
    Some(level_of_flags(&flags.split_whitespace().collect::<Vec<_>>()))
}

/// The level of a CPU with `flags`: each level needs what its `-march`
/// ([`march_flags`]) lets gcc use.
fn level_of_flags(flags: &[&str]) -> u8 {
    const V2: &[&str] = &["cx16", "popcnt", "ssse3", "sse4_1", "sse4_2"];
    const V3: &[&str] =
        &["avx", "avx2", "bmi1", "bmi2", "fma", "f16c", "movbe", "aes", "pclmulqdq", "rdrand", "fsgsbase", "xsaveopt"];
    const V4: &[&str] =
        &["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl", "adx", "rdseed", "clflushopt", "clwb"];
    let has = |all: &[&str]| all.iter().all(|f| flags.contains(f));
    match (has(V2), has(V3), has(V4)) {
        (true, true, true) => 4,
        (true, true, false) => 3,
        (true, false, _) => 2,
        _ => 1,
    }
}

/// The gcc flags for CPUs of `level`, as named CPUs: gcc before 11 does not
/// know `x86-64-v3`. Tuned for none of them, since AMD's and Intel's mix.
fn march_flags(level: u8) -> &'static str {
    match level {
        4 => "-march=skylake-avx512 -mtune=generic",
        3 => "-march=haswell -mtune=generic",
        2 => "-march=nehalem -mtune=generic",
        _ => "",
    }
}

impl Partition {
    /// The words of the GRES types and node features: `nvidia_a100-sxm4`
    /// gives `nvidia`, `a100`, `sxm4`.
    fn words(&self) -> impl Iterator<Item = &str> {
        self.gpu_types
            .iter()
            .chain(&self.features)
            .flat_map(|s| s.split(|c: char| !c.is_ascii_alphanumeric()))
            .filter(|w| !w.is_empty())
    }

    /// `None` on a partition without GPUs.
    pub fn vendor(&self) -> Option<Vendor> {
        if self.gpus == 0 {
            return None;
        }
        // NVIDIA first: `amd` or `intel` in the features usually names the
        // CPUs of an NVIDIA node.
        if self.words().any(|w| ["nvidia", "tesla", "cuda"].contains(&w) || arch_of_word(w).is_some()) {
            return Some(Vendor::Nvidia);
        }
        if self.words().any(names_other_gpu) {
            return Some(Vendor::Other);
        }
        Some(Vendor::Unknown)
    }

    /// The CUDA architectures of the GPUs named in its types and features.
    fn cuda_archs(&self) -> impl Iterator<Item = u32> + '_ {
        self.words().filter_map(arch_of_word)
    }

    /// A partition whose GPUs can run a CUDA build: NVIDIA's, or unnamed.
    fn has_cuda(&self) -> bool {
        matches!(self.vendor(), Some(Vendor::Nvidia | Vendor::Unknown))
    }
}

/// An AMD or Intel GPU: `mi250x`, `radeon`, `gfx90a`, `pvc`, `max1550`.
fn names_other_gpu(word: &str) -> bool {
    let numbered = |prefix: &str| word.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    numbered("mi")
        || numbered("gfx")
        || numbered("max")
        || ["amdgpu", "radeon", "instinct", "pvc", "ponte"].contains(&word)
}

/// Whether Slurm answered `sinfo` on this host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Slurm {
    /// `sinfo` is not installed, or was not asked.
    #[default]
    Absent,
    /// `sinfo` is installed but gave no answer: why.
    Broken(String),
    Answered,
}

/// What the kinds learned about the site, before anything is written.
#[derive(Debug, Default)]
pub struct Facts {
    pub slurm: Slurm,
    /// Slurm's partitions; empty when `sinfo` named none.
    pub partitions: Vec<Partition>,
    /// CUDA architectures of this host's GPUs (`80` for sm_80), from
    /// `nvidia-smi`; empty when none were found.
    pub host_cuda_archs: Vec<u32>,
    /// The x86-64 level of this host's CPU; `None` off x86-64.
    pub host_x86_level: Option<u8>,
    /// One line each, printed once the machine exists.
    pub notes: Vec<String>,
}

/// Ask the site what the kinds need: Slurm's partitions, the GPUs' CUDA
/// architecture. `sinfo` is asked unless `kinds` say `generic`, and
/// `nvidia-smi` unless they say `cpu`. Never fails for a missing or broken
/// tool, only on Ctrl-C: [`resolve`] and [`apply`] fall back and say so.
pub fn probe(kinds: &[&Kind]) -> Res<Facts> {
    let mut facts = Facts { host_x86_level: host_x86_level(), ..Facts::default() };
    let ask_slurm = !kinds.contains(&GENERIC);
    let ask_gpus = !kinds.contains(&CPU);
    if !ask_slurm && !ask_gpus {
        return Ok(facts);
    }
    // Progress contract: sinfo can hang on a busy controller.
    let (progress, renderer) = crate::manifest::setup_prodash_if_tty();
    let name = "machine create";
    let line = Line::counting(progress.add_child(name), name, crate::progress::Layout::for_names([name]));
    let result = (|| -> Res<()> {
        if ask_slurm {
            line.phase("asking sinfo for partitions");
            match run("sinfo", &["--noheader", "--format=%P|%l|%c|%m|%G|%f"])? {
                Ok(out) => {
                    facts.slurm = Slurm::Answered;
                    facts.partitions = parse_sinfo(&out);
                }
                Err(Unanswered::Missing) => {}
                Err(Unanswered::Failed(why)) => facts.slurm = Slurm::Broken(why),
            }
        }
        if ask_gpus {
            line.phase("asking nvidia-smi for the GPUs");
            if let Ok(out) = run("nvidia-smi", &["--query-gpu=compute_cap", "--format=csv,noheader"])? {
                facts.host_cuda_archs = parse_compute_caps(&out);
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

/// One kind for every slot: those of `given` (`--kind`), and the others
/// inferred from `facts`. An inferred `slurm` or `cuda` is said in a note.
pub fn resolve(given: &[&'static Kind], facts: &mut Facts) -> Vec<&'static Kind> {
    let given_in = |slot: Slot| given.iter().copied().find(|k| k.slot == slot);
    let scheduler = match given_in(Slot::Scheduler) {
        Some(kind) => {
            if kind == SLURM {
                match &facts.slurm {
                    Slurm::Answered if facts.partitions.is_empty() => {
                        facts.notes.push("sinfo listed no partitions.".into())
                    }
                    Slurm::Answered => {}
                    Slurm::Absent => facts.notes.push("sinfo is not installed here.".into()),
                    Slurm::Broken(why) => facts.notes.push(format!("{why}.")),
                }
            }
            kind
        }
        None => match &facts.slurm {
            Slurm::Answered => {
                facts.notes.push("Found Slurm: kind slurm.".into());
                SLURM
            }
            Slurm::Broken(why) => {
                facts.notes.push(format!("{why}."));
                facts.notes.push("Pass --kind slurm for a Slurm machine.".into());
                GENERIC
            }
            Slurm::Absent => GENERIC,
        },
    };
    // On a Slurm machine the partitions describe the nodes that run the
    // jobs; a GPU on this host (a login node, a laptop) says nothing of them.
    let toolchain = given_in(Slot::Toolchain).unwrap_or_else(|| {
        if scheduler == SLURM {
            let with_cuda: Vec<&str> =
                facts.partitions.iter().filter(|p| p.has_cuda()).map(|p| p.name.as_str()).collect();
            if with_cuda.is_empty() {
                return CPU;
            }
            facts.notes.push(format!("Found NVIDIA GPUs on {}: kind cuda.", with_cuda.join(", ")));
            CUDA
        } else if !facts.host_cuda_archs.is_empty() {
            facts.notes.push("Found NVIDIA GPUs on this host: kind cuda.".into());
            CUDA
        } else {
            CPU
        }
    });
    vec![scheduler, toolchain]
}

/// How long a probe may take before it counts as broken.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Why a probe gave no output.
#[derive(Debug)]
enum Unanswered {
    /// The program is not installed.
    Missing,
    /// It is, but it failed: why.
    Failed(String),
}

/// Run `program` and return its stdout, or why it gave none. The outer
/// error is Ctrl-C alone (interrupt contract); the child is killed then.
fn run(program: &str, args: &[&str]) -> Res<Result<String, Unanswered>> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::shell::trace_command(&command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Err(Unanswered::Missing)),
        Err(e) => return Ok(Err(Unanswered::Failed(format!("{program} did not start ({e})")))),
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
            let why = format!("{program} did not answer within {} s", PROBE_TIMEOUT.as_secs());
            return Ok(Err(Unanswered::Failed(why)));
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
        let why = if why.is_empty() { format!("{program} failed ({status})") } else { format!("{program} failed: {why}") };
        return Ok(Err(Unanswered::Failed(why)));
    }
    Ok(Ok(stdout))
}

/// `sinfo --noheader --format=%P|%l|%c|%m|%G|%f`: one line per partition
/// and node shape. Lines of one partition are merged into its smallest node.
fn parse_sinfo(out: &str) -> Vec<Partition> {
    let mut partitions: Vec<Partition> = Vec::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.trim().split('|').collect();
        let [name, limit, cpus, memory, gres, features] = fields[..] else { continue };
        let (name, default) = match name.strip_suffix('*') {
            Some(name) => (name, true),
            None => (name, false),
        };
        if name.is_empty() {
            continue;
        }
        let number = |s: &str| s.trim().trim_end_matches('+').parse::<u64>().ok().filter(|&n| n > 0);
        let (gpus, gpu_types) = parse_gres(gres);
        let features: Vec<String> = features
            .split(',')
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty() && f != "(null)")
            .collect();
        let shape = Partition {
            name: name.to_owned(),
            default,
            max_walltime: Walltime::parse(limit).ok().filter(|w| w.total_seconds() > 0),
            cpus: number(cpus).map(|n| n as u32),
            memory: number(memory),
            gpus,
            gpu_types,
            isa: Isa::of_features(&features),
            features,
        };
        match partitions.iter_mut().find(|p| p.name == shape.name) {
            None => partitions.push(shape),
            Some(p) => {
                p.default |= shape.default;
                p.cpus = min_known(p.cpus, shape.cpus);
                p.memory = min_known(p.memory, shape.memory);
                p.gpus = p.gpus.min(shape.gpus);
                p.isa = p.isa.least(shape.isa);
                for (have, more) in [(&mut p.gpu_types, shape.gpu_types), (&mut p.features, shape.features)] {
                    for t in more {
                        if !have.contains(&t) {
                            have.push(t);
                        }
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

/// The CUDA architecture of well-known NVIDIA GPUs, as Slurm sites spell
/// them in GRES types and node features.
const GPU_TYPE_ARCHS: &[(&str, u32)] = &[
    ("gb200", 100),
    ("b200", 100),
    ("b100", 100),
    ("gb10", 121),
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
    ("rtx3090", 86),
    ("rtx4090", 89),
    ("l40", 89),
    ("l4", 89),
    ("rtx2080", 75),
    ("t4", 75),
    ("v100", 70),
    ("p100", 60),
];

/// The architecture of one word of a GRES type or feature: `a100`, or
/// `l40s` (a suffix of letters), but not `a100` for `a10`.
fn arch_of_word(word: &str) -> Option<u32> {
    let word = word.to_ascii_lowercase();
    GPU_TYPE_ARCHS.iter().find_map(|&(name, arch)| {
        let rest = word.strip_prefix(name)?;
        rest.chars().all(|c| c.is_ascii_alphabetic()).then_some(arch)
    })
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

/// The queues of the new machine, in its order, and its default one.
struct Queues {
    /// Queues without GPUs.
    cpu: Vec<String>,
    /// Queues with GPUs that a CUDA build can use.
    cuda: Vec<String>,
    /// Queues with GPUs of another vendor: only the CPU build runs there.
    other_gpu: Vec<String>,
    default: String,
}

impl Queues {
    /// Where a flavor's jobs go without -q when the machine's default
    /// queue is not one of `preferred`: the first of them.
    fn default_among(&self, preferred: &[String]) -> Option<String> {
        (!preferred.is_empty() && !preferred.contains(&self.default)).then(|| preferred[0].clone())
    }
}

/// Make the copy of `generic` at `target` (its `meta.toml` already parsed
/// into `table`) the machine that `kinds` (one per slot, from [`resolve`])
/// describe, from `facts`. The caller writes `table` back.
pub fn apply(kinds: &[&Kind], facts: &mut Facts, target: &Path, table: &mut toml::Table) -> Res<()> {
    let slurm = kinds.contains(&SLURM);
    let cuda = kinds.contains(&CUDA);
    if !slurm && !cuda {
        // generic and cpu: generic as it is.
        return Ok(());
    }
    let mut description = if slurm { "Slurm cluster" } else { "Single-node workstation, no batch system" }.to_owned();
    if cuda {
        description.push_str(", CUDA build");
    }
    sub(table, "machine").insert("description".into(), description.into());

    let mut queues = if slurm {
        apply_slurm(facts, target, table)?
    } else {
        Queues { cpu: vec!["local".into()], cuda: Vec::new(), other_gpu: Vec::new(), default: "local".into() }
    };
    let optionlists = target.join("optionlists");
    let generic = optionlists.join("default.toml");
    // A Slurm job runs on other nodes than its build: -march=native would
    // name the build node's CPU. The flavors name the oldest one instead.
    let march = slurm.then(|| march_of(facts));
    if let Some(march) = &march
        && (set_march(&generic, march.flags())? || cuda)
    {
        march.note(facts);
    }
    let cpu_path = if cuda {
        apply_cuda(facts, slurm, march.as_ref(), target, table, &mut queues)?;
        // generic's optionlist becomes the flavor `cpu`. It is never the
        // default beside `cuda`: a build names its flavor (or gets `cuda`
        // where every queue has NVIDIA GPUs), so nobody builds for the CPUs
        // while meaning the GPUs.
        let path = optionlists.join("cpu.toml");
        let text = fs::read_to_string(&generic).with_context(|| format!("Failed to read '{}'", generic.display()))?;
        write_file(&path, &text.replacen("(flavor \"default\")", "(flavor \"cpu\")", 1))?;
        fs::remove_file(&generic).with_context(|| format!("Failed to remove '{}'", generic.display()))?;
        path
    } else {
        generic
    };
    // The CPU build runs on every queue, and without -q on a CPU queue.
    let cpu_default = queues.default_among(&queues.cpu);
    let description = cuda.then_some("CPU build");
    edit_header(&cpu_path, false, description, &[], false, cpu_default.as_deref())?;
    if slurm {
        facts.notes.push(format!(
            "To build in the queue by default, set [build] default-action = \"submit\" in '{}'.",
            target.join("meta.toml").display()
        ));
    }
    Ok(())
}

fn apply_slurm(facts: &mut Facts, target: &Path, table: &mut toml::Table) -> Res<Queues> {
    let scheduler: toml::Table = SLURM_SCHEDULER.parse().expect("the Slurm scheduler table parses");
    let mut queues_tbl = toml::Table::new();
    let mut queues = Queues { cpu: Vec::new(), cuda: Vec::new(), other_gpu: Vec::new(), default: String::new() };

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
            }
            match p.vendor() {
                None => queues.cpu.push(p.name.clone()),
                Some(Vendor::Other) => queues.other_gpu.push(p.name.clone()),
                Some(Vendor::Nvidia | Vendor::Unknown) => queues.cuda.push(p.name.clone()),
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
        facts.notes.push(format!("Slurm partitions: {}.", described.join(", ")));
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
    for (path, body) in [
        ("submitscripts/default.sh", include_str!("kind/slurm/submit.sh")),
        ("submitscripts/test.sh", include_str!("kind/slurm/submit-test.sh")),
        ("runscripts/default.sh", include_str!("kind/slurm/run.sh")),
        ("runscripts/test.sh", include_str!("kind/slurm/run-test.sh")),
        ("buildsubmitscripts/default.sh", include_str!("kind/slurm/build-submit.sh")),
    ] {
        write_file(&target.join(path), body)?;
    }
    Ok(queues)
}

/// Write the flavor `cuda`, for the queues whose GPUs can run it.
fn apply_cuda(facts: &mut Facts, slurm: bool, march: Option<&March>, target: &Path, table: &mut toml::Table, queues: &mut Queues) -> Res<()> {
    let meta = target.join("meta.toml");
    if queues.cuda.is_empty() {
        if facts.partitions.is_empty() {
            // A workstation, or a Slurm machine with no partitions known:
            // its one queue is where the GPUs are.
            for name in std::mem::take(&mut queues.cpu) {
                if let Some(q) = sub(table, "queues").get_mut(&name).and_then(|q| q.as_table_mut()) {
                    q.insert("gpu".into(), true.into());
                }
                queues.cuda.push(name);
            }
        } else {
            facts.notes.push("No Slurm partition has NVIDIA GPUs.".into());
            facts.notes.push(format!("Mark the GPU partitions with gpu = true in '{}'.", meta.display()));
        }
    }
    let unnamed: Vec<&str> = facts
        .partitions
        .iter()
        .filter(|p| p.vendor() == Some(Vendor::Unknown))
        .map(|p| p.name.as_str())
        .collect();
    if !unnamed.is_empty() {
        facts.notes.push(format!("Took the unnamed GPUs on {} for NVIDIA's.", unnamed.join(", ")));
    }
    if !queues.other_gpu.is_empty() {
        facts.notes.push(format!("Only flavor cpu runs on {}, whose GPUs are not NVIDIA's.", queues.other_gpu.join(", ")));
    }

    // The GPUs on the partitions describe the nodes that run the build; a
    // GPU on this host (a workstation, or a login node) comes next.
    let mut archs: Vec<u32> = Vec::new();
    for arch in facts.partitions.iter().filter(|p| queues.cuda.contains(&p.name)).flat_map(Partition::cuda_archs) {
        if !archs.contains(&arch) {
            archs.push(arch);
        }
    }
    archs.sort_unstable();
    if archs.is_empty() {
        archs = facts.host_cuda_archs.clone();
    }
    let path = target.join("optionlists").join("cuda.toml");
    if archs.is_empty() {
        archs.push(FALLBACK_CUDA_ARCH);
        facts.notes.push("Found no GPU to read the CUDA architecture from.".into());
        facts.notes.push(format!("Check sm_{FALLBACK_CUDA_ARCH} against the GPUs in '{}'.", path.display()));
    } else {
        let names: Vec<String> = archs.iter().map(|a| format!("sm_{a}")).collect();
        facts.notes.push(format!("CUDA architecture: {}.", names.join(", ")));
    }
    write_file(&path, &cuda_optionlist(&archs))?;
    if let Some(march) = march {
        set_march(&path, march.flags())?;
    }
    let cuda_default = queues.default_among(&queues.cuda);
    // The one case for a default flavor: every queue has NVIDIA GPUs. The
    // partitions of a Slurm machine must be known for that: a placeholder
    // queue says nothing of them.
    let only_cuda = queues.cpu.is_empty()
        && queues.other_gpu.is_empty()
        && !queues.cuda.is_empty()
        && (!slurm || !facts.partitions.is_empty());
    edit_header(&path, only_cuda, None, &queues.cuda, true, cuda_default.as_deref())?;
    if only_cuda {
        facts.notes.push("Every queue has NVIDIA GPUs: flavor cuda is the default.".into());
        facts.notes.push("Build for the CPUs with --flavor cpu.".into());
    } else {
        facts.notes.push("Build with --flavor cpu or --flavor cuda.".into());
    }
    Ok(())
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

/// The CPU that the flavors of a Slurm machine are built for.
enum March {
    /// The least x86-64 level of the nodes and this host.
    Level(u8),
    /// Partitions whose features name no CPU, or none known at all.
    Unnamed(Vec<String>),
    /// No x86-64 node: the x86-64 levels do not apply.
    NotX86,
}

/// The oldest CPU of the nodes: every partition is a node that may run a
/// job, or the build. This host runs a foreground build.
fn march_of(facts: &Facts) -> March {
    let unnamed: Vec<String> =
        facts.partitions.iter().filter(|p| p.isa == Isa::Unknown).map(|p| p.name.clone()).collect();
    if facts.partitions.is_empty() || !unnamed.is_empty() {
        return March::Unnamed(unnamed);
    }
    // An Arm partition runs no x86-64 build at all: it does not lower the
    // level of the others.
    let level = facts.partitions.iter().filter_map(|p| if let Isa::X86(l) = p.isa { Some(l) } else { None }).min();
    match level {
        Some(level) => March::Level(level.min(facts.host_x86_level.unwrap_or(4))),
        None => March::NotX86,
    }
}

impl March {
    /// What -march=native becomes: nothing when no CPU can be named.
    fn flags(&self) -> &'static str {
        match self {
            March::Level(level) => march_flags(*level),
            March::Unnamed(_) | March::NotX86 => "",
        }
    }

    fn note(&self, facts: &mut Facts) {
        let any = "The flavors build for any x86-64 CPU.";
        match self {
            March::Level(level) => match march_flags(*level).split_whitespace().next() {
                Some(march) => facts.notes.push(format!("The flavors build for the oldest CPU found: {march}.")),
                None => facts.notes.push(any.into()),
            },
            March::Unnamed(names) => {
                if !names.is_empty() {
                    facts.notes.push(format!("No CPU model in the node features of {}.", names.join(", ")));
                }
                facts.notes.push(any.into());
            }
            March::NotX86 => {}
        }
    }
}

/// Put `flags` in place of `-march=native` in every option of the
/// optionlist at `path`, keeping its comments. True when one had it.
fn set_march(path: &Path, flags: &str) -> Res<bool> {
    const NATIVE: &str = "-march=native";
    let text = fs::read_to_string(path).with_context(|| format!("Failed to read '{}'", path.display()))?;
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("Failed to parse '{}'", path.display()))?;
    let Some(options) = doc.get_mut("options").and_then(|i| i.as_table_like_mut()) else { return Ok(false) };
    let mut replaced = false;
    for (_, item) in options.iter_mut() {
        let Some(value) = item.as_value_mut() else { continue };
        let Some(old) = value.as_str().filter(|s| s.split_whitespace().any(|w| w == NATIVE)) else { continue };
        let new = old
            .split_whitespace()
            .flat_map(|w| if w == NATIVE { flags.split_whitespace().collect() } else { vec![w] })
            .collect::<Vec<_>>()
            .join(" ");
        let decor = value.decor().clone();
        *value = toml_edit::Value::from(new);
        *value.decor_mut() = decor;
        replaced = true;
    }
    if replaced {
        write_file(path, &doc.to_string())?;
    }
    Ok(replaced)
}

/// Set an optionlist's `[cactup]` header, keeping its comments: `default`
/// when `default` holds, its `description` when given, and `[cactup.runs-on]`: `queues` (removed
/// when empty, which means any queue), `gpu`, and `default-queue` (removed
/// when `None`).
fn edit_header(path: &Path, default: bool, description: Option<&str>, queues: &[String], gpu: bool, default_queue: Option<&str>) -> Res<()> {
    let text = fs::read_to_string(path).with_context(|| format!("Failed to read '{}'", path.display()))?;
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("Failed to parse '{}'", path.display()))?;
    let cactup = doc
        .entry("cactup")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .context("[cactup] is not a table")?;
    if (default || description.is_some()) && cactup.is_implicit() {
        // An implicit [cactup] has no header line of its own: the one that
        // it gains goes where [cactup.runs-on] was, with the comment above.
        cactup.set_implicit(false);
        if let Some(runs_on) = cactup.get_mut("runs-on").and_then(|i| i.as_table_mut()) {
            let prefix = runs_on.decor().prefix().cloned();
            let position = runs_on.position();
            runs_on.decor_mut().set_prefix("\n");
            if let Some(prefix) = prefix {
                cactup.decor_mut().set_prefix(prefix);
            }
            if let Some(position) = position {
                cactup.set_position(Some(position));
            }
        }
    }
    if default {
        cactup["default"] = toml_edit::value(true);
    }
    if let Some(description) = description {
        cactup["description"] = toml_edit::value(description);
    }
    let runs_on = cactup
        .entry("runs-on")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .context("[cactup.runs-on] is not a table")?;
    if queues.is_empty() {
        runs_on.remove("queues");
    } else {
        runs_on["queues"] = toml_edit::value(queues.iter().collect::<toml_edit::Array>());
    }
    runs_on["gpu"] = toml_edit::value(gpu);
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
            assert!(err.ends_with("cuda where NVIDIA GPUs are found."), "{err}");
        }
        let err = names(&["slurm,pbs"]).unwrap_err().to_string();
        assert!(err.starts_with("Unknown machine kind \"pbs\"."), "{err}");
        assert!(err.contains("cuda"), "{err}");
    }

    #[test]
    fn kinds_of_one_slot_do_not_combine() {
        let err = names(&["generic", "slurm"]).unwrap_err().to_string();
        assert_eq!(err, "Kinds \"generic\" and \"slurm\" cannot be combined.\nBoth set how jobs run.");
        let err = names(&["cuda,cpu"]).unwrap_err().to_string();
        assert_eq!(err, "Kinds \"cuda\" and \"cpu\" cannot be combined.\nBoth set what the build targets.");
        assert_eq!(names(&["generic,cuda"]).unwrap(), ["generic", "cuda"]);
    }

    fn gpu_partition(name: &str, types: &[&str], features: &[&str]) -> Partition {
        Partition {
            name: name.into(),
            gpus: 2,
            gpu_types: types.iter().map(|s| s.to_string()).collect(),
            features: features.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn resolved(given: &str, facts: &mut Facts) -> Vec<&'static str> {
        let given = if given.is_empty() { Vec::new() } else { parse(&[given.to_owned()]).unwrap() };
        resolve(&given, facts).into_iter().map(|k| k.name).collect()
    }

    #[test]
    fn kinds_not_given_are_inferred() {
        // Nothing found: what a bare create always made.
        let mut facts = Facts::default();
        assert_eq!(resolved("", &mut facts), ["generic", "cpu"]);
        assert!(facts.notes.is_empty(), "{:?}", facts.notes);

        // A GPU on a workstation.
        let mut facts = Facts { host_cuda_archs: vec![89], ..Default::default() };
        assert_eq!(resolved("", &mut facts), ["generic", "cuda"]);
        assert_eq!(facts.notes, ["Found NVIDIA GPUs on this host: kind cuda."]);

        // A Slurm cluster whose partitions have no GPUs: a GPU on the login
        // node says nothing about the nodes.
        let cpu = Partition { name: "workq".into(), ..Default::default() };
        let mut facts =
            Facts { slurm: Slurm::Answered, partitions: vec![cpu.clone()], host_cuda_archs: vec![80], ..Default::default() };
        assert_eq!(resolved("", &mut facts), ["slurm", "cpu"]);
        assert_eq!(facts.notes, ["Found Slurm: kind slurm."]);

        // NVIDIA GPUs on two partitions, AMD ones on a third.
        let partitions = vec![
            cpu.clone(),
            gpu_partition("gpu", &["a100"], &[]),
            gpu_partition("mi", &["mi250x"], &[]),
            gpu_partition("bare", &[], &[]),
        ];
        let mut facts = Facts { slurm: Slurm::Answered, partitions, ..Default::default() };
        assert_eq!(resolved("", &mut facts), ["slurm", "cuda"]);
        assert_eq!(facts.notes, ["Found Slurm: kind slurm.", "Found NVIDIA GPUs on gpu, bare: kind cuda."]);

        // A slot given on --kind is never inferred.
        let mut facts = Facts { slurm: Slurm::Answered, host_cuda_archs: vec![80], ..Default::default() };
        assert_eq!(resolved("generic", &mut facts), ["generic", "cuda"]);
        let mut facts = Facts { host_cuda_archs: vec![80], ..Default::default() };
        assert_eq!(resolved("cpu", &mut facts), ["generic", "cpu"]);
    }

    /// An `sinfo` that is installed but fails leaves a machine without
    /// Slurm, and says why; one given --kind slurm says why it has no
    /// partitions.
    #[test]
    fn a_broken_sinfo_is_said() {
        let broken = || Facts { slurm: Slurm::Broken("sinfo failed: no controller".into()), ..Default::default() };
        let mut facts = broken();
        assert_eq!(resolved("", &mut facts), ["generic", "cpu"]);
        assert_eq!(facts.notes, ["sinfo failed: no controller.", "Pass --kind slurm for a Slurm machine."]);
        let mut facts = broken();
        assert_eq!(resolved("slurm", &mut facts), ["slurm", "cpu"]);
        assert_eq!(facts.notes, ["sinfo failed: no controller."]);
        let mut facts = Facts::default();
        assert_eq!(resolved("slurm", &mut facts), ["slurm", "cpu"]);
        assert_eq!(facts.notes, ["sinfo is not installed here."]);
        let mut facts = Facts { slurm: Slurm::Answered, ..Default::default() };
        assert_eq!(resolved("", &mut facts), ["slurm", "cpu"]);
        assert_eq!(facts.notes, ["Found Slurm: kind slurm."]);
        let mut facts = Facts { slurm: Slurm::Answered, ..Default::default() };
        resolved("slurm", &mut facts);
        assert_eq!(facts.notes, ["sinfo listed no partitions."]);
    }

    #[test]
    fn gpu_vendors_from_types_and_features() {
        let vendor = |types: &[&str], features: &[&str]| gpu_partition("p", types, features).vendor();
        assert_eq!(vendor(&["a100"], &[]), Some(Vendor::Nvidia));
        assert_eq!(vendor(&["nvidia_a100-sxm4-80gb"], &[]), Some(Vendor::Nvidia));
        assert_eq!(vendor(&[], &["amd", "epyc", "a100"]), Some(Vendor::Nvidia), "amd names the CPUs");
        assert_eq!(vendor(&["tesla"], &[]), Some(Vendor::Nvidia));
        assert_eq!(vendor(&["mi250x"], &[]), Some(Vendor::Other));
        assert_eq!(vendor(&[], &["gfx90a"]), Some(Vendor::Other));
        assert_eq!(vendor(&["max1550"], &[]), Some(Vendor::Other));
        assert_eq!(vendor(&[], &["amd", "rome"]), Some(Vendor::Unknown));
        assert_eq!(vendor(&[], &[]), Some(Vendor::Unknown));
        assert_eq!(Partition::default().vendor(), None, "no GPUs");
    }

    #[test]
    fn sinfo_lines_merge_into_partitions() {
        let out = "\
workq*|3-00:00:00|64|256000|(null)|(null)
workq*|3-00:00:00|48|192000|(null)|skylake
gpu4|2-00:00:00|64|512000|gpu:a100:4(S:0-1)|amd,Rome
gpu2|infinite|64|512000|gpu:a100:2(S:0,1)|(null)
debug|30:00|64+|256000|(null)|(null)
junk line
";
        let parts = parse_sinfo(out);
        let names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["workq", "gpu4", "gpu2", "debug"]);
        let workq = &parts[0];
        assert!(workq.default);
        assert_eq!((workq.cpus, workq.memory, workq.gpus), (Some(48), Some(192000), 0), "the smallest node");
        assert_eq!(workq.max_walltime, Some(Walltime(3 * 86400)));
        assert_eq!(workq.features, ["skylake"]);
        assert_eq!((parts[1].gpus, parts[1].gpu_types.as_slice()), (4, &["a100".to_owned()][..]));
        assert_eq!(parts[1].features, ["amd", "rome"]);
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
        let archs = |types: &[&str]| gpu_partition("p", types, &[]).cuda_archs().collect::<Vec<_>>();
        assert_eq!(archs(&["a100"]), [80]);
        assert_eq!(archs(&["a10"]), [86], "not the A100");
        assert_eq!(archs(&["h100_80gb"]), [90]);
        assert_eq!(archs(&["nvidia_a100-sxm4-80gb"]), [80]);
        assert_eq!(archs(&["l40s"]), [89]);
        assert_eq!(archs(&["gh200"]), [90]);
        assert_eq!(archs(&["gb10"]), [121]);
        assert!(archs(&["mystery", "t40"]).is_empty());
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
        // `cactup build` sets the switches; the file only gives their flags.
        let options = crate::mdb::optionlist::Optionlist::parse(&two).unwrap().render();
        for line in ["DEBUG = ", "OPTIMISE = ", "PROFILE = "] {
            assert!(!options.lines().any(|l| l.starts_with(line)), "{line}:\n{options}");
        }
        assert!(options.contains("-O2 -fvect-cost-model=dynamic -march=native"), "machine create replaces it on a cluster");
        assert!(options.contains("CXX_PROFILE_FLAGS = -pg"), "{options}");
    }

    /// -march=native is replaced, and nothing else: not the other flags,
    /// not the comments.
    #[test]
    fn march_native_is_replaced_in_every_option() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cpu.toml");
        let text = "# keep me\n[options]\nVERSION = \"1\"\n\
                    C_OPTIMISE_FLAGS = \"-O2 -march=native\"  # trailing\n\
                    CXX_OPTIMISE_FLAGS = \"-march=native\"\nCFLAGS = \"-g\"\n";
        fs::write(&path, text).unwrap();
        assert!(set_march(&path, "-march=haswell -mtune=generic").unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "# keep me\n[options]\nVERSION = \"1\"\n\
             C_OPTIMISE_FLAGS = \"-O2 -march=haswell -mtune=generic\"  # trailing\n\
             CXX_OPTIMISE_FLAGS = \"-march=haswell -mtune=generic\"\nCFLAGS = \"-g\"\n"
        );
        assert!(!set_march(&path, "").unwrap(), "nothing left to replace");
        assert_eq!(fs::read_to_string(&path).unwrap(), after);

        // No CPU to name: the flag goes.
        fs::write(&path, text).unwrap();
        assert!(set_march(&path, "").unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("C_OPTIMISE_FLAGS = \"-O2\"  # trailing\nCXX_OPTIMISE_FLAGS = \"\"\n"), "{after}");
    }

    #[test]
    fn cpus_from_node_features() {
        let isa = |features: &[&str]| Isa::of_features(&features.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(isa(&["intel", "cascadelake"]), Isa::X86(4));
        assert_eq!(isa(&["skylake-avx512"]), Isa::X86(4), "avx512 says more than skylake");
        assert_eq!(isa(&["skylake"]), Isa::X86(3), "a client Skylake has no AVX-512");
        assert_eq!(isa(&["amd", "epyc", "rome"]), Isa::X86(3));
        assert_eq!(isa(&["amd", "epyc", "genoa"]), Isa::X86(4));
        assert_eq!(isa(&["intel", "sandybridge"]), Isa::X86(2));
        assert_eq!(isa(&["grace"]), Isa::Arm);
        assert_eq!(isa(&["amd", "gpu"]), Isa::Unknown);
        assert_eq!(isa(&[]), Isa::Unknown);
        assert_eq!(isa(&["grace", "haswell"]), Isa::Unknown, "contradicting words name nothing");
    }

    /// A partition of several node shapes runs what all of them run.
    #[test]
    fn a_partition_runs_what_its_oldest_node_runs() {
        let parts = parse_sinfo(
            "mixed|1:00:00|48|192000|(null)|intel,haswell\n\
             mixed|1:00:00|48|192000|(null)|intel,cascadelake\n\
             vague|1:00:00|48|192000|(null)|intel,cascadelake\n\
             vague|1:00:00|48|192000|(null)|bigmem\n",
        );
        assert_eq!(parts[0].isa, Isa::X86(3));
        assert_eq!(parts[1].isa, Isa::Unknown, "a node shape with no CPU named");
    }

    #[test]
    fn host_levels_from_cpu_flags() {
        let v2 = ["cx16", "popcnt", "ssse3", "sse4_1", "sse4_2"];
        let v3 = ["avx", "avx2", "bmi1", "bmi2", "fma", "f16c", "movbe", "aes", "pclmulqdq", "rdrand", "fsgsbase", "xsaveopt"];
        let v4 = ["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl", "adx", "rdseed", "clflushopt", "clwb"];
        assert_eq!(level_of_flags(&["sse2"]), 1);
        assert_eq!(level_of_flags(&v2), 2);
        assert_eq!(level_of_flags(&[&v2[..], &v3[..]].concat()), 3);
        assert_eq!(level_of_flags(&[&v2[..], &v3[..], &v4[..]].concat()), 4);
        assert_eq!(level_of_flags(&[&v2[..], &v4[..]].concat()), 2, "AVX-512 without AVX2 is not a level");
    }

    #[test]
    fn the_oldest_cpu_is_the_target() {
        let part = |name: &str, isa: Isa| Partition { name: name.into(), isa, ..Default::default() };
        let facts = |parts: Vec<Partition>, host: Option<u8>| Facts {
            slurm: Slurm::Answered,
            partitions: parts,
            host_x86_level: host,
            ..Default::default()
        };
        let level = |f: &Facts| match march_of(f) {
            March::Level(l) => Some(l),
            _ => None,
        };
        assert_eq!(level(&facts(vec![part("a", Isa::X86(4)), part("b", Isa::X86(3))], Some(4))), Some(3));
        assert_eq!(level(&facts(vec![part("a", Isa::X86(4))], Some(2))), Some(2), "this host builds too");
        assert_eq!(level(&facts(vec![part("a", Isa::X86(4)), part("arm", Isa::Arm)], None)), Some(4));
        assert!(matches!(march_of(&facts(vec![part("arm", Isa::Arm)], None)), March::NotX86));
        match march_of(&facts(vec![part("a", Isa::X86(4)), part("b", Isa::Unknown)], Some(4))) {
            March::Unnamed(names) => assert_eq!(names, ["b"]),
            _ => panic!("one unnamed partition names no level"),
        }
        assert!(matches!(march_of(&facts(Vec::new(), Some(4))), March::Unnamed(n) if n.is_empty()));
        assert_eq!(march_flags(3), "-march=haswell -mtune=generic");
        assert_eq!(march_flags(1), "");
    }
}
