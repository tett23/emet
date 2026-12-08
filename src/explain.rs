//! Diagnostic code catalog and `emet explain` command implementation.
//!
//! Enforces a 1-to-1 correspondence between each registered `E[0-9]{5}` code
//! and a single well-defined root cause (ADR 0005 I3, I4).

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::sync::OnceLock;

use crate::diagnostic::DiagnosticCode;

/// Catalog entry explaining one diagnostic code and its unique root cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagnosticEntry {
    pub code: DiagnosticCode,
    pub title: &'static str,
    pub cause: &'static str,
    pub explanation: &'static str,
    pub example: &'static str,
}

/// Error returned when a diagnostic registry violates uniqueness or completeness rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    message: String,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RegistryError {}

/// Validated, deterministically ordered catalog of diagnostic explanations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticRegistry {
    entries: Vec<DiagnosticEntry>,
}

impl DiagnosticRegistry {
    /// Returns the built-in canonical diagnostic registry.
    #[must_use]
    pub fn builtin() -> &'static Self {
        static BUILTIN: OnceLock<DiagnosticRegistry> = OnceLock::new();
        BUILTIN.get_or_init(|| {
            Self::from_entries(BUILTIN_ENTRIES.to_vec())
                .expect("built-in diagnostic registry must be valid")
        })
    }

    /// Constructs a registry after verifying 1-to-1 code-to-cause uniqueness.
    pub fn from_entries(mut entries: Vec<DiagnosticEntry>) -> Result<Self, RegistryError> {
        let mut seen_codes = BTreeSet::new();
        let mut seen_causes = BTreeSet::new();

        for entry in &entries {
            if entry.title.trim().is_empty() {
                return Err(RegistryError {
                    message: format!("empty title for diagnostic code {}", entry.code),
                });
            }
            if entry.cause.trim().is_empty() {
                return Err(RegistryError {
                    message: format!("empty cause for diagnostic code {}", entry.code),
                });
            }
            if entry.explanation.trim().is_empty() {
                return Err(RegistryError {
                    message: format!("empty explanation for diagnostic code {}", entry.code),
                });
            }
            if !seen_codes.insert(entry.code) {
                return Err(RegistryError {
                    message: format!("duplicate diagnostic code {}", entry.code),
                });
            }
            if !seen_causes.insert(entry.cause) {
                return Err(RegistryError {
                    message: format!(
                        "duplicate diagnostic cause '{}' for code {}",
                        entry.cause, entry.code
                    ),
                });
            }
        }

        entries.sort_by_key(|e| e.code);
        Ok(Self { entries })
    }

    /// Returns all entries sorted deterministically by diagnostic code.
    #[must_use]
    pub fn entries(&self) -> &[DiagnosticEntry] {
        &self.entries
    }

    /// Looks up an entry by canonical `DiagnosticCode`.
    #[must_use]
    pub fn get(&self, code: DiagnosticCode) -> Option<&DiagnosticEntry> {
        self.entries
            .binary_search_by_key(&code, |e| e.code)
            .ok()
            .map(|idx| &self.entries[idx])
    }

    /// Formats all registered codes and titles one per line.
    #[must_use]
    pub fn render_list(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            let _ = writeln!(out, "{}: {}", entry.code, entry.title);
        }
        out
    }

    /// Formats a single entry section without a trailing newline.
    #[must_use]
    pub fn render_entry(entry: &DiagnosticEntry) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}: {}", entry.code, entry.title);
        let _ = writeln!(out);
        let _ = writeln!(out, "Cause: {}", entry.cause);
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", entry.explanation);
        if !entry.example.trim().is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "Example:");
            out.push_str(entry.example);
        }
        out
    }
}

/// Captured stdout, stderr, and exit code produced by `emet explain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainOutcome {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Evaluates `emet explain [<CODE>...]` as a pure function.
#[must_use]
pub fn run_explain(registry: &DiagnosticRegistry, args: &[String]) -> ExplainOutcome {
    if args.is_empty() {
        return ExplainOutcome {
            stdout: registry.render_list(),
            stderr: String::new(),
            exit_code: 0,
        };
    }

    let mut seen_valid = BTreeSet::new();
    let mut seen_invalid = BTreeSet::new();
    let mut valid_sections = Vec::new();
    let mut invalid_lines = Vec::new();

    for raw in args {
        match DiagnosticCode::parse_normalized(raw) {
            Ok(code) => {
                if let Some(entry) = registry.get(code) {
                    if seen_valid.insert(code) {
                        valid_sections.push(DiagnosticRegistry::render_entry(entry));
                    }
                } else if seen_invalid.insert(code.as_str().to_owned()) {
                    invalid_lines.push(format!("unknown diagnostic code: {code}\n"));
                }
            }
            Err(_) => {
                if seen_invalid.insert(raw.clone()) {
                    invalid_lines.push(format!(
                        "invalid diagnostic code (expected E followed by 5 digits): {raw}\n"
                    ));
                }
            }
        }
    }

    let stdout = if valid_sections.is_empty() {
        String::new()
    } else {
        let mut joined = valid_sections.join("\n\n");
        joined.push('\n');
        joined
    };

    let (stderr, exit_code) = if invalid_lines.is_empty() {
        (String::new(), 0)
    } else {
        (invalid_lines.concat(), 2)
    };

    ExplainOutcome {
        stdout,
        stderr,
        exit_code,
    }
}

const BUILTIN_ENTRIES: &[DiagnosticEntry] = &[
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01001"),
        title: "Invalid source encoding or line ending",
        cause: "Source file contains a UTF-8 BOM, invalid UTF-8 bytes, or CR line endings",
        explanation: "Emet source files must be encoded as UTF-8 without a byte-order mark (BOM) and must use LF (`\\n`) line endings only.",
        example: "Convert the file to BOM-less UTF-8 with LF line endings.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01002"),
        title: "Unterminated string or character literal",
        cause: "String or character literal reaches newline or EOF without a closing delimiter",
        explanation: "String (`\"...\"`) and character (`'...'`) literals cannot span raw newlines and must end with a matching closing quote.",
        example: "greeting = \"hello\\nworld\"",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01003"),
        title: "Invalid numeric literal format",
        cause: "Numeric literal violates Nat or Rat literal syntax",
        explanation: "Emet distinguishes exact `Nat` (`[0-9]+`) and `Rat` (`[0-9]+.[0-9]+` or lowercase `e` exponent) literals. Leading dots (`.5`), trailing dots (`1.`), and uppercase `E` exponents (`1E3`) are rejected.",
        example: "half :: Rat\nhalf = 0.5",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01004"),
        title: "Disallowed reserved keyword",
        cause: "Program uses a reserved non-Emet keyword such as if, then, else, for, while, let, or as",
        explanation: "Emet omits `if`/`then`/`else`, loops, and `let` expressions in favor of `case ... of`, pattern matching, guards, ternary `c ? t : f`, and `where` bindings. `in` is permitted only inside `assume p in e`.",
        example: "abs :: Int -> Int\nabs x = x < 0 ? -x : x",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01005"),
        title: "Missing top-level type signature",
        cause: "Top-level function or value definition has no explicit type signature",
        explanation: "Every top-level binding in Emet requires an explicit `name :: Type` signature before its equations.",
        example: "inc :: Int -> Int\ninc x = x + 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02101"),
        title: "Type mismatch",
        cause: "Inferred expression type does not unify with the expected type",
        explanation: "The type checker found an expression whose inferred type is incompatible with the type required by its annotation, operator, or call site.",
        example: "sum :: Int\nsum = 1 + 2",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02102"),
        title: "Unbound identifier",
        cause: "Referenced value, type, or constructor name is not in scope",
        explanation: "An identifier was referenced without a matching local parameter, `where` binding, top-level declaration, or imported symbol in scope.",
        example: "double :: Int -> Int\ndouble x = x + x",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02103"),
        title: "Non-exhaustive pattern match",
        cause: "Pattern match or guard chain does not cover all reachable cases",
        explanation: "All constructors of the scrutinee type must be handled, and guard chains without a subsequent unconditional equation must terminate with `otherwise`.",
        example: "fromMaybe :: a -> Maybe a -> a\nfromMaybe d x = case x of\n  Nothing -> d\n  Just v -> v",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02109"),
        title: "Unused where binding",
        cause: "Zero-argument binding inside a where block is never referenced by any equation",
        explanation: "A binding declared in a function's `where` clause is never used in any of that function's equations. Remove it or prefix intentional documentation clearly.",
        example: "norm :: Int -> Int\nnorm x = x + offset\n  where\n    offset = 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03001"),
        title: "Cyclic module dependency",
        cause: "Module import graph contains a self-import or multi-module cycle",
        explanation: "Emet follows Rust-style acyclic module resolution and rejects any import cycle at compile time.",
        example: "Break the cycle by moving shared definitions into a common dependency module.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03002"),
        title: "Visibility violation",
        cause: "Symbol access exceeds its declared pub visibility scope",
        explanation: "Declarations without `pub` are private to their module and descendants. Widen visibility with `pub`, `pub(package)`, `pub(super)`, or `pub(in <path>)` when cross-module access is intended.",
        example: "pub helper :: Int -> Int\nhelper x = x + 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03003"),
        title: "Missing project manifest",
        cause: "No emet.toml manifest file was found in the current directory or any ancestor",
        explanation: "Emet resolves package roots by walking ancestor directories for `emet.toml`. Create an `emet.toml` at the package root with `[package]` metadata.",
        example: "[package]\nname = \"my_app\"\nversion = \"0.1.0\"",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03004"),
        title: "Invalid manifest syntax",
        cause: "Project manifest emet.toml contains malformed TOML syntax",
        explanation: "Ensure `emet.toml` uses valid TOML tables, keys, strings, booleans, integers, arrays, and `#` comments without unterminated literals or duplicate keys.",
        example: "[package]\nname = \"my_app\"\nversion = \"0.1.0\"",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03005"),
        title: "Invalid manifest schema",
        cause: "Project manifest emet.toml is missing required keys or contains invalid field values",
        explanation: "`emet.toml` requires `[package]` with valid `name` and `version` keys and rejects unknown sections, unknown keys, or mismatched value types.",
        example: "[package]\nname = \"my_app\"\nversion = \"0.1.0\"\nedition = \"2024\"",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03006"),
        title: "Unresolved module",
        cause: "Module import or path does not resolve to an existing module or declared dependency",
        explanation: "Check that the target module exists under the package source root (`<name>.emet` or `<name>/mod.emet`), is a valid `std::` module, or is declared under `[dependencies]` in `emet.toml`.",
        example: "import package::utils\nimport std::List",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03007"),
        title: "Invalid visibility scope",
        cause: "Visibility modifier pub(...) has invalid syntax or references a non-ancestor module",
        explanation: "Emet supports `pub`, `pub(package)`, `pub(super)` (outside package root), and `pub(in <path>)` where `<path>` is an ancestor of the declaring module. `pub(crate)` is not used.",
        example: "pub(in package::parent) helper :: Int -> Int\nhelper x = x + 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03008"),
        title: "Private type in public interface",
        cause: "A public declaration exposes a type whose visibility is narrower than the declaration",
        explanation: "Widen the referenced type's visibility or narrow the enclosing declaration's visibility so public APIs do not leak private types.",
        example: "pub data Token = Token String\npub parse :: String -> Token",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04001"),
        title: "Unhandled algebraic effect",
        cause: "Algebraic effect remains unhandled at a closed effect boundary or entry point",
        explanation: "An expression performs an effect that is neither declared in the enclosing signature's effect row nor caught by a `handle ... with` block.",
        example: "Handle the effect locally with `handle expr with { ... }` or declare it in the function's effect row `<E>`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E07100"),
        title: "Unreachable pattern branch",
        cause: "A case branch or equation can never match because earlier branches subsume it or GADT constraints conflict",
        explanation: "Remove the redundant branch or reorder patterns from most specific to most general.",
        example: "Order specific constructor patterns before wildcard `_` patterns.",
    },
];
