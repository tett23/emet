//! Binary-safe golden file comparison with `--accept`, `--no-create`,
//! `--size-cutoff`, and `--delete-output` (`never`, `onpass`, `always`) (ADR 0008).

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Policy controlling deletion of generated actual output files after comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeleteOutput {
    #[default]
    Never,
    OnPass,
    Always,
}

impl DeleteOutput {
    /// Parses `--delete-output` CLI argument (`never`, `onpass`, `always`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "never" => Ok(Self::Never),
            "onpass" => Ok(Self::OnPass),
            "always" => Ok(Self::Always),
            other => Err(format!(
                "invalid `--delete-output` value `{other}` (expected `never`, `onpass`, or `always`)"
            )),
        }
    }
}

/// Options governing golden file comparison and updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenOptions {
    pub accept: bool,
    pub no_create: bool,
    pub size_cutoff: usize,
    pub delete_output: DeleteOutput,
}

impl Default for GoldenOptions {
    fn default() -> Self {
        Self {
            accept: false,
            no_create: false,
            size_cutoff: 8192,
            delete_output: DeleteOutput::Never,
        }
    }
}

/// Performs binary-safe golden comparison between `actual_bytes` and `golden_path`.
///
/// If `output_path` is provided, writes `actual_bytes` to `output_path` and applies
/// [`DeleteOutput`] cleanup policy after comparison.
pub fn check_golden_bytes(
    test_name: &str,
    golden_path: &Path,
    output_path: Option<&Path>,
    actual_bytes: &[u8],
    opts: &GoldenOptions,
) -> Result<(), String> {
    if let Some(out) = output_path {
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(out, actual_bytes)
            .map_err(|e| format!("failed to write golden output `{}`: {e}", out.display()))?;
    }

    let result = compare_or_update(test_name, golden_path, actual_bytes, opts);

    if let Some(out) = output_path {
        let should_delete = match opts.delete_output {
            DeleteOutput::Never => false,
            DeleteOutput::OnPass => result.is_ok(),
            DeleteOutput::Always => true,
        };
        if should_delete {
            let _ = fs::remove_file(out);
        }
    }

    result
}

fn compare_or_update(
    test_name: &str,
    golden_path: &Path,
    actual_bytes: &[u8],
    opts: &GoldenOptions,
) -> Result<(), String> {
    match fs::read(golden_path) {
        Ok(expected_bytes) => {
            if expected_bytes == actual_bytes {
                return Ok(());
            }
            if opts.accept {
                write_golden_file(golden_path, actual_bytes)?;
                return Ok(());
            }
            Err(format_golden_diff(
                test_name,
                golden_path,
                &expected_bytes,
                actual_bytes,
                opts.size_cutoff,
            ))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if opts.no_create && !opts.accept {
                return Err(format!(
                    "[E08003] golden file `{}` does not exist for `{test_name}` (rejected by `--no-create`)",
                    golden_path.display()
                ));
            }
            write_golden_file(golden_path, actual_bytes)?;
            Ok(())
        }
        Err(err) => Err(format!(
            "[E08003] failed to read golden file `{}` for `{test_name}`: {err}",
            golden_path.display()
        )),
    }
}

fn write_golden_file(golden_path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = golden_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create golden directory `{}`: {e}",
                parent.display()
            )
        })?;
    }
    fs::write(golden_path, bytes).map_err(|e| {
        format!(
            "failed to write golden file `{}`: {e}",
            golden_path.display()
        )
    })
}

fn format_golden_diff(
    test_name: &str,
    golden_path: &Path,
    expected: &[u8],
    actual: &[u8],
    size_cutoff: usize,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "[E08003] golden mismatch for `{test_name}` ({})",
        golden_path.display()
    );
    let _ = writeln!(
        out,
        "  expected {} byte(s), actual {} byte(s)",
        expected.len(),
        actual.len()
    );

    if expected.len() > size_cutoff || actual.len() > size_cutoff {
        let first_diff = expected
            .iter()
            .zip(actual.iter())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| expected.len().min(actual.len()));
        let _ = writeln!(
            out,
            "  output exceeds `--size-cutoff` ({size_cutoff} bytes); first differing byte at offset {first_diff}"
        );
        return out;
    }

    match (std::str::from_utf8(expected), std::str::from_utf8(actual)) {
        (Ok(exp_str), Ok(act_str)) => {
            let exp_lines: Vec<&str> = exp_str.split('\n').collect();
            let act_lines: Vec<&str> = act_str.split('\n').collect();
            let max_lines = exp_lines.len().max(act_lines.len());
            for i in 0..max_lines {
                match (exp_lines.get(i), act_lines.get(i)) {
                    (Some(e), Some(a)) if e == a => {
                        let _ = writeln!(out, "   | {}", escape_crlf(e));
                    }
                    (Some(e), Some(a)) => {
                        let _ = writeln!(out, "  - {}", escape_crlf(e));
                        let _ = writeln!(out, "  + {}", escape_crlf(a));
                    }
                    (Some(e), None) => {
                        let _ = writeln!(out, "  - {}", escape_crlf(e));
                    }
                    (None, Some(a)) => {
                        let _ = writeln!(out, "  + {}", escape_crlf(a));
                    }
                    (None, None) => {}
                }
            }
        }
        _ => {
            let first_diff = expected
                .iter()
                .zip(actual.iter())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| expected.len().min(actual.len()));
            let _ = writeln!(
                out,
                "  binary payload differs starting at byte offset {first_diff}"
            );
        }
    }
    out
}

fn escape_crlf(line: &str) -> String {
    line.replace('\r', "\\r")
}
