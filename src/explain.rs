//! Diagnostic code catalog and `emet explain` command implementation.
//!
//! Enforces a 1-to-1 correspondence between each registered `E[0-9]{5}` code
//! and a single well-defined root cause (ADR 0005 I3, I4).

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::sync::OnceLock;

use crate::diagnostic::DiagnosticCode;

/// Two-digit diagnostic category prefixes allocated by ADR 0093.
pub const ALLOCATED_CATEGORY_PREFIXES: &[&str] = &["01", "02", "03", "04", "07", "08", "09"];

/// Returns `true` when `prefix` is an allocated two-digit diagnostic category prefix.
#[must_use]
pub fn is_allocated_category_prefix(prefix: &str) -> bool {
    ALLOCATED_CATEGORY_PREFIXES.contains(&prefix)
}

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
            let prefix = entry.code.as_str().get(1..3).unwrap_or("");
            if !is_allocated_category_prefix(prefix) {
                return Err(RegistryError {
                    message: format!(
                        "unallocated or reserved diagnostic code prefix '{}' for code {}",
                        prefix, entry.code
                    ),
                });
            }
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
        code: DiagnosticCode::from_static("E01006"),
        title: "Invalid escape sequence or scalar value",
        cause: "String or character literal contains an unsupported escape, surrogate code point, or non-single char",
        explanation: "Only `\\\"`, `\\'`, `\\\\`, `\\n`, `\\t`, and `\\u{HEX}` (valid Unicode scalar <= U+10FFFF, non-surrogate) escapes are allowed, and character literals must contain exactly one scalar value.",
        example: "ok :: Char\nok = '\\u{3042}'",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01007"),
        title: "Chained non-associative comparison operators",
        cause: "Two comparison operators are chained without parentheses",
        explanation: "Comparison operators (`==`, `/=`, `<`, `<=`, `>`, `>=`) are non-associative in Emet. Combine conditions explicitly with `&&`.",
        example: "inRange :: Int -> Bool\ninRange x = 1 < x && x < 3",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01008"),
        title: "Invalid where clause placement",
        cause: "A where clause appears on a non-last equation, is duplicated, or sits inside case or where",
        explanation: "A `where { ... }` block may appear only once at the end of a function's final equation.",
        example: "f :: Int -> Int\nf 0 = 0\nf n = n + k\n  where {\n    k = 1\n  }",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01009"),
        title: "Unexpected token or malformed syntax",
        cause: "Source input violates Emet token, delimiter, or declaration grammar",
        explanation: "Check identifier characters (ASCII letters, digits, `_`), balanced delimiters, and declaration syntax.",
        example: "id :: a -> a\nid x = x",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01010"),
        title: "Invalid ternary branch syntax",
        cause: "Ternary operator condition or true branch contains unparenthesized `?` or `:`",
        explanation: "To prevent ambiguity with list cons `:`, parenthesize `:` or nested `?` inside the true branch of `c ? t : f` and parenthesize `?` inside `c`.",
        example: "pick :: Bool -> List Int\npick c = c ? (1 : []) : [2]",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01011"),
        title: "Empty record definition or literal",
        cause: "Record constructor declaration or record literal has an empty `{}` field block",
        explanation: "Records in Emet must declare at least one field; use a plain constructor `data Empty = Empty` for zero-field constructors.",
        example: "data Point = Point { x :: Int, y :: Int }",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01012"),
        title: "Invalid peg-hs JSON payload",
        cause: "Input JSON fails RFC 8259 parsing, exceeds nesting depth, or violates peg-hs rc7 schema",
        explanation: "Provide valid RFC 8259 JSON (depth <= 256) with top-level `{ cst, ast, errors }` matching the peg-hs rc7 schema.",
        example: "peg-hs parse --format json Main.emet",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01013"),
        title: "Retired Golem-specific exclusion diagnostic",
        cause: "Retired diagnostic code formerly assigned to Golem-only modifiers and IR types",
        explanation: "Formerly issued for Golem `.gm` modifiers and typesetting IR types; retired in ADR 0031 because those identifiers are no longer reserved in Emet core. This code is never emitted.",
        example: "pub inline :: Int -> Int\ninline x = x",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01014"),
        title: "Invalid peg-hs CBOR payload or parser invocation",
        cause: "Input CBOR fails RFC 8949 subset validation, exceeds nesting depth, violates peg-hs rc8 schema, or libpeghs C ABI / peg-hs --format cbor fails",
        explanation: "Provide a valid RFC 8949 preferred-serialization CBOR item (major types 0, 1, 3, 4, 5, and simple values false/true/null, depth <= 256) with top-level `{ cst, ast, errors }` matching the peg-hs rc8 schema. For in-process parsing via `libpeghs` C ABI, pass `--libpeghs` or set `LIBPEGHS` / `PEGHS_LIB_DIR` (or install into standard library search paths) and supply valid grammar and UTF-8 input; for external CLI parsing, ensure `peg-hs` is reachable via `--peg-hs`, `PEG_HS`, or `PATH`.",
        example: "peg-hs parse --format cbor Main.emet",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E01015"),
        title: "Disallowed compiler pragma directive",
        cause: "Source file contains a compiler pragma directive such as {-# ... #-} or #pragma",
        explanation: "Emet forbids compiler pragma directives (`{-# ... #-}` and `#pragma`) and does not support toggling language extensions or compiler behavior per file or declaration. Remove the pragma, or use semantics-neutral declaration annotations (`@ident` or `@ident(...)`) to attach metadata for host environments.",
        example: "@inline\npub f :: Int -> Int\nf x = x",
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
        code: DiagnosticCode::from_static("E02104"),
        title: "Duplicate definition or symbol conflict",
        cause: "Type, constructor, signature, or local binding name is defined more than once in the same scope, or a variable is bound more than once in the patterns of an equation, a `case` branch, a lambda, or a `handle` clause",
        explanation: "Each type, constructor, top-level signature, and `where` binding must have a distinct name within its scope. Each variable in the patterns must have a distinct name too, while `_` can be repeated. The alternatives of an or-pattern bind the same variables. To require two equal values, compare two variables in a guard.",
        example: "one :: Int\none = 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02105"),
        title: "Equation arity mismatch or signature overflow",
        cause: "Function equations disagree on argument count or specify more patterns than the signature arrows",
        explanation: "Every equation for the same function must bind the exact same number of arguments, at most the arity of its type signature.",
        example: "add :: Int -> Int -> Int\nadd x y = x + y",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02106"),
        title: "Non-contiguous function equations",
        cause: "Equations defining the same function are separated by another declaration",
        explanation: "Group all equations for a function contiguously immediately following or adjacent to one another.",
        example: "f :: Int -> Int\nf 0 = 1\nf n = n",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02107"),
        title: "Guard chain missing trailing otherwise",
        cause: "Guarded equation neither ends with `otherwise` nor is followed by an unconditional equation",
        explanation: "Terminate every guarded equation with `| otherwise = ...` unless a later unconditional equation handles remaining inputs.",
        example: "abs :: Int -> Int\nabs x\n  | x < 0 = -x\n  | otherwise = x",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02108"),
        title: "Invalid record field construction or pattern",
        cause: "Record expression or pattern has missing, duplicate, or unknown field names",
        explanation: "Named record construction must specify every declared field exactly once, and record patterns may only reference declared fields.",
        example: "origin :: Point\norigin = Point { x = 0, y = 0 }",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02109"),
        title: "Unused where binding",
        cause: "Zero-argument binding inside a where block is never referenced by any equation",
        explanation: "A binding declared in a function's `where` clause is never used in any of that function's equations. Remove it or prefix intentional documentation clearly.",
        example: "norm :: Int -> Int\nnorm x = x + offset\n  where\n    offset = 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02110"),
        title: "Kind mismatch",
        cause: "Type constructor or type variable is applied or constrained at an incompatible kind",
        explanation: "Every type constructor and type class parameter has a static kind (`*`, `* -> *`, `Int -> * -> *`, etc.). Ensure arguments match the expected kind.",
        example: "instance Functor Maybe where {\n  fmap f Nothing = Nothing\n  fmap f (Just x) = Just (f x)\n}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02111"),
        title: "Refinement or index constraint unsatisfied",
        cause: "Value or type-level index violates a refinement predicate or linear integer arithmetic constraint",
        explanation: "The static solver could not prove that the expression or index satisfies the required refinement predicate `{v :: T | P(v)}` or GADT index equality.",
        example: "requirePos :: {n :: Int | n > 0} -> Int\nrequirePos n = n\n\nok :: Int\nok = requirePos 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02112"),
        title: "Duplicate or overlapping type class instance",
        cause: "Two instance declarations for the same type class have overlapping head types",
        explanation: "Type class instances must be globally coherent without duplicate or overlapping heads for the same class.",
        example: "Keep a single `instance` declaration per class and head type.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02113"),
        title: "Orphan type class instance",
        cause: "An instance declaration appears in a module that defines neither the type class nor the head type",
        explanation: "To preserve coherence across modules, define `instance C T` in the module that defines `C` or the module that defines `T`.",
        example: "Move the `instance` declaration into the module defining the class or the data type.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02114"),
        title: "Unsatisfied type class constraint or incomplete instance",
        cause: "Required type class instance, superclass instance, or instance method implementation is missing",
        explanation: "Every constrained call must have a matching instance in scope, and every `instance` must satisfy all superclass constraints and implement all methods without defaults. The operators `==` and `!=` need `Eq`, and `<`, `<=`, `>`, and `>=` need `Ord` (Emet ADR 0152).",
        example: "-- Add the instance with `deriving`, or write an `instance` declaration.\ndata Color = Red | Green deriving (Eq, Ord)\n\n-- Add the constraint to the signature of a function that compares a type variable.\nsame :: Eq a => a -> a -> Bool\nsame x y = x == y",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02115"),
        title: "Invalid deriving or default declaration",
        cause: "A deriving clause names an unsupported or unsatisfiable class, or a default declaration lists non-numeric types",
        explanation: "`deriving` supports `Eq`, `Ord`, `Show`, `Generic`, `Functor`, `Foldable`, `Traversable`, as well as `deriving (...) via ...` when the types are `Coercible`; `default (...)` accepts numeric types (`Nat`, `Int`, `Rat`).",
        example: "default (Rat)\ndata Color = Red | Green | Blue deriving (Eq, Ord, Show)",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02116"),
        title: "Type is not polymorphic enough",
        cause: "A value checked against a `forall` type fixes one of its type or row variables, or a `forall`-bound type escapes its scope",
        explanation: "Checking against `forall a. T` replaces `a` with a rigid type that equals no other type. The value must work for every `a`: it may not fix `a` to a concrete type or row, and `a` may not flow into a type outside the `forall` (Emet ADR 0076). A `forall` type is compared only with a `forall` type of the same binders, so `Int -> (forall a. a -> a)` is not `forall a. Int -> a -> a`.",
        example: "pair :: (forall a. a -> a) -> (Int, Bool)\npair f = (f 1, f True)\n\nmain :: (Int, Bool)\nmain = pair id    -- `pair inc` with `inc :: Int -> Int` is E02116",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02117"),
        title: "Cannot solve a type application under `forall`",
        cause: "An inference variable is applied to `forall`-bound types in a way that neither the pattern rule nor the first-order rule solves",
        explanation: "A type variable applied to distinct `forall`-bound types is solved as a type-level function, and other applications are split into a head and an argument. When neither rule works, the type checker cannot choose a solution (Emet ADR 0076).",
        example: "Give the higher-kinded type a signature, for example through a `where` binding with its own type, so that the application is known.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02118"),
        title: "Type operator in an instance head",
        cause: "The head of an `instance` has a type synonym without all its arguments",
        explanation: "Instances are selected by matching their heads as type constructors. A synonym without all its arguments is a type operator, not a constructor, so it cannot be an instance head (Emet ADR 0076).",
        example: "type Pair a = (a, a)\n\n-- `instance Functor Pair` is E02118; declare `data Pair a = Pair a a` instead.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02119"),
        title: "Class constraint inside a `forall` type",
        cause: "A `forall` type that is not the whole signature has a class constraint",
        explanation: "The runtime selects instances from the types fixed at the call site, so a constrained polymorphic argument, which would need its dictionary at run time, is not supported. Constraints belong to the head of the signature (Emet ADR 0076).",
        example: "-- `useShow :: (forall a. Show a => a -> String) -> Int` is E02119\nuseShow :: (Int -> String) -> Int\nuseShow f = 0",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02120"),
        title: "Recursive type synonym",
        cause: "A type synonym refers to itself, directly or through other synonyms",
        explanation: "Type synonyms expand where they are used, so a synonym that refers to itself would never finish expanding. Recursion goes through a `data` type instead (Emet ADR 0076).",
        example: "-- `type T a = T a` is E02120\ndata T a = T (Maybe (T a))",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02121"),
        title: "`forall` type as a type argument",
        cause: "A `forall` type is the argument of a type application or an element of a tuple type",
        explanation: "Type inference solves type variables only to types without `forall`, so `List (forall a. a -> a)` and `(Int, forall a. a -> a)` are not allowed. A `forall` type may be a whole signature, a parameter or result of a function, a constructor field, or the body of another `forall` (Emet ADR 0076).",
        example: "data Poly = Poly (forall a. a -> a)\n\nxs :: List Poly\nxs = [Poly id]",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02122"),
        title: "Effect where a value is made polymorphic",
        cause: "Evaluating an expression checked against a `forall` type, or a `where` binding without parameters whose signature has `forall`, has an effect",
        explanation: "Types are erased and a polymorphic value is evaluated once, so its effects would be shared by every instantiation. Evaluating such an expression must be pure (`<>`). A function or a partial application is pure to evaluate even when calling it has effects (Emet ADR 0076).",
        example: "pair :: (forall a. a -> a) -> (Int, Bool)\npair f = (f 1, f True)\n\nmain :: (Int, Bool)\nmain = pair (\\x -> x)",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02123"),
        title: "Row argument in an instance head",
        cause: "The head of an `instance` applies a type constructor to an effect row, such as `instance Functor (Task e)` where the first parameter of `Task` has kind `Row`",
        explanation: "An instance head is matched by the names of its type variables, which does not reorder the elements of a row, so a row argument cannot appear there. Write functions over the row-parameterized type instead of an instance (Emet ADR 0077).",
        example: "data Task e a = Task (Unit -> <|e> a)\n\ninstance Functor (Task e) where {\n  fmap f t = t\n}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02124"),
        title: "Higher-order QTT multiplicity violation",
        cause: "A higher-order lambda or annotated `where` binding violates a `%1 ->` linear or `%0 ->` erased parameter multiplicity",
        explanation: "Parameters with `%1 ->` must be consumed once along every control-flow branch without discarding via `_`, and `%0 ->` parameters cannot be matched or used at runtime (Emet ADR 0092).",
        example: "withLinear acq (\\r -> release r) (\\r -> (r, 1))",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02125"),
        title: "Linear variable captured by non-linear closure",
        cause: "A lambda or closure escaping to a non-linear context captures an outer `1`-multiplicity variable",
        explanation: "A `1`-multiplicity variable may not be captured in a closure passed to a `Many` parameter, returned as a value, or stored in a data structure, because it could be invoked zero or multiple times (Emet ADR 0092).",
        example: "Pass the linear variable directly to a `%1 ->` parameter instead of capturing it inside a non-linear closure.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02126"),
        title: "Non-productive binding cycle",
        cause: "A 0-arity binding certainly demands itself, directly or through other 0-arity bindings, before producing a value",
        explanation: "The binding can never produce a value; evaluating it always fails with E04102 or an earlier error. Delay the reference with `lazy` (for example `1 : lazy xs`) or put it inside a lambda (Emet ADR 0135).",
        example: "xs = 1 : xs",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02127"),
        title: "Refinement of a floating-point type",
        cause: "A refinement type is based on `Float` or `Double`",
        explanation: "The proofs of refinement types use linear integer arithmetic, which does not hold for numbers that are rounded or NaN. Refine `Int` or `Nat` (Emet ADR 0146).",
        example: "small :: {n :: Int | n < 10}\nsmall = 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E02128"),
        title: "Constant outside the range of a fixed-width integer",
        cause: "An expression whose value is known at compile time does not fit in its fixed-width integer type",
        explanation: "The expression would stop with `E04109` whenever it is evaluated, and a pattern would never match. Use a number in the range, a wider type, or a function that wraps, such as `Int.wrapToInt8` (Emet ADR 0144).",
        example: "small :: Int8\nsmall = 127",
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
        code: DiagnosticCode::from_static("E03009"),
        title: "Duplicate module import",
        cause: "The same module target is imported multiple times with the same regular or empty form in one file",
        explanation: "Import each module target at most once per file, or merge selected names into a single `::{...}` import.",
        example: "import package::helper::{a, b}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03010"),
        title: "Conflicting regular and empty import",
        cause: "The same module target is imported both as a regular import and as an empty `()` import in one file",
        explanation: "Do not mix regular imports (`import M`, `import M::{...}`, `import M::*`) with empty imports (`import M ()`) for the same target in one file.",
        example: "import package::helper ()",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03011"),
        title: "Ambiguous unqualified import collision",
        cause: "Two or more explicit unqualified imports (`::*` or `::{...}`) introduce the same identifier in the same namespace from different modules",
        explanation: "Explicit `import M::*` and `import M::{...}` statements must not introduce conflicting unqualified value or type names from different source modules. Use qualified `import M` or narrow `import M::{...}` selections instead.",
        example: "import package::a::{fa}\nimport package::b::{fb}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E03012"),
        title: "Local declaration shadows explicit import",
        cause: "A top-level declaration defines an identifier in the same namespace as an identifier introduced by an explicit `::*` or `::{...}` import",
        explanation: "Rename the local top-level declaration or replace the unqualified `::*` / `::{...}` import with a qualified `import M` so the imported identifier is not silently shadowed.",
        example: "import package::a\n\nf :: Int -> Int\nf x = a.f x + 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04001"),
        title: "Unhandled algebraic effect",
        cause: "Algebraic effect remains unhandled at a closed effect boundary or entry point",
        explanation: "An expression performs an effect that is neither declared in the enclosing signature's effect row nor caught by a `handle ... with` block.",
        example: "Handle the effect locally with `handle expr with { ... }` or declare it in the function's effect row `<E>`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04002"),
        title: "Unknown effect or operation",
        cause: "Effect row, perform expression, or handle clause references an undeclared effect or operation",
        explanation: "Every effect name in `<...>` and every operation in `perform` or `handle ... with` must refer to a declared `effect` or built-in host effect.",
        example: "effect State s {\n  get :: Unit -> s\n}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04003"),
        title: "Duplicate effect in effect row",
        cause: "An effect appears more than once in the same effect row annotation",
        explanation: "List each distinct effect at most once inside `<...>`.",
        example: "run :: Unit -> <File, Console> Unit",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04004"),
        title: "Effect on partial-application arrow",
        cause: "A non-empty effect row appears before the n-th arrow of an n-argument function",
        explanation: "Partial application does not evaluate the function body, so effect rows may appear only on or after the arrow corresponding to the function's equation arity (or after `::` for 0-argument definitions).",
        example: "f :: a -> b -> <File> c\nf x y = ...",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04005"),
        title: "Duplicate return clause in handle block",
        cause: "A handle ... with block contains more than one return clause",
        explanation: "A `handle expr with { ... }` block may contain at most one `return` clause.",
        example: "handle (perform get ()) with {\n  return x -> x\n  get () -> resume 0\n}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04006"),
        title: "Protected host effect spoofing",
        cause: "User code attempts to handle or redeclare a protected built-in host effect",
        explanation: "Built-in host effects (`File`, `Net`, `Console`, `Clock`, `Process`) are isolated by the runtime and cannot be intercepted by user `handle` blocks or redeclared.",
        example: "Declare `<File>` in the function signature instead of spoofing `File` with `handle`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04007"),
        title: "Invalid resume usage",
        cause: "The resume continuation keyword appears outside an effect handler operation clause",
        explanation: "`resume` is bound only inside operation clauses of a `handle ... with` block, not in `return` clauses or ordinary functions.",
        example: "handle (perform get ()) with {\n  return x -> x\n  get () -> resume 0\n}",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04008"),
        title: "Ambiguous effect operation",
        cause: "Unqualified operation name in perform or handle matches multiple effects in scope",
        explanation: "Qualify the operation with its effect name (`Effect.op`) when more than one effect in scope defines an operation with that name.",
        example: "perform State.get ()",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04009"),
        title: "Bare effect row variable without leading vertical bar",
        cause: "Lowercase effect row variable in <...> is written without a leading `|`",
        explanation: "Open effect rows require an explicit leading vertical bar (`<|e>` or `<E1 | e>`) to distinguish row polymorphism from HKT type application `f a`.",
        example: "mapEff :: (a -> <|e> b) -> List a -> <|e> List b",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04010"),
        title: "Effect disallowed by allowed_effects policy",
        cause: "A loaded module declaration or expression (including unreachable branches or effect-polymorphic calls) uses an effect outside `EvalConfig::allowed_effects` without a local `handle`",
        explanation: "When `EvalConfig::allowed_effects` is configured, every concrete effect in any reachable function signature or expression (unless caught by an enclosing `handle ... with`) must be listed in `allowed_effects` at load time.",
        example: "Handle user effects locally with `handle expr with { ... }` or allow the host effect in `EvalConfig::allowed_effects`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04100"),
        title: "Evaluation step limit exceeded",
        cause: "Evaluation exceeded the configured deterministic step budget",
        explanation: "Execution terminated because reduction steps exceeded the configured limit, preventing unbounded computation.",
        example: "Ensure recursive definitions reach a base case within the step limit.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04101"),
        title: "Non-tail call depth limit exceeded",
        cause: "Non-tail call stack depth exceeded the configured limit",
        explanation: "Rewrite deep non-tail recursion using an accumulator in tail position so mutual tail-call optimization runs in constant frame space.",
        example: "sumAcc :: Nat -> Nat -> Nat\nsumAcc n acc = n == 0 ? acc : sumAcc (n - 1) (acc + n)",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04102"),
        title: "Cyclic thunk evaluation",
        cause: "A zero-argument where binding or lazy expression directly or indirectly forced itself",
        explanation: "Evaluation of a call-by-need `where` binding or `lazy` thunk re-entered itself before producing a value.",
        example: "Break the cycle with a function parameter or base case.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04103"),
        title: "Numeric division or modulo by zero",
        cause: "Divisor or modulus evaluated to zero",
        explanation: "Exact division `/` and modulo `%` require a non-zero divisor.",
        example: "safeDiv :: Rat -> Rat -> Maybe Rat\nsafeDiv x y = y == 0 ? Nothing : Just (x / y)",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04104"),
        title: "Numeric magnitude limit exceeded",
        cause: "An integer, or the numerator or denominator of a rational, needs more than 2^32 bits",
        explanation: "A result or an intermediate value of `Nat`, `Int`, or `Rat` exceeded 2^32 bits. `readInt` and `read` report such a number too, instead of `Nothing`.",
        example: "powerMod :: Int -> Int -> Int -> Int\npowerMod b n m = n == 0 ? 1 : (b * powerMod b (n - 1) m) % m",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04105"),
        title: "Non-exhaustive runtime pattern match",
        cause: "Runtime value did not match any branch in a function or case expression",
        explanation: "No branch or guard matched the runtime value. Ensure static exhaustiveness checking is enabled.",
        example: "Add a fallback branch or `otherwise` guard.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04106"),
        title: "Runtime assume assertion failed",
        cause: "An `assume p in e` predicate evaluated to `False` in checked evaluation mode",
        explanation: "Under `AssumeMode::Check`, the runtime condition of `assume p in e` evaluated to `False`. Fix the invariant or caller precondition.",
        example: "safePos :: Int -> Int\nsafePos n = assume (n > 0) in n",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04107"),
        title: "Return value spread limit exceeded",
        cause: "Unfolded return value node and string spread exceeded the configured max_return_spread limit",
        explanation: "Evaluation halted because the returned value's unfolded node count and string byte length exceeded `EvalConfig::max_return_spread`, preventing exponential DAG expansion.",
        example: "Reduce the output size or slice the returned list before returning to the host.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04108"),
        title: "Rational decimal formatting limit exceeded",
        cause: "String.fromRat fractional output exceeded 1000 decimal places",
        explanation: "Evaluation halted because `String.fromRat` requires more than 1000 decimal places after the decimal point.",
        example: "Scale or round the rational value before formatting with `String.fromRat`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04109"),
        title: "Fixed-width integer overflow",
        cause: "The result of an operation on fixed-width integers, or an argument of a `Bits` function, does not fit in its type",
        explanation: "Emet stops instead of wrapping around. Calculate with `Int`, whose numbers have no fixed width, or name the wrapping with a function such as `Int.wrappingAdd8` or `Word.wrapToWord8` (Emet ADR 0144).",
        example: "import std::Int\n\ninc :: Int8 -> Int8\ninc x = Int.wrappingAdd8 x 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E04110"),
        title: "Not enough memory for a number",
        cause: "The memory for the result of a calculation on a large number could not be allocated",
        explanation: "Numbers can have up to 2^32 bits. The memory of a large result is requested before the calculation, and the evaluation stops when the system refuses it.",
        example: "Keep fewer large numbers at the same time, or reduce them with `%`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E07100"),
        title: "Unreachable pattern branch",
        cause: "An equation, a `case` branch, or a guard is never chosen, because the earlier branches receive every value or the type has no value for its pattern",
        explanation: "This is an error, and the program does not load. Remove the branch, or order the patterns from the most specific to the most general. A pattern with a constructor of another type is also such a branch. An equation or a branch of only variables and `_` is allowed on a type without values.",
        example: "Order specific constructor patterns before wildcard `_` patterns.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E07101"),
        title: "Unused import declaration",
        cause: "An imported module or symbol is never referenced in the module",
        explanation: "Remove the unused `import` declaration or reference one of its exported symbols. References in doctest inputs (`-- >>>`) count as uses.",
        example: "import std::List\nxs :: List Int\nxs = [1, 2, 3]",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E07102"),
        title: "Unused pattern or parameter variable",
        cause: "A bound function parameter or case pattern variable is never referenced in its scope",
        explanation: "Use the bound variable or replace or prefix it with `_` to mark it intentionally unused.",
        example: "constOne :: Int -> Int\nconstOne _ = 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E07103"),
        title: "Unused private top-level declaration",
        cause: "A private top-level function, data type, type alias, class, or effect is never referenced by any other declaration",
        explanation: "Remove the unused private declaration or expose it as part of the module API with `pub` or `pub(...)`. References in doctest inputs (`-- >>>`) count as uses.",
        example: "pub helper :: Int -> Int\nhelper x = x + 1",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08001"),
        title: "Test assertion or property falsified",
        cause: "A unit test, specification check, or property test failed or performed `Fail.fail`",
        explanation: "An assertion returned False, expected and actual values differed, or a property test found a counterexample.",
        example: "assertEqual \"sum\" 4 (2 + 2)",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08002"),
        title: "Cyclic test dependency graph",
        cause: "TestTree `After` dependencies form a cycle",
        explanation: "Break the cycle in `Test.after` dependencies so the test dependency graph is a directed acyclic graph (DAG).",
        example: "Ensure test A does not depend on test B while B depends on A.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08003"),
        title: "Golden file mismatch or missing baseline",
        cause: "Golden test output differed from the reference file or the baseline file was missing under `--no-create`",
        explanation: "Inspect the byte/line diff and either fix the output or run `emet test --accept` to update the golden baseline.",
        example: "emet test --accept",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08004"),
        title: "Doctest evaluation mismatch",
        cause: "An interactive `-- >>>` doctest block produced output differing from its expected comment or failed to evaluate",
        explanation: "Check the expression, expected output lines, and multi-line `:{` / `:}` block delimiters in the documentation comment.",
        example: "-- >>> 1 + 2\n-- 3",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08005"),
        title: "Corrupt or unsupported test-timings binary cache",
        cause: "The test-timings binary file has an invalid header, unsupported version, truncated payload, or checksum mismatch",
        explanation: "Remove `target/emet/test-timings.bin` or run `emet test --no-history` and let `emet test` regenerate the timing cache.",
        example: "rm -f target/emet/test-timings.bin && emet test",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08006"),
        title: "Invalid test filter pattern or runner argument",
        cause: "A test pattern `-p` or `emet test` CLI flag has invalid syntax or an out-of-range value",
        explanation: "Pass a valid non-empty pattern, positive thread count `-j <N>`, valid integer `--seed`, and valid `--format` (`human` or `json`).",
        example: "emet test -p math -j 4 --seed 42",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E08007"),
        title: "Haskell name evaluated by `emet test`",
        cause: "A test evaluates a function or constructor imported from Haskell, which the Emet evaluator cannot run",
        explanation: "Test the function through a program built with `emet build`, or move the code that does not need Haskell into a function of its own and test that. Tests of the same file that do not evaluate a Haskell name still run.",
        example: "import h::{inc}\n-- >>> inc 1\n-- 2",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09001"),
        title: "Numeric literal is too large",
        cause: "An integer literal, or the numerator or denominator of a rational literal, is not below 2^4194304",
        explanation: "A number in the source, in an annotation or in a type has at most 65536 64-bit words, about 1.26 million digits. The check comes before the value is made. `mcore-ir` has the same limit.",
        example: "limit :: Int\nlimit = 9223372036854775807",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09002"),
        title: "Rational number unsupported in compiled code",
        cause: "A native or wasm build reaches a Rat literal, an operation on Rat values, or `/`",
        explanation: "`mcore-ir v1` (`MCOR`) does not yet carry arbitrary-precision rationals (`Rat`) and rejects them explicitly instead of rounding. The evaluator calculates them.",
        example: "Use `Int` values or compile with the default WebAssembly/mSSA target.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09003"),
        title: "Unresolved record field access in mcore-ir lowering",
        cause: "Record field access cannot be mapped to a unique declared record constructor during mcore-ir lowering",
        explanation: "Record field projection in `mcore-ir` lowers to a constructor `Case` match, which requires a uniquely identifiable record type in scope.",
        example: "data Point = Point { x :: Int, y :: Int }",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09004"),
        title: "Invalid or unsupported mcore-ir binary header",
        cause: "Input bytes have a truncated header, non-MCOR magic (such as legacy JSON), unsupported schema version, or invalid flags",
        explanation: "`mcore-ir` streams must begin with the 8-byte header `MCOR`, little-endian `u16` version `1` (with flags `0`) or version `2` (with known flags `0x001F`). Legacy JSON payloads are rejected.",
        example: "emet build Main.emet --emit mcore-ir -o Main.mcore",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09005"),
        title: "Malformed or truncated mcore-ir binary payload",
        cause: "MCOR binary stream ended unexpectedly, had trailing unconsumed bytes, invalid UTF-8, or malformed varint/boolean encoding",
        explanation: "The `MCOR` decoder requires complete, valid UTF-8 strings, bounded ULEB128 varints (<= 10 bytes, no u64 overflow), valid boolean bytes (0 or 1), and zero trailing bytes.",
        example: "Regenerate the `.mcore` artifact using `emet build --emit mcore-ir`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09006"),
        title: "Invalid string index or IR tag in mcore-ir binary",
        cause: "MCOR binary references an out-of-bounds string table index or unknown enum/expression tag",
        explanation: "String indices in an `MCOR` payload must refer to an entry in its string table, and all type/operator/expression tags must be valid for the header `schema_version` (v1: 0..=22, v2: 0..=29).",
        example: "Verify the producer emits valid `mcore-ir v1/v2` (`FrontendExpr` tags 0..=22 for v1, 0..=29 for v2, `PrimOp` tags 0..=13 for v1, 0..=58 for v2).",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09007"),
        title: "mcore-ir expression nesting depth limit exceeded",
        cause: "Expression tree nesting depth in mcore-ir exceeds MCORE_MAX_EXPR_DEPTH (4096)",
        explanation: "To prevent unbounded recursion and stack exhaustion in consumers, `mcore-ir v1` caps expression tree nesting depth at `4096`.",
        example: "Split deeply nested expressions into top-level helper functions.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09008"),
        title: "Program or mcore-ir module that cannot be compiled",
        cause: "A function that calls itself at a larger type each time computes with values of this type, the type of the operands of a comparison or of an arithmetic operation is not known, a class instance cannot be chosen, or FrontendCoreModule fails structural validation (arity, field count, parameter count, or erased parameter index mismatch)",
        explanation: "A function with a class constraint is compiled once for each type that it is used at. `f :: Eq a => Int -> a -> Bool` with `f n x = n <= 0 ? x == x : f (n - 1) [x]` needs `Int`, `List Int`, `List (List Int)`, and so on without end, so it receives the comparison in a dictionary instead. No constraint gives `+` or a number pattern, so with `x + x` in the place of `x == x` only the evaluator runs it. An operation on `Int`, on a fixed-width integer, and on `Rat` has different code, so a comparison in the body of a function that is passed for an argument of the type `forall a. ...` cannot be compiled. Every `FrontendCtor` must have matching `arity`, `field_names`, and `field_types` lengths, and every `FrontendFunc` must have matching `params`/`param_types` lengths and valid `erased_params` indices.",
        example: "Pass the operation as a function argument, as in `f :: (a -> a -> a) -> Int -> a -> a`. Ensure constructor and function metadata vectors have consistent lengths.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09009"),
        title: "Incompatible target and emit combination",
        cause: "Requested `--emit` format is incompatible with the selected target triple (such as `--emit wasm` on native target or library emit on `wasm32-wasip2`)",
        explanation: "Use `--emit auto`, `exe`, `obj`, `staticlib`, `sharedlib`, or `mcore-ir` for native targets, and avoid `staticlib`/`sharedlib` on `wasm32-wasip2`.",
        example: "emet build Main.emet --target aarch64-apple-darwin --emit exe -o main",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09010"),
        title: "Invalid or missing entry_exports target",
        cause: "Compile option `entry_exports` is empty or names a symbol that is not a public function in the entry module",
        explanation: "When `entry_exports` is specified, it must contain at least one public function defined in the entry module so that a non-empty reachable closure can be extracted.",
        example: "entry_exports: [\"greet\"]",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09011"),
        title: "Host import forbidden in constrained compilation",
        cause: "Reachable closure calls a host module function or performs a host effect while `forbid_host_imports` is enabled",
        explanation: "Pure zero-import compilation forbids calls to host-registered functions and built-in or custom host effects (`File`, `Net`, `Console`, etc.) within the reachable closure.",
        example: "Remove host calls or host effect performs from functions reachable from `entry_exports`.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09012"),
        title: "Effect operation forbidden in constrained compilation",
        cause: "Reachable closure performs or handles an effect, or invokes an effectful operation while `forbid_effects` is enabled",
        explanation: "When `forbid_effects` is enabled, functions reachable from `entry_exports` must be pure and cannot contain `perform`, `handle`, `resume`, or impure mutable/host effect calls.",
        example: "Keep all functions in the reachable closure pure without algebraic or host effects.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09013"),
        title: "Recursion forbidden in constrained compilation",
        cause: "Reachable closure contains direct recursion, mutual recursion, or cyclic bindings while `forbid_recursion` is enabled",
        explanation: "When `forbid_recursion` is enabled, functions reachable from `entry_exports` cannot call themselves directly or mutually, nor form cyclic `where` bindings.",
        example: "Replace recursive definitions in the reachable closure with non-recursive helpers.",
    },
    DiagnosticEntry {
        code: DiagnosticCode::from_static("E09014"),
        title: "Lazy evaluation forbidden in constrained compilation",
        cause: "Reachable closure uses `lazy` expressions, lazy patterns/types, or thunk forcing while `forbid_lazy` is enabled",
        explanation: "When `forbid_lazy` is enabled, functions reachable from `entry_exports` cannot allocate or force lazy thunks via `lazy` expressions, lazy bindings, or lazy parameters.",
        example: "Evaluate expressions eagerly without `lazy` annotations or `lazy` thunks.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(code: &'static str, cause: &'static str) -> DiagnosticEntry {
        DiagnosticEntry {
            code: DiagnosticCode::from_static(code),
            title: "Test diagnostic",
            cause,
            explanation: "Test explanation.",
            example: "Test example.",
        }
    }

    #[test]
    fn adr0093_i1_builtin_and_from_entries_enforce_allocated_prefixes() {
        let allocated = ["01", "02", "03", "04", "07", "08", "09"];
        for prefix in allocated {
            assert!(
                is_allocated_category_prefix(prefix),
                "prefix `{prefix}` must be allocated"
            );
        }
        for unallocated in ["00", "05", "06", "10", "99", "", "1"] {
            assert!(
                !is_allocated_category_prefix(unallocated),
                "prefix `{unallocated}` must not be allocated"
            );
        }

        let registry = DiagnosticRegistry::builtin();
        assert!(
            registry.entries().len() >= 88,
            "builtin registry should contain at least 88 entries"
        );
        for entry in registry.entries() {
            let prefix = &entry.code.as_str()[1..3];
            assert!(
                allocated.contains(&prefix),
                "unexpected diagnostic prefix `{prefix}` for {}",
                entry.code
            );
        }

        for reserved_code in ["E00001", "E05001", "E06001", "E10001", "E99001"] {
            let err = DiagnosticRegistry::from_entries(vec![make_entry(
                reserved_code,
                "reserved prefix test cause",
            )])
            .expect_err("reserved or unallocated prefix must be rejected");
            assert!(
                !err.to_string().is_empty(),
                "error message for {reserved_code} must not be empty"
            );
        }

        let boundary = DiagnosticRegistry::from_entries(vec![
            make_entry("E09009", "boundary cause 09"),
            make_entry("E01001", "boundary cause 01"),
        ])
        .expect("boundary allocated prefixes 01 and 09 must succeed");
        let codes: Vec<&str> = boundary.entries().iter().map(|e| e.code.as_str()).collect();
        assert_eq!(codes, vec!["E01001", "E09009"]);

        assert!(
            DiagnosticRegistry::from_entries(vec![
                make_entry("E01001", "cause A"),
                make_entry("E01001", "cause B"),
            ])
            .is_err(),
            "duplicate code must be rejected"
        );
        assert!(
            DiagnosticRegistry::from_entries(vec![
                make_entry("E01001", "shared cause"),
                make_entry("E01002", "shared cause"),
            ])
            .is_err(),
            "duplicate cause must be rejected"
        );
    }

    #[test]
    fn adr0093_i2_builtin_entries_unique_and_sorted() {
        let mut codes = BTreeSet::new();
        let mut causes = BTreeSet::new();
        for entry in BUILTIN_ENTRIES {
            assert!(!entry.title.trim().is_empty());
            assert!(!entry.cause.trim().is_empty());
            assert!(!entry.explanation.trim().is_empty());
            assert!(
                codes.insert(entry.code),
                "duplicate code in BUILTIN_ENTRIES: {}",
                entry.code
            );
            assert!(
                causes.insert(entry.cause),
                "duplicate cause in BUILTIN_ENTRIES for {}",
                entry.code
            );
        }
        for pair in BUILTIN_ENTRIES.windows(2) {
            assert!(
                pair[0].code < pair[1].code,
                "BUILTIN_ENTRIES must be strictly sorted: {} >= {}",
                pair[0].code,
                pair[1].code
            );
        }
        assert_eq!(
            DiagnosticRegistry::builtin().entries(),
            BUILTIN_ENTRIES,
            "builtin registry must match BUILTIN_ENTRIES order and contents"
        );
    }
}
