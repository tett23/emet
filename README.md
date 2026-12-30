# emet

[![Docs](https://github.com/tett23/emet/actions/workflows/docs.yml/badge.svg)](https://github.com/tett23/emet/actions/workflows/docs.yml)

`emet` is a Haskell-like functional programming language implemented in Rust.

[日本語の README](README.ja.md)

This English version is canonical.
README.ja.md is a Japanese translation of it.

## Status

This repository has adopted and implemented its foundational [language specification](docs/specifications.md) and ADRs (Architecture Decision Records under `docs/adr/`, all `accepted`).
Remaining milestones and open items are tracked in [docs/roadmap.md](docs/roadmap.md), and background surveys and proposals are saved in `docs/research/`:

- [Emet language specification extracted from tett23/golem](docs/research/golem-emet-specification.md) (in Japanese)
- [Emet extensions and compiler backend requirements extracted from tett23/mimoid](docs/research/mimoid-emet-extensions-and-backend.md) (in Japanese)
- [Language specification proposal for emet](docs/research/language-specification-proposal.md) (in Japanese)
- [CLI specification proposal for emet](docs/research/cli-specification-proposal.md) (in Japanese)
- [Standard library specification survey (Haskell-style API with Go-style libc-free and OpenSSL-free runtime)](docs/research/standard-library-specification.md) (in Japanese)
- [Standard testing library specification survey (integrating Haskell test libraries and timing-optimized parallel runner)](docs/research/testing-library-specification.md) (in Japanese)

- [Formal verification models and traceability boundaries](docs/research/formal-verification-models.md) (in Japanese)
- [Comparison survey of `tasty`, `falsify`, and dependent-type-aware PBT](docs/research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md) (in Japanese)

CST and AST decoding supports [tett23/peg-hs](https://github.com/tett23/peg-hs) rc7 JSON, rc8 CBOR, and rc10 in-process `libpeghs` C ABI (`--libpeghs`, `LIBPEGHS`, `PEGHS_LIB_DIR`, and optional `--features peghs` without adding crates.io dependencies), alongside a pure-Rust tree-walking evaluator and the progressive `mCore` / `mSSA` / WebAssembly compiler pipeline with differential testing.
When using the external `peg-hs` CLI, Emet decodes CBOR while reading standard output from the child process.

Emet parses `.emet` sources with peg-hs and the grammar in [grammar/Emet.hpeg](grammar/Emet.hpeg), which is embedded in the binary.
Every command, the embedding library, the C ABI, the formatter and the LSP parse this way, so running the tests and running Emet on sources need peg-hs.
Emet uses the first parser that is available in the process: a callback that the host registers through the C ABI (`emet_set_parser_callback`), libpeghs, and then the external `peg-hs parse --interpret` found through `PEG_HS` or `PATH`.
Static musl builds use the external CLI. `wasm32-wasip1` builds cannot start processes or load libpeghs, so they parse only through a host callback.
Without any of them, parsing reports `E01014`.
The details are in the [specification](docs/specifications.md) and [Emet ADR 0063](docs/adr/0063-parse-sources-with-peg-hs.md).

To build the peg-hs revision tested with Emet, run the setup script with a destination that does not exist yet.
The build needs Git, Cabal and the GHC version selected by the upstream project.
The Linux build also needs `patchelf`.

```sh
scripts/setup-peg-hs.sh "$HOME/.local/opt/emet-peg-hs-b4d5179"
```

The script builds the CLI and libpeghs from `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` and records the commit in `REVISION`.
Set `LIBPEGHS` to the shared library under `lib/shared/` (`libpeghs.so`, or `libpeghs.dylib` on macOS), or set `PEG_HS` to the installed `bin/peg-hs`.
Callers of `emet::peg_json` can also select either path in `PegHsConfig`.

Formal verification models are tracked in `formal/Termination.lean` (Lean 4 termination) and `formal/TestScheduler.tla` (TLA+ parallel test scheduling, with bounded configuration in `formal/TestScheduler.cfg`), pinned via `lean-toolchain`.

The [inductive contract prototype](docs/adr/0048-check-inductive-contracts.md) checks explicit proofs about mathematical models of pure functions over natural numbers.
Its Rust tests use an internal API, and the results describe the model only.

## Overview

Emet originated as a pure functional extension language inside [tett23/golem](https://github.com/tett23/golem).
This project aims to extract and evolve Emet as a standalone Haskell-like programming language implemented in Rust.

Key characteristics inherited from the initial Emet specification include:

- **Layout-independent syntax and declaration annotations**: separates declarations, `where` bindings, and `case` branches by newlines without indentation rules or semicolons, forbids compiler pragma directives (`{-# ... #-}` and `#pragma` are rejected with a single `E01015` diagnostic without cascading errors), and supports stackable semantics-neutral `@ident` / `@ident(...)` annotations before top-level declarations without reserving host-specific modifiers.
  Lambda expressions `\x y -> e` capture the variables visible where they are written, and their bodies extend as far right as possible; a lambda used as a function argument or an operand needs parentheses, as in `map (\x -> x + 1) xs`.
- **Static typing with Hindley-Milner inference, higher-kinded types, GADTs, and dependent refinements**: requires top-level type signatures while inferring local bindings, provides 34 standard type classes, supports higher-kinded polymorphism and GADTs, and incorporates dependent types, refinement types, and `assume` from the start.
  Types may also quantify inside with `forall`: rank-N types such as `(forall a. a -> a) -> (Int, Bool)`, with binders for types and effect rows, are checked bidirectionally from signatures without deep subsumption, and a type synonym without all its arguments is a type operator that can be passed to a higher-kinded parameter.
  Effect rows have the kind `Row`, so a type can take a row as a parameter, as in `data Task e a = Task (Unit -> <|e> a)`, and a parenthesized row is an argument of a type application, as in `Task (<Ask>) Int`.
  Type and class declarations generalize unsolved parameter kinds at their heads (prenex kind polymorphism) and accept lowercase kind variables such as `data Proxy (t :: k) = Proxy`, so `data Proxy t = Proxy` has kind `forall k. k -> *` and `Proxy Int` and `Proxy Maybe` share the same type constructor.
- **Embedded `.emet` standard library and fixed-width numbers**: embeds 70 standard library `.emet` modules in the binary (`stdlib/`) with `OnceLock` parse caching for disk-free `MemorySourceProvider` resolution, 124 unqualified `Prelude` functions (including `last`, `init`, `takeWhile`, `dropWhile`, `unzip`, `replicate`, `lines`, `unlines`, `words`, `unwords`, `apply`, `until`, `subtract`, `quotRem`, `divMod`, `realToFrac`, `enumFromTo`, `enumFromThenTo`, `scanl`/`scanr`, `splitAt`, `span`, `break`, `lookup`, `zip3`/`unzip3`, total `Maybe`-returning `minimum`/`maximum`, and `mapM`/`sequence`/`mapM_`/`sequence_`), `Int` and `Nat` integers of any size with the same values in the evaluator and in native and wasm programs, fixed-width `Int8`..`Int64` / `Word8`..`Word64` operations that stop on overflow, functions that wrap around by name (`Int.wrappingAdd8`, `Word.wrappingMul32`, `Int.wrapToInt64`, `Bits.wrappingShiftL`), `Ratio` operations, Golem-compatible `List` and `String` functions (`List.at`, `List.foldl`, `List.isEmpty`, `List.range`, `String.fromChar`, `String.fromInt`, `String.fromNat`, `String.fromRat`, `String.join`, `String.map`, `String.toNat`), and an unreserved core namespace that allows user and host types such as `Inline` and `Block`.
  `Float` and `Double` are binary32 and binary64 numbers with literals, `+`, `-`, `*`, `/`, comparisons, `show`, `read`, and the functions of `std::Float` and `std::Double`; every backend runs them, except that native and wasm programs reject the conversions from and to `Rat`.
  `Bytes.slice` shares the underlying byte buffer in the direct evaluator and the mSSA VM.
  Use the packed `ByteString` type for immutable byte sequences and `Text` for UTF-8 text indexed by Unicode scalar values.
  Convert a string literal with `Text.pack`, and use `Text.Encoding` to encode or decode UTF-8.
  `ByteString.fromBytes` and `ByteString.toBytes` share the byte buffer.
  `ByteString.Char8` accepts Latin-1 characters.
  Standard containers and arrays include persistent AVL-backed `Map`, `Set`, `IntMap`, `IntSet`, `Sequence`, `Tree`, `Graph`, total `Array` / `DenseArray` with `Ix`, effectful `ST` / `STArray` (with rank-N `runST` preventing region escape) and `Mut` / `MutArray`, and dependent/kind-polymorphic `Vec`, `Fin`, `Proxy`, and `EqType` ([ADR 0085](docs/adr/0085-containers-arrays-and-effectful-mutable-collections.md)).
  Additional Haskell `base`-compatible extensions provide standard algebraic effect handlers in `std::Effect` (`Reader`, `State`, `Writer`, `Except`), `std::Bool`, uninhabited `std::Void` (`absurd`, `vacuous`), `Ord.Down`, `Fin.SNat`, total `List` (`sortOn`, `partition`, `group`, `mapMaybe`, `unfoldr`), `NonEmpty`, `Vec`, `Char`, and `Read.readMaybe` utilities ([ADR 0091](docs/adr/0091-haskell-base-stdlib-parity-for-emet.md)).
  Module-qualified combinators including `Maybe.maybe`, `Either.either`, `Tuple.curry`/`uncurry`, `Functor.void`/`replace`, `Applicative.when`/`unless`, `Monad.filterM`/`foldM`/`replicateM`/`forM`, `Foldable.traverse_`/`for_`/`sequenceA_`, and `Function.bracket`/`bracketEither`/`bracketExcept`/`withLinear`/`withLinearEither` propagate open effect rows `<|e>` while keeping the 124 unqualified `Prelude` exports unchanged.
- **Rust-style project, visibility, and module resolution**: configures packages with `emet.toml`, follows Rust module and `pub` visibility rules, supports relative imports (`import "<path>"`) and validation-only empty imports (`import M ()`, `import "<path>" ()`) with duplicate/conflict checks (`E03009`, `E03010`) and explicit unqualified import collision checks (`E03011`, `E03012`), supports `closure_only` closure-based discovery, and rejects cyclic module dependencies at compile time.
- **Direct import of unextended Haskell 2010 modules and `peg-hs` core packages**: declares `lang = "haskell"` path dependencies in `emet.toml` to import polymorphic functions and ADTs without Emet-side type annotations via `mimoid-hs` (`StrictHaskell2010`), rejects GHC language extensions and C FFI at compile time without linking `hs_init` (GHC RTS), evaluates Haskell arguments and results as Haskell does ([ADR 0142](docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md)), and resolves 2-pass mutual recursion between Emet and Haskell ([ADR 0103](docs/adr/0103-import-haskell-modules-via-mimoid.md)).
  Haskell types are distinct from Emet types (`hs::Prelude::Int` is not `Int`), and `std::Haskell` converts between them ([ADR 0153](docs/adr/0153-keep-haskell-types-distinct.md)):

  ```emet
  import std::Haskell
  import h::{area}   -- area :: Int -> Int -> Int in Haskell

  pub rectArea :: Int -> Int -> Int
  rectArea w h = Haskell.toInt (area (Haskell.fromInt w) (Haskell.fromInt h))
  ```

  The [specification](docs/specifications.md) has the wrappers for strings and lists.
  Multiple `lang = "haskell"` dependencies resolve across a shared `CombinedHaskellProgram` module space while rejecting duplicate module names and excluded packages (`peg-clib`, `peg-hooks`, `peg-cli`) with `E03006`, allowing unmodified `peg-runtime`, `peg-grammar`, `peg-codegen`, and the pure `peg-lsp` subset (`Interpret`, `Json`, `JsonParser`, `Rpc`) to compile and run on both native and GHC-RTS-free `wasm32-wasip1` targets ([ADR 0118](docs/adr/0118-peg-hs-core-packages-e2e-integration.md), [ADR 0127](docs/adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md)).
  Standalone `wasm32-wasip1` programs use WASI for reachable Haskell standard I/O, arguments, environment variables, and delays when all reachable host effects have WASI implementations. Programs that reach file or other unsupported host effects keep their `golem_host` imports ([ADR 0175](docs/adr/0175-write-haskell-output-through-wasi.md)).
  With the iterative Wasm thunk-forcing loop, `Force(LetThunk)` simplification, saturated `Prelude.seq` lowering, and strict `Data.Text` / `Prelude.lengthFrom` loops, both `Peg.Codegen.generateFromSource` and `Peg.Codegen.Rust.generateRustFromSource` run on the default `8 MiB` native stack and the default `wasmtime` stack without raising stack limits ([ADR 0128](docs/adr/0128-mimoid-deep-thunk-force-stack-sync.md)).
- **Deterministic, single-pass diagnostics (`tett23/golem` principles)**: assigns one unique error code per distinct cause, guarantees deterministic diagnostic output regardless of worker count or environment, and collects all independent errors in a single run without cascading false positives ("no whack-a-mole debugging").
- **Strict evaluation by default with explicit `lazy`**: evaluates function arguments eagerly from left to right, memoizes zero-argument `where` bindings on demand, and uses the explicit `lazy` keyword whenever call-by-need laziness is desired (with cycle detection). A `lazy` thunk stays a thunk where it is put, such as the tail in `xs = 1 : lazy xs`, so productive streams can be written; strict evaluation stops at the outermost value; a `lazy` binding such as `lazy xs = 1 : xs` delays only the binding and cannot produce a value; and a top-level zero-argument binding with a plain value type is a CAF evaluated once per run ([ADR 0134](docs/adr/0134-keep-explicit-lazy-thunks.md)). A parameter declared `lazy`, by a pattern such as `k a (lazy b)` or by `lazy T` in a top-level signature, is not evaluated at a call that names the function, on every backend ([ADR 0137](docs/adr/0137-defer-lazy-parameters-in-mcore.md)). Type checking (`emet check`, `build`, `test`, and the LSP) rejects a zero-argument binding that certainly demands itself before it produces a value, such as `x = x + 1`, `xs = 1 : xs`, or `a = b; b = a`, with `E02126`, showing the cycle path and, when the cycle passes through a constructor field, a `lazy` hint; a cycle the check cannot prove, through a condition, a function body, or `lazy`, fails at run time with `E04102`, which names the binding on the tree evaluator; native executables and wasm32-wasip1 commands write the same diagnostic, with the binding's file and position, to standard error and exit with code `70` ([ADR 0135](docs/adr/0135-diagnose-non-productive-cycles.md)).
  In the direct evaluator, an unused local `where` definition does not retain its environment.
  A returned local function keeps the bindings it needs for later calls.
- **Koka-style algebraic effects**: a function's inferred effect row follows the functions it calls, so changing those calls does not require updating the caller's signature. LSP hover shows the inferred row. Active handlers compose across calls, with the closest handler taking precedence for the same effect type. Compilation rejects effects left unhandled at an entry point ([ADR 0181](docs/adr/0181-infer-and-check-propagated-effects.md)). Functions can also use explicit effect rows such as `<|e>` and `<E1 | e>`. Emet provides neither an `IO` monad nor `unsafePerformIO`.
- **Effect row elements with literal arguments**: an element may take one literal, a tuple of literals, or a dependent parameter as its argument (`<File "data/words.tsv">`, `<Http ("GET", "example.com", 443)>`, `(path :: String) -> <File path> String`). The bare element `File` satisfies both `File` and `File "s"`, while `File "s"` satisfies only `File "s"`; duplicate labels are `E04003`. `ExportInfo` and the C ABI list such elements as strings like `File "a"`.
- **Exhaustive pattern matching and guaranteed tail calls**: checks pattern exhaustiveness statically (including `absurd` `()` patterns, `OrPatterns`, and Agda-style `with` abstraction), tracks QTT multiplicities (`0`, `1`, `ω` with `0`-erasure, higher-order `%1 ->` checking, and linear closure capture validation, [ADR 0087](docs/adr/0087-qtt-multiplicities-and-dependent-pattern-extensions.md), [ADR 0092](docs/adr/0092-higher-order-qtt-function-multiplicities.md)), supports row-polymorphic records `{ x :: Int | r }`, with the same values on every backend ([ADR 0149](docs/adr/0149-lower-structural-records-to-mimoid.md)), and `DerivingVia` / `Generic` ([ADR 0086](docs/adr/0086-row-polymorphic-records-and-deriving-via.md)), leaves algebraic effect handlers to mimoid ([ADR 0161](docs/adr/0161-leave-effect-handlers-to-mimoid.md)), optimizes functional code via Perceus reference counting with reuse ([ADR 0088](docs/adr/0088-evidence-passing-effects-and-perceus-reuse.md)), and guarantees mutual tail-call optimization without loop statements.

The [Typeclassopedia modules](docs/adr/0044-typeclassopedia-hierarchy.md) add standard combinators for choices, comonads, and arrows.
Import the corresponding module to use its combinators or wrapper types.
For example, `import std::Control::Arrow` provides `arr`, `loopA`, and `Kleisli`.
An imported module can also be addressed by its shorter name, such as `std::Arrow`.

## CLI

The `emet` command follows a Rust-toolchain-style subcommand layout with project configuration in `emet.toml`, providing the following subcommands (see [the CLI specification proposal](docs/research/cli-specification-proposal.md)):

- `emet build`: compiles `.emet` sources and links `.mcor` modules (`--link-mcor`) via the integrated `mimoid` backend (`MCOR` v1/v2 -> Wasm, Component, native executables, objects, and static/shared libraries; `--concurrency single-thread|multi-thread`) or an optional external driver (`--mimoid` / `--emetc`).
- `emet check`: checks whether `.emet` sources or an `emet.toml` project compile through `mCore` and `mcore-ir` lowering without invoking `mimoid` or writing artifacts ([ADR 0101](docs/adr/0101-add-check-subcommand.md)).
  When lowering to mcore-ir, Emet omits unused private functions with unresolved operator types and their unused private callers ([ADR 0177](docs/adr/0177-judge-comparison-cost-by-instructions.md)).
- `emet test`: runs standard library, golden (`--accept` / `--no-create`), property (`SampleTree` internal shrinking, `Selective`, `Fun`, LIA refinement and GADT derivation, `--falsify-replay`), `StateMachine` parallel linearizability, and `-- >>>` doc tests in parallel with `IsTest` / `Ingredient` / `localOption` / lazy `WithResource` and a binary timing cache (`--timeout`, `emet test timings`), resolving the imports of a project like `emet check` ([ADR 0145](docs/adr/0145-resolve-project-modules-in-emet-test.md)) ([ADR 0084](docs/adr/0084-tasty-falsify-dependent-pbt-and-test-framework.md)).
- `emet repl`: starts an interactive evaluation session.
- `emet lint`: runs static lint checks.
- `emet fmt`: formats source files losslessly (with `--check` support).
- `emet lsp`: starts the Language Server Protocol server.
- `emet explain`: lists diagnostic codes or prints detailed explanations for given codes.
- `emet help`: prints human-readable or `--ai` structured JSON help for root and nested subcommands (e.g. `emet help test timings --ai`) ([ADR 0107](docs/adr/0107-cli-help-human-and-ai-json.md)).

The [runnable examples](examples/tests) show unit, property, and documentation tests.
From the repository root, run the [unit test example](examples/tests/Double.emet) with `emet test examples/tests/Double.emet --seed 7 --no-history --format json`.
To see a failed assertion, copy the file to a temporary directory, change the expected result from `4` to `5`, and run the command with the copy's path.
Restore `4` in the copy to make both assertions pass again.

Pass `--format ai` to `emet test` for a JSON Lines report with one line per failure or timeout and a final summary.
To read the full failure details, rerun the same command with `--format human` and the same seed, worker count, and test selection.

The `build`, `test`, `repl`, `lint`, `fmt`, and `lsp` subcommands also accept `--profile` and `--profile-json` (emitting human-readable tables or single-line JSON solely to `stderr` without affecting `stdout`, with zero timing overhead when disabled).
Across these pipelines, `emet` shares immutable `OnceLock` type and lowering tables with per-module overlays, short-circuits unchanged formatter verification, optimizes `mCore` in place without redundant subtree scans, caches LSP `semanticTokens/full` arrays, reuses the parses of unchanged top-level declarations when the LSP updates a document, and evaluates a shared immutable `EvalExpr` IR with slice cursors, `cached_top_env`, `EvalWhereTemplate`, `Rc<str>` `SmallScope` frames, and `is_local` lexical resolution in the CEK evaluator while preserving all language semantics.

## Embedding Library & C ABI

`emet` also builds as an `rlib`, `staticlib`, and `cdylib` (`include/emet.h`) with no third-party or C dependencies (linking only zero-dependency `mimoid` and optional `mimoid-hs` under the default `haskell-import` feature), exposing `emet::embed` (`MemorySourceProvider`, `EmbedEngine`, `LoadedProgram`, `LoadedProgram::compile`, `EmbedEngine::link_and_compile_mcore_binaries`, `EmbedCompileOptions::enable_profiling` / `CompiledProgramArtifact::profile`, `EvalConfig::enable_profiling` / `EvalStats::profile`, `Value::HostOpaque`, spread limits, `closure_only` loading, load-time `allowed_effects` enforcement with `E04010`, structured `ExportInfo` with `TypeStruct` and `AnnotationInfo`, and pure IDE queries) and a CBOR-based C ABI (`emet_bytes_new`, `emet_engine_register_host_module_cbor` with `EmetHostFnCallback`, `emet_engine_unregister_host_module`, `emet_engine_clear_host_modules`, `emet_call_cbor` with `$data.module`, `emet_compile_cbor`, `emet_ide_query_cbor` including `annotations`, `exports`, `imports`, `explain`, and annotated `document_symbols`, and `emet_explain_cbor`) for host runtimes.
It also builds a `wasm32-wasip1` `staticlib` (`target/wasm32-wasip1/{debug,release}/libemet.a`) via `cargo build --target wasm32-wasip1 --lib --locked` without adding external WASI crates or depending on `wasi-libc`, and builds Windows native `staticlib` artifacts (`libemet.a` for `x86_64-pc-windows-gnu` and `emet.lib` for `x86_64-pc-windows-msvc`), while synchronizing embedded `mimoid::CompileOptions::default()` builds so `AbiManifest` retains reachable constructors (excluding unused built-ins and internal constructors).

The integrated compiler backend is pinned to mimoid `5afe6f16ab3fcce23f9ce3bc829c0eb62ae7295b`. [Emet ADR 0098](docs/adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md), [ADR 0103](docs/adr/0103-import-haskell-modules-via-mimoid.md), [ADR 0105](docs/adr/0105-windows-native-and-slash-import-paths.md), [ADR 0108](docs/adr/0108-sync-mimoid-and-peg-hs-head.md), [ADR 0113](docs/adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md), [ADR 0116](docs/adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md), [ADR 0117](docs/adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md), [ADR 0119](docs/adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md), [ADR 0120](docs/adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md), [ADR 0121](docs/adr/0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md), [ADR 0123](docs/adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md), [ADR 0124](docs/adr/0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md), [ADR 0126](docs/adr/0126-mimoid-macho-data-segment-and-stack-sync.md), [ADR 0127](docs/adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md), [ADR 0128](docs/adr/0128-mimoid-deep-thunk-force-stack-sync.md), [ADR 0131](docs/adr/0131-mimoid-multi-arena-is-string-sync.md), [ADR 0133](docs/adr/0133-mimoid-thunk-yield-strictlen-sync.md), [ADR 0134](docs/adr/0134-keep-explicit-lazy-thunks.md), [ADR 0135](docs/adr/0135-diagnose-non-productive-cycles.md), and [ADR 0136](docs/adr/0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) record the backend updates, including `--concurrency` (`ConcurrencyMode::MultiThread`), parallel multi-module parsing, `mimoid-hs` integration, Windows native target support, `mcore-ir` `ValType` tags `6..=8`, `PatternGuards`/`PatternSynonyms`/`ViewPatterns`, `System.Directory`/`System.IO.Error` `BASE_LIBRARY` support, pure `BASE_LIBRARY` stdlib symbols for `peg-hs` (`Data.Text`, `Data.Map.Strict`, `Data.Set`, `Data.Char`, `Data.List`, and pure `Data.ByteString`), standalone native host dispatch, `Data.ByteString.{readFile,hGetSome,hPut}`, `hs::System::Directory` compilation via `is_lib: true`, automatic executable permissions (`0o755` on Unix) for native executable outputs, `Prelude.scanl`/`scanl1`/`scanr`/`scanr1`, `OverloadedStrings` string literal patterns, multi-module Haskell diagnostic attribution with signature matching and transitive import-closure interface collection, 4..15 tuple `Eq`/`Ord` instances, Haskell ASCII mnemonic character escapes (such as `'\DEL'`), `.cabal` main `library` `hs-source-dirs` scoping, `Prelude.traverse`/`Foldable`/`Traversable`, `Functor ((,) a)`, `Data.Map` `Functor`/`Foldable`/`Traversable`/`mapMaybe`/`(!)`, `Data.Text.map`, dynamic Mach-O `__DATA`/`__DATA_CONST` segment sizing beyond a single 16 KiB page, a 64 MiB compile worker stack for large modules, unconditional module-qualification of exported Haskell top-level function symbols, reduced stack depth for deep thunk forcing and text concatenation (iterative Wasm `build_rt_force`, `Force(LetThunk)` simplification, saturated `Prelude.seq` direct lowering, and strict `Data.Text`/`Prelude.lengthFrom` loops), native `__mimoid_thunk_id` child-thunk refcount retention before return, multi-arena tracking for native `__mimoid_is_string` and `__mimoid_reset_heap`, mcore-ir cycle origins and CAF cells that report `E04102` with exit code `70` in native and wasm32-wasip1 executables, native and wasm builds that reject builtins the code generator does not implement with `E09008` and stop on a match failure with exit code `70`, and executables that stop with exit code `70` on an integer whose absolute value is `2^4096` or more and on a Haskell character that is not a Unicode scalar value.

## Development

Install [adr-guard](https://github.com/tett23/adr-guard) v0.14.0 or later, and enable the git hooks in each clone.
The hook setting is local to each clone, so run it after cloning.

```sh
cargo install --git https://github.com/tett23/adr-guard --tag v0.14.0
git config core.hooksPath .githooks
```

The hooks enforce two repository rules locally:

- `.githooks/pre-commit` runs `adr-guard` to ensure committed ADRs are immutable except for status lines and links, and that ADR references have links.
- `.githooks/commit-msg` checks that commits modifying `README.md` also update `README.ja.md` in the same commit, unless the last paragraph carries a `Translation-Unchanged: <reason>` trailer.

Native CI runs lint checks, unit tests, two integration test shards, the two WASI integration test jobs, and the LSP budget checks in parallel.
The WASI core checks use a standalone Rust test runner, and the LSP budget checks run against a release binary.
Native CI also verifies the static musl build, the `wasm32-wasip1` `libemet.a` build, and the Windows `x86_64-pc-windows-gnu` (`libemet.a`) and `x86_64-pc-windows-msvc` (`emet.lib`) `staticlib` builds. ([CI workflow](.github/workflows/ci.yml))

Budget CI collects, measures, and reports the 16 ms LSP median, 300 s PR CI P95, and 1,000,000,000 byte `emet check` memory budgets. It also runs daily. A manually dispatched CI run executes all tests, and failed jobs are reported in Issues. ([Budget CI workflow](.github/workflows/budget-ci.yml), [CI failure workflow](.github/workflows/ci-failure.yml), [docs/budgets.md](docs/budgets.md))

The [comparison workflow](.github/workflows/adr0177-comparison.yml) measures instruction counts for [Emet ADR 0177](docs/adr/0177-judge-comparison-cost-by-instructions.md) once on macOS and reports failed or inconclusive comparisons in a `ci-failure` issue ([Emet ADR 0179](docs/adr/0179-report-comparison-instruction-benchmark-failures.md)).

The Docs workflow checks documentation and ADRs.
Formal CI checks Lean 4 proofs and TLC models on non-doc pull requests and nightly runs.
Scheduled fuzzing builds and runs each of the 14 targets in the isolated `fuzz/` workspace daily at 03:23 JST.
Each target runs for 600 seconds, and the workflow records build and execution times in separate steps.
Maintainers can also run the workflow manually for a selected ref. ([Docs workflow](.github/workflows/docs.yml), [Formal workflow](.github/workflows/formal.yml), [Scheduled fuzzing workflow](.github/workflows/fuzz-scheduled.yml))

A change classifier (`scripts/ci/classify-changes.sh`) ensures that changes touching only root documentation files and standard `docs/` files skip Rust builds and tests.

Run the full test suite with Cargo, with `LIBPEGHS` or `PEG_HS` set as described in [Status](#status):

```sh
cargo test --locked --all-targets
```

The unit test, integration test, WASI regression test and LSP budget jobs, and the measuring job of Budget CI, set up the pinned peg-hs through `scripts/ci/peg-hs-env.sh`, which builds it only when the cache does not hold it.

## License

[MIT](LICENSE)
