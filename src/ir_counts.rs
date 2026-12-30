//! Counts of the instructions of the evaluator, and of the machine instructions of its phases.
//!
//! A run counts nothing unless `EMET_IR_COUNTS` or `EMET_IR_PHASES` is set, so that the counts
//! can also be taken where a host embeds the evaluator.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};

/// The name of a kind of instruction.
pub(crate) type Kind = &'static str;

#[derive(Default)]
struct Totals {
    made: BTreeMap<Kind, u64>,
    executed: BTreeMap<[Kind; 3], u64>,
    /// The scopes that the lookups of local variables passed, by their number.
    depths: BTreeMap<usize, u64>,
    phases: BTreeMap<Kind, (u64, u64)>,
}

static TOTALS: Mutex<Totals> = Mutex::new(Totals {
    made: BTreeMap::new(),
    executed: BTreeMap::new(),
    depths: BTreeMap::new(),
    phases: BTreeMap::new(),
});

fn flag(cell: &'static OnceLock<bool>, name: &str) -> bool {
    *cell.get_or_init(|| std::env::var_os(name).is_some())
}

/// Whether the instructions of the evaluator are counted.
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    flag(&ENABLED, "EMET_IR_COUNTS")
}

fn phases_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    flag(&ENABLED, "EMET_IR_PHASES")
}

/// Whether the optimisation `number` runs: all do, unless `EMET_TRIALS` lists those that do.
#[inline]
pub(crate) fn trial(number: u32) -> bool {
    static TRIALS: OnceLock<u64> = OnceLock::new();
    let trials = TRIALS.get_or_init(|| match std::env::var("EMET_TRIALS") {
        Ok(list) => list
            .split(',')
            .filter_map(|number| number.trim().parse::<u32>().ok())
            .fold(0, |bits, number| bits | 1 << number),
        Err(_) => u64::MAX,
    });
    trials >> number & 1 == 1
}

fn totals() -> std::sync::MutexGuard<'static, Totals> {
    TOTALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Counts an instruction that the lowering made.
pub(crate) fn made(kind: Kind) {
    *totals().made.entry(kind).or_default() += 1;
}

/// The instructions that one machine executed.
#[derive(Default)]
pub(crate) struct Executed {
    before: [Kind; 2],
    counts: BTreeMap<[Kind; 3], u64>,
    depths: BTreeMap<usize, u64>,
}

impl Executed {
    pub(crate) fn start() -> Option<Box<Self>> {
        enabled().then(Box::default)
    }

    pub(crate) fn step(&mut self, kind: Kind) {
        let [first, second] = self.before;
        *self.counts.entry([first, second, kind]).or_default() += 1;
        self.before = [second, kind];
    }

    pub(crate) fn lookup(&mut self, depth: usize) {
        *self.depths.entry(depth).or_default() += 1;
    }
}

impl Drop for Executed {
    fn drop(&mut self) {
        let mut totals = totals();
        for (kinds, count) in &self.counts {
            *totals.executed.entry(*kinds).or_default() += count;
        }
        for (depth, count) in &self.depths {
            *totals.depths.entry(*depth).or_default() += count;
        }
    }
}

/// Adds the machine instructions of the process to a phase until it is dropped.
pub(crate) struct Phase(Option<(Kind, u64)>);

impl Phase {
    pub(crate) fn start(name: Kind) -> Self {
        Self(phases_enabled().then(|| (name, machine_instructions())))
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if let Some((name, before)) = self.0 {
            let spent = machine_instructions().saturating_sub(before);
            let mut totals = totals();
            let entry = totals.phases.entry(name).or_default();
            entry.0 += 1;
            entry.1 += spent;
        }
    }
}

/// Runs `f`, and adds the machine instructions of the process to the phase `name`.
pub(crate) fn phase<R>(name: Kind, f: impl FnOnce() -> R) -> R {
    let _phase = Phase::start(name);
    f()
}

/// The instructions that this process retired so far, or 0 where the system does not tell.
#[must_use]
pub fn machine_instructions() -> u64 {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
        }
        let mut info = [0u64; 64];
        let pid = std::process::id().cast_signed();
        // `RUSAGE_INFO_V4` has 37 words, and `ri_instructions` is word 31.
        if unsafe { proc_pid_rusage(pid, 4, info.as_mut_ptr()) } == 0 {
            return info[31];
        }
    }
    0
}

fn write_ranked(out: &mut String, title: &str, counts: BTreeMap<String, u64>, limit: usize) {
    let total: u64 = counts.values().sum();
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let _ = writeln!(out, "{title}: {total}");
    for (name, count) in rows.into_iter().take(limit) {
        let share = count as f64 * 100.0 / total.max(1) as f64;
        let _ = writeln!(out, "  {count:>12} {share:>5.1}%  {name}");
    }
}

/// The counts since the start of the process.
#[must_use]
pub fn report() -> String {
    let totals = totals();
    let mut out = String::new();
    let joined = |len: usize| {
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for (kinds, count) in &totals.executed {
            let run = &kinds[3 - len..];
            if run.iter().all(|kind| !kind.is_empty()) {
                *counts.entry(run.join(" > ")).or_default() += count;
            }
        }
        counts
    };
    if enabled() {
        let made = totals.made.iter().map(|(k, n)| ((*k).to_owned(), *n));
        write_ranked(&mut out, "made", made.collect(), 60);
        write_ranked(&mut out, "executed", joined(1), 60);
        write_ranked(&mut out, "pairs", joined(2), 30);
        write_ranked(&mut out, "triples", joined(3), 30);
        let depths = totals.depths.iter().map(|(d, n)| (d.to_string(), *n));
        write_ranked(&mut out, "scopes passed by a lookup", depths.collect(), 20);
    }
    for (name, (runs, spent)) in &totals.phases {
        let _ = writeln!(
            out,
            "phase {name:<24} runs={runs:>8} instructions={spent:>14}"
        );
    }
    out
}
