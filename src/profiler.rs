//! Zero-dependency opt-in profiler infrastructure for compilation, LSP/static analysis,
//! and the CEK evaluator (ADR 0039).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;

use crate::compiler::mcore::OptimizationStats;

/// Non-panicking monotonic timer safe on `wasm32-unknown-unknown` (`ADR 0039 I5`).
#[derive(Debug, Clone, Copy)]
pub struct ProfileTimer {
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    start: std::time::Instant,
}

impl ProfileTimer {
    /// Starts a monotonic timer (no-op on non-WASI `wasm32`).
    #[inline]
    #[must_use]
    pub fn start() -> Self {
        Self {
            #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
            start: std::time::Instant::now(),
        }
    }

    /// Returns elapsed microseconds since `start()`, or `0` on non-WASI `wasm32`.
    #[inline]
    #[must_use]
    pub fn elapsed_us(&self) -> u64 {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            0
        }
    }
}

/// Measures `f` and adds elapsed microseconds into `slot` only when `slot` is `Some`.
#[inline]
pub(crate) fn measure_opt_us<R>(slot: Option<&mut u64>, f: impl FnOnce() -> R) -> R {
    if let Some(s) = slot {
        let timer = ProfileTimer::start();
        let out = f();
        *s = s.saturating_add(timer.elapsed_us());
        out
    } else {
        f()
    }
}

/// CLI/API output mode for opt-in profiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfileMode {
    #[default]
    Off,
    Human,
    Json,
}

impl ProfileMode {
    /// Resolves [`ProfileMode`] from boolean `--profile` / `--profile-json` flags.
    #[must_use]
    pub const fn from_flags(profile: bool, profile_json: bool) -> Self {
        if profile_json {
            Self::Json
        } else if profile {
            Self::Human
        } else {
            Self::Off
        }
    }

    /// Returns `true` when profiling output is requested.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Shared CLI flag parser helper for `--profile` and `--profile-json`.
pub fn parse_profile_flag(arg: &str, profile: &mut bool, profile_json: &mut bool) -> bool {
    match arg {
        "--profile" => {
            *profile = true;
            true
        }
        "--profile-json" => {
            *profile_json = true;
            true
        }
        _ => false,
    }
}

/// Shared formatter trait for emitting profile reports or single-line JSON to `stderr`.
pub trait ProfileOutput {
    fn format_report(&self) -> String;
    fn to_json_string(&self) -> String;
}

/// Writes `report` to `stderr` according to `mode`; no-op when `ProfileMode::Off`.
pub fn write_profile_stderr<T: ProfileOutput>(
    mode: ProfileMode,
    report: &T,
    stderr: &mut dyn Write,
) {
    match mode {
        ProfileMode::Off => {}
        ProfileMode::Human => {
            let text = report.format_report();
            let _ = stderr.write_all(text.as_bytes());
            if !text.ends_with('\n') {
                let _ = writeln!(stderr);
            }
            let _ = stderr.flush();
        }
        ProfileMode::Json => {
            let line = report.to_json_string();
            let _ = writeln!(stderr, "{line}");
            let _ = stderr.flush();
        }
    }
}

/// Nine-phase + pattern-exhaustiveness timings for `src/typesys.rs` (`ADR 0039`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TypeCheckProfile {
    pub std_imports_us: u64,
    pub type_and_data_kinds_us: u64,
    pub effect_and_class_collect_us: u64,
    pub defaults_collect_us: u64,
    pub instances_resolve_us: u64,
    pub top_sigs_collect_us: u64,
    pub instance_methods_check_us: u64,
    pub fun_groups_infer_us: u64,
    pub main_and_allowed_effects_us: u64,
    pub pattern_exhaustiveness_us: u64,
    pub total_us: u64,
    pub checked_modules: usize,
    pub checked_fun_groups: usize,
    pub checked_decls: usize,
}

impl TypeCheckProfile {
    /// Accumulates another [`TypeCheckProfile`] into `self`.
    pub fn merge_from(&mut self, other: &Self) {
        self.std_imports_us = self.std_imports_us.saturating_add(other.std_imports_us);
        self.type_and_data_kinds_us = self
            .type_and_data_kinds_us
            .saturating_add(other.type_and_data_kinds_us);
        self.effect_and_class_collect_us = self
            .effect_and_class_collect_us
            .saturating_add(other.effect_and_class_collect_us);
        self.defaults_collect_us = self
            .defaults_collect_us
            .saturating_add(other.defaults_collect_us);
        self.instances_resolve_us = self
            .instances_resolve_us
            .saturating_add(other.instances_resolve_us);
        self.top_sigs_collect_us = self
            .top_sigs_collect_us
            .saturating_add(other.top_sigs_collect_us);
        self.instance_methods_check_us = self
            .instance_methods_check_us
            .saturating_add(other.instance_methods_check_us);
        self.fun_groups_infer_us = self
            .fun_groups_infer_us
            .saturating_add(other.fun_groups_infer_us);
        self.main_and_allowed_effects_us = self
            .main_and_allowed_effects_us
            .saturating_add(other.main_and_allowed_effects_us);
        self.pattern_exhaustiveness_us = self
            .pattern_exhaustiveness_us
            .saturating_add(other.pattern_exhaustiveness_us);
        self.total_us = self.total_us.saturating_add(other.total_us);
        self.checked_modules = self.checked_modules.saturating_add(other.checked_modules);
        self.checked_fun_groups = self
            .checked_fun_groups
            .saturating_add(other.checked_fun_groups);
        self.checked_decls = self.checked_decls.saturating_add(other.checked_decls);
    }

    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "TypeCheck Profile (modules={}, fun_groups={}, decls={}, total={} us):",
            self.checked_modules, self.checked_fun_groups, self.checked_decls, self.total_us
        );
        let denom = self.total_us.max(1);
        for (name, us) in [
            ("std_imports", self.std_imports_us),
            ("type_and_data_kinds", self.type_and_data_kinds_us),
            ("effect_and_class_collect", self.effect_and_class_collect_us),
            ("defaults_collect", self.defaults_collect_us),
            ("instances_resolve", self.instances_resolve_us),
            ("top_sigs_collect", self.top_sigs_collect_us),
            ("instance_methods_check", self.instance_methods_check_us),
            ("fun_groups_infer", self.fun_groups_infer_us),
            ("main_and_allowed_effects", self.main_and_allowed_effects_us),
            ("pattern_exhaustiveness", self.pattern_exhaustiveness_us),
        ] {
            let _ = writeln!(out, "  {name:<26} {us:>10} us ({:>5.1}%)", pct(us, denom));
        }
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(384);
        self.push_json(&mut out);
        out
    }

    fn push_json(&self, out: &mut String) {
        let _ = write!(
            out,
            "{{\"std_imports_us\":{},\"type_and_data_kinds_us\":{},\"effect_and_class_collect_us\":{},\"defaults_collect_us\":{},\"instances_resolve_us\":{},\"top_sigs_collect_us\":{},\"instance_methods_check_us\":{},\"fun_groups_infer_us\":{},\"main_and_allowed_effects_us\":{},\"pattern_exhaustiveness_us\":{},\"total_us\":{},\"checked_modules\":{},\"checked_fun_groups\":{},\"checked_decls\":{}}}",
            self.std_imports_us,
            self.type_and_data_kinds_us,
            self.effect_and_class_collect_us,
            self.defaults_collect_us,
            self.instances_resolve_us,
            self.top_sigs_collect_us,
            self.instance_methods_check_us,
            self.fun_groups_infer_us,
            self.main_and_allowed_effects_us,
            self.pattern_exhaustiveness_us,
            self.total_us,
            self.checked_modules,
            self.checked_fun_groups,
            self.checked_decls
        );
    }
}

impl ProfileOutput for TypeCheckProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Frontend build phase timings in microseconds (`ADR 0039`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrontendBuildTimingUs {
    pub read_and_validate_us: u64,
    pub parse_us: u64,
    pub module_resolve_us: u64,
    pub typecheck_us: u64,
    pub typecheck: TypeCheckProfile,
    pub mcore_lower_and_opt_us: u64,
    pub mcore_ir_encode_us: u64,
    pub backend_total_us: u64,
    pub total_us: u64,
}

/// Frontend IR size and optimization summary (`ADR 0039`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrontendIrSummary {
    pub modules_count: usize,
    pub decls_count: usize,
    pub mcore_funcs: usize,
    pub mcore_ctors: usize,
    pub mcor_bytes: usize,
    pub optimization_stats: OptimizationStats,
}

/// Complete compile pipeline profile integrating frontend and `mimoid` backend (`ADR 0039`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompilePipelineProfile {
    pub frontend_timings_us: FrontendBuildTimingUs,
    pub frontend_ir: FrontendIrSummary,
    pub mimoid: Option<mimoid::CompileProfile>,
}

impl CompilePipelineProfile {
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let t = &self.frontend_timings_us;
        let denom = t.total_us.max(1);
        let _ = writeln!(out, "=== Compile Pipeline Profile ===");
        let _ = writeln!(out, "Frontend Timings (total {} us):", t.total_us);
        for (name, us) in [
            ("read_and_validate", t.read_and_validate_us),
            ("parse", t.parse_us),
            ("module_resolve", t.module_resolve_us),
            ("typecheck", t.typecheck_us),
            ("mcore_lower_and_opt", t.mcore_lower_and_opt_us),
            ("mcore_ir_encode", t.mcore_ir_encode_us),
            ("backend_total", t.backend_total_us),
        ] {
            let _ = writeln!(out, "  {name:<24} {us:>10} us ({:>5.1}%)", pct(us, denom));
        }
        if t.typecheck.checked_modules > 0 {
            out.push_str(&t.typecheck.format_report());
        }
        let ir = &self.frontend_ir;
        let opt = &ir.optimization_stats;
        let _ = writeln!(
            out,
            "Frontend IR: modules={}, decls={}, mcore_funcs={}, mcore_ctors={}, mcor_bytes={} B",
            ir.modules_count, ir.decls_count, ir.mcore_funcs, ir.mcore_ctors, ir.mcor_bytes
        );
        let _ = writeln!(
            out,
            "  opt_stats: passes={}, dead_lets={}, promoted_thunks={}, folded={}, tail_calls={}",
            opt.passes_run,
            opt.eliminated_dead_lets,
            opt.promoted_thunks,
            opt.folded_constants,
            opt.tail_calls_marked
        );
        if let Some(m) = &self.mimoid {
            out.push_str(&m.format_report());
        }
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(1024);
        let t = &self.frontend_timings_us;
        let _ = write!(
            out,
            "{{\"frontend_timings_us\":{{\"read_and_validate_us\":{},\"parse_us\":{},\"module_resolve_us\":{},\"typecheck_us\":{},\"typecheck\":",
            t.read_and_validate_us, t.parse_us, t.module_resolve_us, t.typecheck_us
        );
        t.typecheck.push_json(&mut out);
        let _ = write!(
            out,
            ",\"mcore_lower_and_opt_us\":{},\"mcore_ir_encode_us\":{},\"backend_total_us\":{},\"total_us\":{}}},",
            t.mcore_lower_and_opt_us, t.mcore_ir_encode_us, t.backend_total_us, t.total_us
        );
        let ir = &self.frontend_ir;
        let opt = &ir.optimization_stats;
        let _ = write!(
            out,
            "\"frontend_ir\":{{\"modules_count\":{},\"decls_count\":{},\"mcore_funcs\":{},\"mcore_ctors\":{},\"mcor_bytes\":{},\"optimization_stats\":{{\"passes_run\":{},\"eliminated_dead_lets\":{},\"promoted_thunks\":{},\"folded_constants\":{},\"tail_calls_marked\":{}}}}},\"mimoid\":",
            ir.modules_count,
            ir.decls_count,
            ir.mcore_funcs,
            ir.mcore_ctors,
            ir.mcor_bytes,
            opt.passes_run,
            opt.eliminated_dead_lets,
            opt.promoted_thunks,
            opt.folded_constants,
            opt.tail_calls_marked
        );
        match &self.mimoid {
            None => out.push_str("null"),
            Some(m) => out.push_str(&m.to_json_string()),
        }
        out.push('}');
        out
    }
}

impl ProfileOutput for CompilePipelineProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Per-method call count and latency metrics in [`LspProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MethodProfileEntry {
    pub count: u64,
    pub total_us: u64,
    pub max_us: u64,
}

/// Cumulative LSP session profile (`ADR 0039`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LspProfile {
    pub total_requests: u64,
    pub methods: BTreeMap<String, MethodProfileEntry>,
    pub utf16_index_us: u64,
    pub scan_tokens_us: u64,
    pub recover_prefix_us: u64,
    pub workspace_analysis_us: u64,
    pub typecheck: TypeCheckProfile,
    pub scope_resolve_us: u64,
    pub diagnostics_format_us: u64,
    pub semantic_tokens_us: u64,
    pub hover_us: u64,
    pub completion_us: u64,
    pub json_serialize_us: u64,
}

impl LspProfile {
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "=== LSP Profile (requests={}) ===",
            self.total_requests
        );
        let _ = writeln!(out, "Methods:");
        for (method, entry) in &self.methods {
            let avg = entry.total_us / entry.count.max(1);
            let _ = writeln!(
                out,
                "  {method:<32} count={:>4} total={:>8} us avg={:>7} us max={:>8} us",
                entry.count, entry.total_us, avg, entry.max_us
            );
        }
        let _ = writeln!(out, "Phases:");
        for (name, us) in [
            ("utf16_index", self.utf16_index_us),
            ("scan_tokens", self.scan_tokens_us),
            ("recover_prefix", self.recover_prefix_us),
            ("workspace_analysis", self.workspace_analysis_us),
            ("scope_resolve", self.scope_resolve_us),
            ("diagnostics_format", self.diagnostics_format_us),
            ("semantic_tokens", self.semantic_tokens_us),
            ("hover", self.hover_us),
            ("completion", self.completion_us),
            ("json_serialize", self.json_serialize_us),
        ] {
            let _ = writeln!(out, "  {name:<22} {us:>10} us");
        }
        out.push_str(&self.typecheck.format_report());
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(512);
        let _ = write!(
            out,
            "{{\"total_requests\":{},\"methods\":{{",
            self.total_requests
        );
        for (idx, (k, v)) in self.methods.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(&mut out, k);
            let _ = write!(
                out,
                ":{{\"count\":{},\"total_us\":{},\"max_us\":{}}}",
                v.count, v.total_us, v.max_us
            );
        }
        let _ = write!(
            out,
            "}},\"utf16_index_us\":{},\"scan_tokens_us\":{},\"recover_prefix_us\":{},\"workspace_analysis_us\":{},\"typecheck\":",
            self.utf16_index_us,
            self.scan_tokens_us,
            self.recover_prefix_us,
            self.workspace_analysis_us
        );
        self.typecheck.push_json(&mut out);
        let _ = write!(
            out,
            ",\"scope_resolve_us\":{},\"diagnostics_format_us\":{},\"semantic_tokens_us\":{},\"hover_us\":{},\"completion_us\":{},\"json_serialize_us\":{}}}",
            self.scope_resolve_us,
            self.diagnostics_format_us,
            self.semantic_tokens_us,
            self.hover_us,
            self.completion_us,
            self.json_serialize_us
        );
        out
    }
}

impl ProfileOutput for LspProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Static lint phase profile (`ADR 0039`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LintProfile {
    pub files_count: usize,
    pub project_roots_count: usize,
    pub diagnostics_count: usize,
    pub discovery_us: u64,
    pub parse_us: u64,
    pub typecheck: TypeCheckProfile,
    pub scope_resolve_us: u64,
    pub scope_lint_us: u64,
    pub format_diagnostics_us: u64,
    pub total_us: u64,
}

impl LintProfile {
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let denom = self.total_us.max(1);
        let _ = writeln!(
            out,
            "=== Lint Profile (files={}, projects={}, diagnostics={}, total={} us) ===",
            self.files_count, self.project_roots_count, self.diagnostics_count, self.total_us
        );
        for (name, us) in [
            ("discovery", self.discovery_us),
            ("parse", self.parse_us),
            ("typecheck_total", self.typecheck.total_us),
            ("scope_resolve", self.scope_resolve_us),
            ("scope_lint", self.scope_lint_us),
            ("format_diagnostics", self.format_diagnostics_us),
        ] {
            let _ = writeln!(out, "  {name:<22} {us:>10} us ({:>5.1}%)", pct(us, denom));
        }
        out.push_str(&self.typecheck.format_report());
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(512);
        let _ = write!(
            out,
            "{{\"files_count\":{},\"project_roots_count\":{},\"diagnostics_count\":{},\"discovery_us\":{},\"parse_us\":{},\"typecheck\":",
            self.files_count,
            self.project_roots_count,
            self.diagnostics_count,
            self.discovery_us,
            self.parse_us
        );
        self.typecheck.push_json(&mut out);
        let _ = write!(
            out,
            ",\"scope_resolve_us\":{},\"scope_lint_us\":{},\"format_diagnostics_us\":{},\"total_us\":{}}}",
            self.scope_resolve_us, self.scope_lint_us, self.format_diagnostics_us, self.total_us
        );
        out
    }
}

impl ProfileOutput for LintProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Formatter phase profile (`ADR 0039`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FmtProfile {
    pub files_count: usize,
    pub changed_count: usize,
    pub stdin_mode: bool,
    pub check_mode: bool,
    pub discovery_us: u64,
    pub read_us: u64,
    pub parse_us: u64,
    pub format_us: u64,
    pub verify_us: u64,
    pub write_us: u64,
    pub total_us: u64,
}

impl FmtProfile {
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let denom = self.total_us.max(1);
        let _ = writeln!(
            out,
            "=== Fmt Profile (files={}, changed={}, check={}, total={} us) ===",
            self.files_count, self.changed_count, self.check_mode, self.total_us
        );
        for (name, us) in [
            ("discovery", self.discovery_us),
            ("read", self.read_us),
            ("parse", self.parse_us),
            ("format", self.format_us),
            ("verify", self.verify_us),
            ("write", self.write_us),
        ] {
            let _ = writeln!(out, "  {name:<16} {us:>10} us ({:>5.1}%)", pct(us, denom));
        }
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        format!(
            "{{\"files_count\":{},\"changed_count\":{},\"stdin_mode\":{},\"check_mode\":{},\"discovery_us\":{},\"read_us\":{},\"parse_us\":{},\"format_us\":{},\"verify_us\":{},\"write_us\":{},\"total_us\":{}}}",
            self.files_count,
            self.changed_count,
            self.stdin_mode,
            self.check_mode,
            self.discovery_us,
            self.read_us,
            self.parse_us,
            self.format_us,
            self.verify_us,
            self.write_us,
            self.total_us
        )
    }
}

impl ProfileOutput for FmtProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Per-case duration summary inside [`TestRunProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestCaseProfileEntry {
    pub test_id: String,
    pub outcome: String,
    pub duration_us: u64,
}

/// Test runner phase and aggregated evaluation profile (`ADR 0039`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestRunProfile {
    pub files_count: usize,
    /// Modules parsed for the run, imported ones included (Emet ADR 0145).
    pub parsed_modules: usize,
    pub cases_count: usize,
    pub passed_count: usize,
    pub failed_count: usize,
    pub skipped_count: usize,
    pub list_only: bool,
    pub discovery_us: u64,
    pub parse_us: u64,
    pub typecheck: TypeCheckProfile,
    pub tree_build_us: u64,
    pub execution_us: u64,
    pub total_us: u64,
    pub case_timings: Vec<TestCaseProfileEntry>,
    pub eval: Option<EvalProfile>,
}

impl TestRunProfile {
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let denom = self.total_us.max(1);
        let _ = writeln!(
            out,
            "=== Test Run Profile (files={}, cases={}, passed={}, failed={}, skipped={}, list_only={}, total={} us) ===",
            self.files_count,
            self.cases_count,
            self.passed_count,
            self.failed_count,
            self.skipped_count,
            self.list_only,
            self.total_us
        );
        for (name, us) in [
            ("discovery", self.discovery_us),
            ("parse", self.parse_us),
            ("typecheck_total", self.typecheck.total_us),
            ("tree_build", self.tree_build_us),
            ("execution", self.execution_us),
        ] {
            let _ = writeln!(out, "  {name:<18} {us:>10} us ({:>5.1}%)", pct(us, denom));
        }
        if !self.case_timings.is_empty() {
            let _ = writeln!(out, "Cases:");
            for c in &self.case_timings {
                let _ = writeln!(
                    out,
                    "  {:<40} [{}] {:>8} us",
                    c.test_id, c.outcome, c.duration_us
                );
            }
        }
        if let Some(ev) = &self.eval {
            out.push_str(&ev.format_report());
        }
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(768);
        let _ = write!(
            out,
            "{{\"files_count\":{},\"parsed_modules\":{},\"cases_count\":{},\"passed_count\":{},\"failed_count\":{},\"skipped_count\":{},\"list_only\":{},\"discovery_us\":{},\"parse_us\":{},\"typecheck\":",
            self.files_count,
            self.parsed_modules,
            self.cases_count,
            self.passed_count,
            self.failed_count,
            self.skipped_count,
            self.list_only,
            self.discovery_us,
            self.parse_us
        );
        self.typecheck.push_json(&mut out);
        let _ = write!(
            out,
            ",\"tree_build_us\":{},\"execution_us\":{},\"total_us\":{},\"case_timings\":[",
            self.tree_build_us, self.execution_us, self.total_us
        );
        for (idx, c) in self.case_timings.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("{\"test_id\":");
            push_json_str(&mut out, &c.test_id);
            out.push_str(",\"outcome\":");
            push_json_str(&mut out, &c.outcome);
            let _ = write!(out, ",\"duration_us\":{}}}", c.duration_us);
        }
        out.push_str("],\"eval\":");
        match &self.eval {
            None => out.push_str("null"),
            Some(ev) => ev.push_json(&mut out),
        }
        out.push('}');
        out
    }
}

impl ProfileOutput for TestRunProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

/// Per-function call and timing metrics in [`EvalProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EvalFnProfile {
    pub calls: u64,
    pub tail_calls: u64,
    pub self_us: u64,
    pub total_us: u64,
}

/// Lazy thunk creation, forcing, and memoization metrics in [`EvalProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThunkProfile {
    pub created: u64,
    pub forced: u64,
    pub memo_hits: u64,
    pub force_us: u64,
}

/// Effect / host-function invocation metrics in [`EvalProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EffectProfileEntry {
    pub count: u64,
    pub total_us: u64,
}

/// Built-in function invocation metrics in [`EvalProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuiltinProfileEntry {
    pub count: u64,
    pub total_us: u64,
}

/// Runtime CEK evaluator profile (`ADR 0039`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvalProfile {
    pub total_eval_us: u64,
    pub functions: BTreeMap<String, EvalFnProfile>,
    pub thunks: ThunkProfile,
    pub effects: BTreeMap<String, EffectProfileEntry>,
    pub builtins: BTreeMap<String, BuiltinProfileEntry>,
}

impl EvalProfile {
    /// Merges another [`EvalProfile`] (e.g. from a REPL expression or test case) into `self`.
    pub fn merge_from(&mut self, other: &Self) {
        self.total_eval_us = self.total_eval_us.saturating_add(other.total_eval_us);
        for (name, fp) in &other.functions {
            let entry = self.functions.entry(name.clone()).or_default();
            entry.calls = entry.calls.saturating_add(fp.calls);
            entry.tail_calls = entry.tail_calls.saturating_add(fp.tail_calls);
            entry.self_us = entry.self_us.saturating_add(fp.self_us);
            entry.total_us = entry.total_us.saturating_add(fp.total_us);
        }
        self.thunks.created = self.thunks.created.saturating_add(other.thunks.created);
        self.thunks.forced = self.thunks.forced.saturating_add(other.thunks.forced);
        self.thunks.memo_hits = self.thunks.memo_hits.saturating_add(other.thunks.memo_hits);
        self.thunks.force_us = self.thunks.force_us.saturating_add(other.thunks.force_us);
        for (name, ep) in &other.effects {
            let entry = self.effects.entry(name.clone()).or_default();
            entry.count = entry.count.saturating_add(ep.count);
            entry.total_us = entry.total_us.saturating_add(ep.total_us);
        }
        for (name, bp) in &other.builtins {
            let entry = self.builtins.entry(name.clone()).or_default();
            entry.count = entry.count.saturating_add(bp.count);
            entry.total_us = entry.total_us.saturating_add(bp.total_us);
        }
    }

    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let denom = self.total_eval_us.max(1);
        let _ = writeln!(
            out,
            "=== Eval Profile (total={} us) ===",
            self.total_eval_us
        );
        if !self.functions.is_empty() {
            let _ = writeln!(out, "Functions:");
            let mut rows: Vec<(&str, &EvalFnProfile)> = self
                .functions
                .iter()
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            rows.sort_by(|a, b| {
                b.1.self_us
                    .cmp(&a.1.self_us)
                    .then_with(|| b.1.calls.cmp(&a.1.calls))
                    .then_with(|| a.0.cmp(b.0))
            });
            for (name, fp) in rows {
                let _ = writeln!(
                    out,
                    "  {name:<28} calls={:>7} tail={:>7} self={:>8} us ({:>5.1}%) total={:>8} us",
                    fp.calls,
                    fp.tail_calls,
                    fp.self_us,
                    pct(fp.self_us, denom),
                    fp.total_us
                );
            }
        }
        let th = &self.thunks;
        let _ = writeln!(
            out,
            "Thunks: created={}, forced={}, memo_hits={}, force_us={}",
            th.created, th.forced, th.memo_hits, th.force_us
        );
        if !self.effects.is_empty() {
            let _ = writeln!(out, "Effects & Host:");
            for (name, ep) in &self.effects {
                let _ = writeln!(
                    out,
                    "  {name:<28} count={:>7} total={:>8} us",
                    ep.count, ep.total_us
                );
            }
        }
        if !self.builtins.is_empty() {
            let _ = writeln!(out, "Builtins:");
            for (name, bp) in &self.builtins {
                let _ = writeln!(
                    out,
                    "  {name:<28} count={:>7} total={:>8} us",
                    bp.count, bp.total_us
                );
            }
        }
        out
    }

    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(512);
        self.push_json(&mut out);
        out
    }

    fn push_json(&self, out: &mut String) {
        let _ = write!(
            out,
            "{{\"total_eval_us\":{},\"functions\":{{",
            self.total_eval_us
        );
        for (idx, (k, v)) in self.functions.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(out, k);
            let _ = write!(
                out,
                ":{{\"calls\":{},\"tail_calls\":{},\"self_us\":{},\"total_us\":{}}}",
                v.calls, v.tail_calls, v.self_us, v.total_us
            );
        }
        let th = &self.thunks;
        let _ = write!(
            out,
            "}},\"thunks\":{{\"created\":{},\"forced\":{},\"memo_hits\":{},\"force_us\":{}}},\"effects\":{{",
            th.created, th.forced, th.memo_hits, th.force_us
        );
        for (idx, (k, v)) in self.effects.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(out, k);
            let _ = write!(
                out,
                ":{{\"count\":{},\"total_us\":{}}}",
                v.count, v.total_us
            );
        }
        out.push_str("},\"builtins\":{");
        for (idx, (k, v)) in self.builtins.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(out, k);
            let _ = write!(
                out,
                ":{{\"count\":{},\"total_us\":{}}}",
                v.count, v.total_us
            );
        }
        out.push_str("}}");
    }
}

impl ProfileOutput for EvalProfile {
    fn format_report(&self) -> String {
        self.format_report()
    }

    fn to_json_string(&self) -> String {
        self.to_json_string()
    }
}

fn pct(value: u64, denom: u64) -> f64 {
    (value as f64) * 100.0 / (denom.max(1) as f64)
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse_json;

    #[test]
    fn profile_timer_non_panic_and_zero_mode() {
        let timer = ProfileTimer::start();
        let _ = timer.elapsed_us();
        assert_eq!(ProfileMode::default(), ProfileMode::Off);
        assert!(!ProfileMode::Off.is_enabled());
        assert!(ProfileMode::Human.is_enabled());
        assert!(ProfileMode::Json.is_enabled());
    }

    #[test]
    fn all_profile_structs_emit_valid_single_line_json() {
        let mut tc = TypeCheckProfile {
            checked_modules: 1,
            checked_fun_groups: 2,
            checked_decls: 3,
            total_us: 10,
            ..TypeCheckProfile::default()
        };
        tc.merge_from(&TypeCheckProfile::default());
        assert!(parse_json(&tc.to_json_string()).is_ok());

        let cp = CompilePipelineProfile::default();
        assert_eq!(cp.to_json_string().lines().count(), 1);
        assert!(parse_json(&cp.to_json_string()).is_ok());

        let mut lsp = LspProfile::default();
        lsp.methods.insert(
            "textDocument/hover\"x\n".to_owned(),
            MethodProfileEntry {
                count: 1,
                total_us: 5,
                max_us: 5,
            },
        );
        let lsp_json = lsp.to_json_string();
        assert_eq!(lsp_json.lines().count(), 1);
        assert!(parse_json(&lsp_json).is_ok());

        assert!(parse_json(&LintProfile::default().to_json_string()).is_ok());
        assert!(parse_json(&FmtProfile::default().to_json_string()).is_ok());
        assert!(parse_json(&TestRunProfile::default().to_json_string()).is_ok());
        assert!(parse_json(&EvalProfile::default().to_json_string()).is_ok());
    }
}
