//! The table of the standard-library functions and the programs made from it, shared by
//! `tests/adr0157.rs` and `tests/adr0157_wasm.rs` (Emet ADR 0157).

#[path = "../support/wasmtime.rs"]
mod wasmtime;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use wasmtime::wasmtime;

pub const HELPERS: &str = include_str!("helpers.txt");
const CASES: &str = include_str!("cases.tsv");
const EXCLUDED: &str = include_str!("excluded.tsv");
const CALLBACKS: &str = include_str!("callbacks.tsv");

/// The number of programs that the rows with a value are split into, for each target.
const VALUE_PROGRAMS: usize = 8;
/// The large rows in one program. More of them go over the memory limit together.
const LARGE_ROWS: usize = 5;
/// The programs of large rows that run at the same time.
const LARGE_WORKERS: usize = 4;
const TIME_LIMIT: Duration = Duration::from_secs(60);
const MEMORY_LIMIT_KIB: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Row {
    pub function: String,
    pub expression: String,
    pub expected: String,
}

impl Row {
    /// The code of the diagnostic for a row that no compiled program can run.
    fn rejected_code(&self) -> Option<&str> {
        let code = self.expected.get(..6)?;
        matches!(code, "E09002" | "E09008").then_some(code)
    }

    /// The name that the diagnostic shows for such a row.
    pub fn rejected_name(&self) -> Option<&str> {
        let rest = self.expected.strip_prefix(self.rejected_code()?)?;
        Some(if rest.is_empty() {
            &self.function
        } else {
            rest.trim_start()
        })
    }
}

fn fields(table: &str) -> impl Iterator<Item = Vec<&str>> {
    table
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

pub fn rows() -> Vec<Row> {
    fields(CASES)
        .map(|f| {
            assert_eq!(f.len(), 3, "cases.tsv: {f:?}");
            Row {
                function: f[0].to_owned(),
                expression: f[1].to_owned(),
                expected: f[2].to_owned(),
            }
        })
        .collect()
}

pub fn value_rows() -> Vec<Row> {
    rows()
        .into_iter()
        .filter(|row| row.rejected_name().is_none())
        .collect()
}

pub fn rejected_rows() -> Vec<Row> {
    rows()
        .into_iter()
        .filter(|row| row.rejected_name().is_some())
        .collect()
}

/// The excluded functions: the name, the reason, and the ADR that checks it.
pub fn excluded() -> Vec<(String, String, String)> {
    fields(EXCLUDED)
        .map(|f| {
            assert_eq!(f.len(), 3, "excluded.tsv: {f:?}");
            (f[0].to_owned(), f[1].to_owned(), f[2].to_owned())
        })
        .collect()
}

/// Expressions whose value encodes the order and the number of the calls of a callback.
pub fn callback_expressions() -> Vec<(String, String)> {
    fields(CALLBACKS)
        .map(|f| (f[0].to_owned(), f[1].to_owned()))
        .collect()
}

fn identifiers(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut chars = source.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        if c == '"' {
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        chars.next();
                    }
                    '"' => break,
                    _ => {}
                }
            }
        } else if c.is_alphabetic() {
            let mut name = String::from(c);
            while let Some(&c) = chars.peek() {
                if !c.is_alphanumeric() && c != '_' && c != '\'' {
                    break;
                }
                name.push(c);
                chars.next();
            }
            if previous != '.' {
                names.insert(name);
            }
            previous = ' ';
            continue;
        }
        previous = c;
    }
    names
}

/// `body` with the helpers and the imports that it needs.
pub fn program(body: &str) -> String {
    let blocks: BTreeMap<&str, &str> = HELPERS
        .split("\n\n")
        .map(str::trim)
        .filter(|block| !block.is_empty())
        .map(|block| {
            let head = block.strip_prefix("effect ").unwrap_or(block);
            let name = head.split_whitespace().next().expect("helper name");
            (name, block)
        })
        .collect();
    let mut needed = BTreeSet::new();
    let mut pending = vec![body];
    while let Some(source) = pending.pop() {
        for name in identifiers(source) {
            if let Some((name, block)) = blocks.get_key_value(name.as_str())
                && needed.insert(*name)
            {
                pending.push(block);
            }
        }
    }
    let mut source = needed
        .iter()
        .map(|name| blocks[name])
        .collect::<Vec<_>>()
        .join("\n\n");
    source.push_str("\n\n");
    source.push_str(body);
    let imports: String = emet::stdlib::all_exported_signatures()
        .iter()
        .map(|e| e.module)
        .chain(["Proxy"])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|module| *module != "Prelude" && names_module(&source, module))
        .map(|module| format!("import std::{}\n", module.replace('.', "::")))
        .collect();
    format!("import std::Prelude\n{imports}\n{source}")
}

/// Whether `source` has a name qualified with `module`.
fn names_module(source: &str, module: &str) -> bool {
    let qualifier = format!("{module}.");
    source.match_indices(&qualifier).any(|(at, _)| {
        let before = source[..at].chars().next_back();
        let after = source[at + qualifier.len()..].chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '.')
            && after.is_some_and(char::is_alphabetic)
    })
}

/// A program whose `main` is the number of the first row that has a wrong value, or 0.
/// A row is an expression of type `ty` and its value.
pub fn comparing_program<'a>(
    ty: &str,
    rows: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    let mut body = String::new();
    let mut tests = Vec::new();
    for (i, (expression, expected)) in rows.into_iter().enumerate() {
        let name = format!("row{}", i + 1);
        body.push_str(&format!("{name} :: {ty}\n{name} = {expression}\n\n"));
        tests.push(format!("{name} == {expected}"));
    }
    body.push_str(&format!(
        "pub main :: Int\nmain = firstWrong 1 [{}]\n",
        tests.join(", ")
    ));
    program(&body)
}

fn rows_program(rows: &[Row]) -> String {
    comparing_program(
        "String",
        rows.iter()
            .map(|r| (r.expression.as_str(), r.expected.as_str())),
    )
}

/// Runs the rows with a value through `run`, which gives the integer that `main` returns,
/// and names every row that has another value.
pub fn check_value_rows(
    backend: &str,
    rows: &[Row],
    run: impl Fn(&str) -> Result<i64, String> + Sync,
) {
    let size = rows.len().div_ceil(VALUE_PROGRAMS).max(1);
    let failures: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = rows
            .chunks(size)
            .map(|chunk| scope.spawn(|| wrong_rows(backend, chunk, &run)))
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("rows of one program"))
            .collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn wrong_rows(
    backend: &str,
    rows: &[Row],
    run: &impl Fn(&str) -> Result<i64, String>,
) -> Vec<String> {
    let whole = run(&rows_program(rows));
    if whole == Ok(0) {
        return Vec::new();
    }
    let mut failures: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            let message = match run(&rows_program(std::slice::from_ref(row))) {
                Ok(0) => return None,
                Ok(_) => format!("the value is not {}", row.expected),
                Err(e) => e,
            };
            let Row {
                function,
                expression,
                ..
            } = row;
            Some(format!("{function} on {backend}: {expression}: {message}"))
        })
        .collect();
    if failures.is_empty() {
        failures.push(format!(
            "{backend}: the rows from {} to {} fail only together: {whole:?}",
            rows[0].function,
            rows[rows.len() - 1].function
        ));
    }
    failures
}

/// A program that refers to every rejected row, and the line of each row.
pub fn rejected_program(rows: &[Row]) -> (String, Vec<usize>) {
    let mut body = String::from("refer :: a -> Int\nrefer _ = 1\n\n");
    let mut uses = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        body.push_str(&format!(
            "row{i} :: Unit -> Int\nrow{i} _ = refer {}\n\n",
            row.expression
        ));
        uses.push(format!("row{i} ()"));
    }
    body.push_str(&format!(
        "total :: List Int -> Int\ntotal [] = 0\ntotal (x : xs) = x + total xs\n\n\
         pub main :: Int\nmain = total [{}]\n",
        uses.join(", ")
    ));
    let source = program(&body);
    let lines = (0..rows.len())
        .map(|i| {
            let head = format!("row{i} _ = ");
            source
                .lines()
                .position(|line| line.starts_with(&head))
                .expect("row in the program")
                + 1
        })
        .collect();
    (source, lines)
}

/// The names and the lines of the `E09008` diagnostics in `stderr`, in order. Any other
/// error fails the test.
pub fn unsupported(stderr: &str) -> Vec<(String, usize)> {
    unsupported_with_codes(stderr)
        .into_iter()
        .map(|(code, name, line)| {
            assert_eq!(code, "E09008", "{name}");
            (name, line)
        })
        .collect()
}

/// The codes, the names, and the lines of the diagnostics for unsupported functions.
fn unsupported_with_codes(stderr: &str) -> Vec<(String, String, usize)> {
    let mut found = Vec::new();
    let mut lines = stderr.lines();
    while let Some(line) = lines.next() {
        let Some(message) = line.strip_prefix("error") else {
            continue;
        };
        let (code, name) = message
            .strip_prefix('[')
            .and_then(|m| m.split_once("]: `"))
            .filter(|(code, _)| ["E09002", "E09008"].contains(code))
            .and_then(|(code, m)| {
                Some((code, m.strip_suffix("` is not supported on this target")?))
            })
            .unwrap_or_else(|| panic!("another error: {line}"));
        let position = lines.next().expect("position line");
        let mut parts = position.rsplit(':');
        let _column = parts.next();
        let at = parts.next().and_then(|l| l.parse().ok()).expect("line");
        found.push((code.to_owned(), name.to_owned(), at));
    }
    found
}

/// Checks that one build reports every rejected row at its position and nothing else.
pub fn check_rejected_rows(target: Target) {
    let rows = rejected_rows();
    let (source, lines) = rejected_program(&rows);
    let stderr = build(target, &source, &[])
        .expect_err("the build must stop")
        .stderr;
    let want: Vec<(String, String, usize)> = rows
        .iter()
        .zip(lines)
        .map(|(row, line)| {
            let code = row.rejected_code().expect("rejected row");
            let name = row.rejected_name().expect("rejected row");
            (code.to_owned(), name.to_owned(), line)
        })
        .collect();
    assert_eq!(unsupported_with_codes(&stderr), want);
}

/// A 64-bit generator (SplitMix64) with a fixed seed.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn number(&mut self) -> String {
        match self.below(9) {
            0 => "(0 - 1)".to_owned(),
            n => (n - 1).to_string(),
        }
    }

    fn numbers(&mut self) -> String {
        let items: Vec<String> = (0..self.below(8))
            .map(|_| self.below(6).to_string())
            .collect();
        format!("[{}]", items.join(", "))
    }

    fn string(&mut self) -> String {
        const PIECES: [&str; 12] = [
            "a",
            "b",
            "ab",
            " ",
            "\\n",
            ",",
            "é",
            "日",
            "本",
            "😀",
            "\\t",
            "\\u{3000}",
        ];
        let items: String = (0..self.below(9))
            .map(|_| PIECES[self.below(PIECES.len())])
            .collect();
        format!("\"{items}\"")
    }

    fn strings(&mut self) -> String {
        let items: Vec<String> = (0..self.below(4)).map(|_| self.string()).collect();
        format!("[{}]", items.join(", "))
    }
}

/// Expressions of type `String` that apply list and string functions to random values.
pub fn random_expressions(seed: u64, count: usize) -> Vec<String> {
    let mut r = Random(seed);
    // `#n`, `#l`, `#s`, and `#t` stand for a number, a list of numbers, a string, and a
    // list of strings. The list has no functions that wait for the second stage.
    const SHAPES: [&str; 48] = [
        "pair ints ints (List.splitAt #n #l)",
        "pair ints ints (List.span small #l)",
        "pair ints ints (List.break (\\x -> x > 2) #l)",
        "pair ints ints (List.partition (\\x -> x > 2) #l)",
        "ints (List.scanl minus #n #l)",
        "ints (List.scanl1 minus #l)",
        "ints (List.scanr minus #n #l)",
        "ints (List.scanr1 minus #l)",
        "ints (List.sortBy minus #l)",
        "list ints (List.groupBy same #l)",
        "list ints (List.inits #l)",
        "list ints (List.tails #l)",
        "ints (List.nubBy same #l)",
        "ints (List.deleteBy same #n #l)",
        "ints (List.unionBy same #l #l)",
        "ints (List.intersectBy same #l #l)",
        "ints (List.insertBy order #n #l)",
        "maybeOf int (List.findIndex (\\x -> x > 2) #l)",
        "ints (List.findIndices (\\x -> x > 2) #l)",
        "maybeOf int (List.minimumBy order #l)",
        "maybeOf int (List.maximumBy order #l)",
        "ints (List.mapMaybe (\\x -> x > 2 ? Just (x * 10) : Nothing) #l)",
        "ints (List.append #l #l)",
        "ints (#l ++ #l)",
        "seqOf int (Sequence.append (Sequence.fromList #l) (Sequence.fromList #l))",
        "pair (seqOf int) (seqOf int) (Sequence.splitAt #n (Sequence.fromList #l))",
        "maybeOf int (Sequence.index (Sequence.fromList #l) #n)",
        "int (String.length #s)",
        "list text (String.split #s #s)",
        "list text (String.lines #s)",
        "text (String.unlines #t)",
        "list text (String.words #s)",
        "text (String.unwords #t)",
        "text (String.trim #s)",
        "bool (String.startsWith #s #s)",
        "bool (String.endsWith #s #s)",
        "bool (String.contains #s #s)",
        "text (String.replace #s #s #s)",
        "text (String.take #n #s)",
        "text (String.drop #n #s)",
        "text (String.reverse #s)",
        "text (String.intercalate #s #t)",
        "text (String.join #s #t)",
        "text (String.concat #t)",
        "text (String.fromChars (List.reverse (String.chars #s)))",
        "ints (List.map Char.ord (String.chars #s))",
        "text (#s ++ #s)",
        "list (maybeOf int) (List.map Char.digitToInt (String.chars #s))",
    ];
    (0..count)
        .map(|i| {
            let mut parts = SHAPES[i % SHAPES.len()].split('#');
            let mut out = parts.next().unwrap_or_default().to_owned();
            for part in parts {
                let value = match part.as_bytes()[0] {
                    b'n' => r.number(),
                    b'l' => r.numbers(),
                    b's' => r.string(),
                    _ => r.strings(),
                };
                out.push_str(&value);
                out.push_str(&part[1..]);
            }
            out
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Native(&'static str),
    Wasm,
}

/// The native target of the host. Only these hosts run compiled programs.
#[allow(dead_code)]
pub fn native() -> Option<Target> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(Target::Native("aarch64-apple-darwin"))
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(Target::Native("aarch64-unknown-linux-gnu"))
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(Target::Native("x86_64-unknown-linux-gnu"))
    } else {
        None
    }
}

/// A directory that is deleted with the value.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("emet-adr0157-{}-{n}", std::process::id()));
        std::fs::create_dir(&dir).expect("create a directory");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
pub struct Built {
    _dir: TempDir,
    pub artifact: PathBuf,
}

#[derive(Debug)]
pub struct Rejected {
    pub stderr: String,
}

pub fn build(target: Target, source: &str, options: &[&str]) -> Result<Built, Rejected> {
    let dir = TempDir::new();
    let input = dir.0.join("main.emet");
    std::fs::write(&input, source).expect("write the source");
    let artifact = dir.0.join("main.out");
    let (emit, triple) = match target {
        Target::Native(triple) => ("exe", triple),
        Target::Wasm => ("wasm", "wasm32-wasip1"),
    };
    let out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", triple])
        .args(options)
        .arg("-o")
        .arg(&artifact)
        .output()
        .expect("run emet build");
    if out.status.success() {
        Ok(Built {
            _dir: dir,
            artifact,
        })
    } else {
        Err(Rejected {
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// The resident memory of a process in KiB.
fn resident_kib(pid: u32) -> Option<u64> {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn run_limited(command: &mut Command) -> Result<Output, String> {
    let start = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {command:?}: {e}"))?;
    let mut next_look = Duration::from_millis(200);
    let stop = loop {
        if child.try_wait().expect("wait").is_some() {
            break None;
        }
        if start.elapsed() > TIME_LIMIT {
            break Some(format!("no result after {TIME_LIMIT:?}"));
        }
        if start.elapsed() > next_look {
            next_look = start.elapsed() + Duration::from_millis(200);
            if resident_kib(child.id()).is_some_and(|kib| kib > MEMORY_LIMIT_KIB) {
                break Some("more than 1 GB of memory".to_owned());
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if let Some(reason) = stop {
        let _ = child.kill();
        let _ = child.wait();
        return Err(reason);
    }
    child.wait_with_output().map_err(|e| e.to_string())
}

fn command(target: Target, artifact: &Path) -> Command {
    match target {
        Target::Native(_) => Command::new(artifact),
        Target::Wasm => {
            let mut command = Command::new(wasmtime());
            command.arg("run").arg(artifact);
            command
        }
    }
}

/// Builds `source`, runs it, and returns the integer that `main` returns.
pub fn build_and_run(target: Target, source: &str, options: &[&str]) -> Result<i64, String> {
    let built = build(target, source, options).map_err(|r| r.stderr)?;
    let out = run_limited(&mut command(target, &built.artifact))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(format!(
            "{}: {stdout}{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    stdout
        .trim()
        .parse()
        .map_err(|_| format!("the output is {stdout:?}"))
}

/// Rows of type `Int` over 100,000 elements. `List.inits` and `List.tails` are not among
/// them, because the evaluator and the VM copy every list that they return.
pub fn large_rows() -> Vec<(String, String, String)> {
    fields(include_str!("large.tsv"))
        .map(|f| {
            assert_eq!(f.len(), 3, "large.tsv: {f:?}");
            (f[0].to_owned(), f[1].to_owned(), f[2].to_owned())
        })
        .collect()
}

/// Runs the large rows together, and each alone after a failure to name the function.
pub fn check_large_rows(backend: &str, run: impl Fn(&str) -> Result<i64, String> + Sync) {
    let rows = large_rows();
    let chunks: Vec<_> = rows.chunks(LARGE_ROWS).collect();
    let (chunks, next, run) = (&chunks, &AtomicUsize::new(0), &run);
    // One after another, these programs take most of the time of `adr0157`.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(LARGE_WORKERS));
    let failures: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(move || {
                    let mut wrong = Vec::new();
                    while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                        wrong.extend(wrong_large_rows(backend, chunk, run));
                    }
                    wrong
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("large rows of one program"))
            .collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn wrong_large_rows(
    backend: &str,
    rows: &[(String, String, String)],
    run: &impl Fn(&str) -> Result<i64, String>,
) -> Vec<String> {
    let whole = run(&comparing_program(
        "Int",
        rows.iter().map(|r| (r.1.as_str(), r.2.as_str())),
    ));
    if whole == Ok(0) {
        return Vec::new();
    }
    let mut failures: Vec<String> = rows
        .iter()
        .filter_map(|(function, expression, value)| {
            match run(&comparing_program(
                "Int",
                [(expression.as_str(), value.as_str())],
            )) {
                Ok(0) => None,
                Ok(_) => Some(format!(
                    "{function} on {backend}: not {value}: {expression}"
                )),
                Err(e) => Some(format!("{function} on {backend}: {expression}: {e}")),
            }
        })
        .collect();
    if failures.is_empty() {
        failures.push(format!(
            "{backend}: the large rows from {} to {} fail only together: {whole:?}",
            rows[0].0,
            rows[rows.len() - 1].0
        ));
    }
    failures
}

/// Expressions of type `Int` and their values for the checks that are not in the table.
pub fn check_expressions(
    backend: &str,
    rows: &[(&str, &str)],
    run: impl Fn(&str) -> Result<i64, String>,
) {
    let got = run(&comparing_program("Int", rows.iter().copied()));
    assert_eq!(
        got,
        Ok(0),
        "{backend}: 0, or the number of the first wrong row"
    );
}

/// `++` on lists, strings, and values whose type a caller decides (I5).
pub const APPENDS: &[(&str, &str)] = &[
    ("firstOf ([1] ++ [2]) * 10 + lastOf ([1] ++ [2])", "12"),
    ("lastOf (noInts ++ [2])", "2"),
    ("lastOf ([1] ++ noInts)", "1"),
    ("String.length (\"a\" ++ \"日\")", "2"),
    ("fromBool (\"a\" ++ \"b\" == \"ab\")", "1"),
    ("List.length (eitherWay [1, 2] [3])", "6"),
    ("lastOf (List.intercalate [0] [[1], [2]])", "2"),
    ("List.length (List.concat [[1], [2, 3]])", "3"),
];

/// Lengths and positions in characters of one to four bytes (I6).
pub const LENGTHS: &[(&str, &str)] = &[
    ("String.length \"\"", "0"),
    ("String.length \"a\"", "1"),
    ("String.length \"é\"", "1"),
    ("String.length \"あ\"", "1"),
    ("String.length \"😀\"", "1"),
    ("String.length \"aéあ😀\"", "4"),
    ("Text.length (Text.pack \"aéあ😀\")", "4"),
    ("String.length (String.take 3 \"aéあ😀\")", "3"),
    ("String.length (String.drop 3 \"aéあ😀\")", "1"),
    ("fromBool (String.take 3 \"aéあ😀\" == \"aéあ\")", "1"),
    (
        "fromBool (Text.unpack (Text.take 3 (Text.pack \"aéあ😀\")) == \"aéあ\")",
        "1",
    ),
    (
        "fromBool (maybeOf char (Text.index (Text.pack \"aéあ😀\") 2) == \"some あ\")",
        "1",
    ),
    ("fromBool (String.drop 3 \"aéあ😀\" == \"😀\")", "1"),
];

/// Every public constructor, built with its qualified name and matched (I7).
pub const CONSTRUCTORS: &[(&str, &str, &str)] = &[
    (
        "NonEmpty",
        "case NonEmpty.NonEmpty 1 [2] of { NonEmpty x xs -> x * 10 + firstOf xs }",
        "12",
    ),
    (
        "Node",
        "case Tree.Node 5 [Tree.Node 6 []] of { Node x ts -> x * 10 + List.length ts }",
        "51",
    ),
    (
        "Identity",
        "case Identity.Identity 3 of { Identity x -> x }",
        "3",
    ),
    (
        "Nothing",
        "case nothing of { Nothing -> 7; Just _ -> 0 }",
        "7",
    ),
    (
        "Just",
        "case Maybe.Just 3 of { Just x -> x; Nothing -> 0 }",
        "3",
    ),
    (
        "Left",
        "case leftThree of { Left x -> x; Right _ -> 0 }",
        "3",
    ),
    (
        "Right",
        "case rightFour of { Right x -> x; Left _ -> 0 }",
        "4",
    ),
    ("LT", "case Ord.LT of { LT -> 1; _ -> 0 }", "1"),
    ("EQ", "case Ord.EQ of { EQ -> 2; _ -> 0 }", "2"),
    ("GT", "case Ord.GT of { GT -> 3; _ -> 0 }", "3"),
    ("Down", "case Ord.Down (whole 5) of { Down x -> x }", "5"),
    (
        "Predicate",
        "case Contravariant.Predicate small of { Predicate f -> fromBool (f 1) }",
        "1",
    ),
    (
        "Comparison",
        "case Contravariant.Comparison order of { Comparison f -> fromBool (ordering (f 1 2) == \"lt\") }",
        "1",
    ),
    (
        "Equivalence",
        "case Contravariant.Equivalence same of { Equivalence f -> fromBool (f 1 1) }",
        "1",
    ),
    (
        "Op",
        "case Contravariant.Op Char.ord of { Op f -> f 'a' }",
        "97",
    ),
    (
        "Kleisli",
        "case Arrow.Kleisli justNext of { Kleisli f -> orZero (f 1) }",
        "2",
    ),
    ("Proxy", "proxied Proxy.Proxy", "6"),
    ("FZ", "case finZero of { FZ -> 4; FS _ -> 0 }", "4"),
    ("FS", "case finOne of { FS _ -> 5; FZ -> 0 }", "5"),
    ("SZ", "singleton Fin.SZ", "0"),
    ("SS", "singleton (Fin.SS (Fin.SS Fin.SZ))", "2"),
    ("Nil", "vectorSum Vec.Nil", "0"),
    ("Cons", "vectorSum (Vec.Cons 1 (Vec.Cons 2 Vec.Nil))", "3"),
    ("Refl", "case Type.Equality.Refl of { Refl -> 8 }", "8"),
    (
        "EmptyL",
        "case emptyLeft of { EmptyL -> 9; ConsL _ _ -> 0 }",
        "9",
    ),
    (
        "ConsL",
        "case Sequence.ConsL (whole 1) seq of { ConsL x xs -> x * 10 + Sequence.length xs; EmptyL -> 0 }",
        "15",
    ),
    (
        "EmptyR",
        "case emptyRight of { EmptyR -> 9; SnocR _ _ -> 0 }",
        "9",
    ),
    (
        "SnocR",
        "case Sequence.SnocR seq 1 of { SnocR xs x -> x * 10 + Sequence.length xs; EmptyR -> 0 }",
        "15",
    ),
];

pub fn constructor_rows() -> Vec<(&'static str, &'static str)> {
    CONSTRUCTORS.iter().map(|c| (c.1, c.2)).collect()
}

/// A constructor of the program that has the name of a private constructor of the standard
/// library, with other fields and at another place in its type (I7). A name of a public one
/// is `E02104`.
pub const SAME_NAME: &str = "\
import std::Prelude
import std::Sequence

data Shape = SeqTip | SeqBin Int Int Int

size :: Shape -> Int
size SeqTip = 0
size (SeqBin a b c) = a * 100 + b * 10 + c

pub main :: Int
main = size (SeqBin 1 2 3) + 500 * Sequence.length (Sequence.fromList [7, 8])
";

/// Compares the calls of the callbacks with those that the evaluator makes (I10).
pub fn check_callback_order(target: Target) {
    let rows = callback_expressions();
    let values: Vec<String> = rows
        .iter()
        .map(|(_, expression)| {
            let source = program(&format!("pub main :: Int\nmain = {expression}\n"));
            evaluate(&source).unwrap_or_else(|e| panic!("{expression}: {e}"))
        })
        .map(|value| value.to_string())
        .collect();
    let pairs = rows
        .iter()
        .map(|(_, e)| e.as_str())
        .zip(values.iter().map(String::as_str));
    let source = comparing_program("Int", pairs);
    // With the optimizer, mimoid makes an invalid program of a handler whose clause works on
    // the result of `resume` when a called function performs the effect.
    let got = build_and_run(target, &source, &["--no-opt"]);
    assert_eq!(
        got,
        Ok(0),
        "0, or the number of the first row of callbacks.tsv"
    );
}

/// Runs `main` of `source` on the evaluator.
pub fn evaluate(source: &str) -> Result<i64, String> {
    use emet::eval::{EvalConfig, compile_and_eval};
    compile_and_eval("main.emet", source, "main", vec![], &EvalConfig::default())
        .map_err(|bag| format!("{:?}", bag.resolve()))
        .and_then(|r| integer(&r.value))
}

pub fn integer(value: &emet::eval::Value) -> Result<i64, String> {
    match value {
        emet::eval::Value::Int(n) => n.to_string().parse().map_err(|_| n.to_string()),
        other => Err(format!("{other:?}")),
    }
}

/// The programs of A2: 1,000 expressions in 4 programs, with the values of the evaluator.
pub fn random_programs() -> Vec<String> {
    use emet::eval::{EvalConfig, Value, eval_function};
    let expressions = random_expressions(0x0157, 1000);
    std::thread::scope(|scope| {
        let threads: Vec<_> = expressions
            .chunks(250)
            .map(|chunk| {
                scope.spawn(move || {
                    let body: String = chunk
                        .iter()
                        .enumerate()
                        .map(|(i, e)| format!("row{i} :: String\nrow{i} = {e}\n\n"))
                        .collect();
                    let source = program(&body);
                    let mut bag = emet::diagnostic::DiagnosticBag::new();
                    let module = emet::syntax::parse_module("main.emet", &source, &mut bag)
                        .expect("parse the random program");
                    let values: Vec<String> = (0..chunk.len())
                        .map(|i| {
                            let name = format!("row{i}");
                            let result =
                                eval_function(&module, &name, vec![], &EvalConfig::default())
                                    .unwrap_or_else(|e| panic!("{}: {e:?}", chunk[i]));
                            let Value::String(text) = result.value else {
                                panic!("{}: not a string", chunk[i])
                            };
                            literal(&text)
                        })
                        .collect();
                    comparing_program(
                        "String",
                        chunk
                            .iter()
                            .map(String::as_str)
                            .zip(values.iter().map(String::as_str)),
                    )
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("values of the random expressions"))
            .collect()
    })
}

fn literal(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn check_random_programs(run: impl Fn(&str) -> Result<i64, String> + Sync) {
    let run = &run;
    std::thread::scope(|scope| {
        let threads: Vec<_> = random_programs()
            .into_iter()
            .map(|source| scope.spawn(move || (run(&source), source)))
            .collect();
        for (i, thread) in threads.into_iter().enumerate() {
            let (got, source) = thread.join().expect("random program");
            if got == Ok(0) {
                continue;
            }
            let row = got.as_ref().ok().and_then(|n| {
                let head = format!("row{n} = ");
                source.lines().find(|line| line.starts_with(&head))
            });
            panic!("random program {i}: {got:?}: {row:?}");
        }
    });
}
