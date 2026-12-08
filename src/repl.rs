//! Interactive and piped Read-Eval-Print Loop (`emet repl`, ADR 0006).
//!
//! Enforces deterministic step/depth limits, pure-effect default sandboxing
//! (`E04001` on unauthorized effects), terminal prompts (`emet> ` / `....> `
//! on stderr, `=> ` values on stdout), piped single-line output, and graceful
//! error recovery without terminating the session.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;

use crate::check::check_module;
use crate::diagnostic::{
    DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, format_diagnostics,
};
use crate::eval::{EvalConfig, eval_doctest_expr};
use crate::syntax::parse_module;

pub const REPL_HELP: &str = "\
Start an interactive Emet evaluation session

Usage:
  emet repl [OPTIONS]

Options:
      --import-root <DIR>  Root directory for module imports
  -h, --help               Print help information
";

/// Outcome of evaluating a complete REPL input block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplLineOutcome {
    Empty,
    Incomplete,
    Defined,
    Value(String),
    Error(DiagnosticBag),
}

/// Stateful REPL session maintaining accepted declarations and limits.
#[derive(Debug, Clone)]
pub struct ReplSession {
    pub decls_source: String,
    pub eval_config: EvalConfig,
    pub import_root: Option<PathBuf>,
}

impl Default for ReplSession {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ReplSession {
    /// Creates a new pure-effect REPL session with default deterministic limits.
    #[must_use]
    pub fn new(import_root: Option<PathBuf>) -> Self {
        Self {
            decls_source: String::new(),
            eval_config: EvalConfig::default(),
            import_root,
        }
    }

    /// Evaluates one input block (declaration or expression).
    pub fn eval_input(&mut self, input: &str) -> ReplLineOutcome {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return ReplLineOutcome::Empty;
        }
        if needs_continuation(trimmed) {
            return ReplLineOutcome::Incomplete;
        }

        if looks_like_declaration(trimmed) {
            let mut candidate = self.decls_source.clone();
            if !candidate.is_empty() && !candidate.ends_with('\n') {
                candidate.push('\n');
            }
            candidate.push_str(trimmed);
            candidate.push('\n');

            let mut bag = DiagnosticBag::new();
            if let Some(module) = parse_module("<repl>", &candidate, &mut bag) {
                check_module("<repl>", &candidate, &module, &mut bag);
            }
            if bag.has_errors(false) {
                return ReplLineOutcome::Error(bag);
            }
            self.decls_source = candidate;
            return ReplLineOutcome::Defined;
        }

        // Expression evaluation wrapped in a synthetic pure binding.
        let wrapper_name = "__emet_repl_expr__";
        let mut combined_src = self.decls_source.clone();
        if !combined_src.is_empty() && !combined_src.ends_with('\n') {
            combined_src.push('\n');
        }
        let decl_offset = combined_src.len();
        let expr_wrapper = format!("{wrapper_name} = (\n{trimmed}\n)\n");
        combined_src.push_str(&expr_wrapper);

        let mut bag = DiagnosticBag::new();
        let parsed = if let Some(m) = parse_module("<repl>", &combined_src, &mut bag) {
            Some(m)
        } else {
            // Fallback without outer parens for multi-line expressions like `case ... of`.
            let fallback_src = format!(
                "{}{} = {}\n",
                &combined_src[..decl_offset],
                wrapper_name,
                indent_continuation(trimmed)
            );
            let mut fallback_bag = DiagnosticBag::new();
            let m = parse_module("<repl>", &fallback_src, &mut fallback_bag);
            if m.is_some() {
                combined_src = fallback_src;
                bag = fallback_bag;
            }
            m
        };

        let Some(module) = parsed else {
            return ReplLineOutcome::Error(bag);
        };

        check_module("<repl>", &combined_src, &module, &mut bag);
        let filtered_bag = filter_wrapper_sig_error(&bag, wrapper_name);
        if filtered_bag.has_errors(false) {
            return ReplLineOutcome::Error(filtered_bag);
        }

        let mut base_bag = DiagnosticBag::new();
        let base_mod = if self.decls_source.trim().is_empty() {
            crate::syntax::Module::default()
        } else {
            parse_module("<repl>", &self.decls_source, &mut base_bag).unwrap_or_default()
        };

        match eval_doctest_expr(&base_mod, trimmed, &self.eval_config) {
            Ok(rendered) => ReplLineOutcome::Value(rendered),
            Err(err_bag) => ReplLineOutcome::Error(err_bag),
        }
    }
}

fn filter_wrapper_sig_error(bag: &DiagnosticBag, wrapper_name: &str) -> DiagnosticBag {
    let sig_code = DiagnosticCode::from_static("E01005");
    let mut out = DiagnosticBag::new();
    for d in bag.resolve() {
        if d.code() == sig_code && d.message().contains(wrapper_name) {
            continue;
        }
        out.push(d);
    }
    out
}

fn indent_continuation(src: &str) -> String {
    src.lines()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                line.to_owned()
            } else {
                format!("  {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn looks_like_declaration(trimmed: &str) -> bool {
    let first_word = trimmed.split_whitespace().next().unwrap_or("");
    if matches!(
        first_word,
        "data" | "type" | "class" | "instance" | "effect" | "import" | "default" | "pub"
    ) {
        return true;
    }
    // Check for `ident :: Type` or top-level `ident pat* = expr` (without `==`, `/=`, `<=`, `>=`).
    if let Some(first_line) = trimmed.lines().next()
        && !first_line.starts_with('(')
    {
        if first_line.contains("::") {
            return true;
        }
        // Scan for standalone `=` outside quotes/parens.
        let bytes = first_line.as_bytes();
        let mut i = 0usize;
        let mut depth = 0usize;
        let mut in_str = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_str = !in_str;
            } else if !in_str {
                match b {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    b'=' if depth == 0 => {
                        let prev = i.checked_sub(1).and_then(|p| bytes.get(p).copied());
                        let next = bytes.get(i + 1).copied();
                        if !matches!(prev, Some(b'=' | b'<' | b'>' | b'/'))
                            && !matches!(next, Some(b'=' | b'>'))
                        {
                            return first_word
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }
    false
}

fn needs_continuation(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut in_str = false;
    let mut in_char = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'\'' => in_char = true,
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }

    if paren > 0 || bracket > 0 || brace > 0 {
        return true;
    }

    let trimmed = src.trim_end();
    matches!(
        trimmed
            .rsplit(|c: char| c.is_whitespace())
            .next()
            .unwrap_or(""),
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "**"
            | "++"
            | "=="
            | "/="
            | "<"
            | "<="
            | ">"
            | ">="
            | "&&"
            | "||"
            | "="
            | "->"
            | "=>"
            | "::"
            | ","
            | "?"
            | "where"
            | "of"
            | "with"
    )
}

/// Entry point for `emet repl`.
pub fn run_repl_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let stdin = io::stdin();
    let is_tty = stdin.is_terminal() && io::stderr().is_terminal();
    run_repl_with_io(args, stdin.lock(), stdout, stderr, is_tty)
}

/// Testable REPL loop with explicit input stream and TTY flag.
pub fn run_repl_with_io<R: BufRead>(
    args: &[String],
    mut input: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    is_tty: bool,
) -> i32 {
    let mut import_root: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                let _ = stdout.write_all(REPL_HELP.as_bytes());
                let _ = stdout.flush();
                return 0;
            }
            "--import-root" => {
                let Some(val) = args.get(idx + 1) else {
                    let _ = writeln!(stderr, "error: `--import-root` requires a directory");
                    return 2;
                };
                let pb = PathBuf::from(val);
                if !pb.is_dir() {
                    let _ = writeln!(
                        stderr,
                        "error: import root `{}` is not a directory",
                        pb.display()
                    );
                    return 2;
                }
                import_root = Some(pb);
                idx += 2;
            }
            opt if opt.starts_with('-') => {
                let _ = writeln!(stderr, "error: unknown option `{opt}` for `repl`");
                return 2;
            }
            extra => {
                let _ = writeln!(stderr, "error: unexpected argument `{extra}` for `repl`");
                return 2;
            }
        }
    }

    let mut session = ReplSession::new(import_root);
    let mut buffer = String::new();
    let mut line = String::new();

    loop {
        if is_tty {
            let prompt = if buffer.is_empty() {
                "emet> "
            } else {
                "....> "
            };
            let _ = stderr.write_all(prompt.as_bytes());
            let _ = stderr.flush();
        }

        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => {
                if !buffer.trim().is_empty() {
                    emit_repl_outcome(session.eval_input(&buffer), &buffer, stdout, stderr, is_tty);
                }
                break;
            }
            Ok(_) => {
                if buffer.is_empty() && line.trim().is_empty() {
                    continue;
                }
                buffer.push_str(&line);
                if needs_continuation(&buffer) {
                    continue;
                }
                let submitted = std::mem::take(&mut buffer);
                emit_repl_outcome(
                    session.eval_input(&submitted),
                    &submitted,
                    stdout,
                    stderr,
                    is_tty,
                );
            }
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read input: {err}");
                return 1;
            }
        }
    }

    let _ = stdout.flush();
    let _ = stderr.flush();
    0
}

fn emit_repl_outcome(
    outcome: ReplLineOutcome,
    submitted: &str,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    is_tty: bool,
) {
    match outcome {
        ReplLineOutcome::Empty | ReplLineOutcome::Incomplete | ReplLineOutcome::Defined => {}
        ReplLineOutcome::Value(val) => {
            if is_tty {
                let _ = writeln!(stdout, "=> {val}");
            } else {
                let _ = writeln!(stdout, "{val}");
            }
            let _ = stdout.flush();
        }
        ReplLineOutcome::Error(bag) => {
            let sm = SourceMap::new().with("<repl>", submitted);
            let rendered = format_diagnostics(&bag, &sm, OutputFormat::Human, false);
            if !rendered.is_empty() {
                let _ = stderr.write_all(rendered.as_bytes());
            } else {
                for d in bag.resolve() {
                    let _ = writeln!(stderr, "error[{}]: {}", d.code(), d.message());
                }
            }
            let _ = stderr.flush();
        }
    }
}
