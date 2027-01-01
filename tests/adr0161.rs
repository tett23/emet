//! Emet ADR 0161: mimoid lowers the handlers of effects.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::compiler::mcore_ir::{FrontendCoreModule, compile_source_to_mcore_ir};
use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::diagnostic::DiagnosticBag;
use emet::embed::{
    EmbedCompileOptions, EmbedEmitKind, EmbedEngine, HostEffectOpSpec, HostEffectSpec,
    HostModuleSpec,
};
use emet::eval::Value;
use emet::run_cli;

#[path = "support/wasmtime.rs"]
mod wasmtime;
use wasmtime::wasmtime;

const COUNT: &str = "\
effect Count { tick :: Int -> Int }

body :: () -> <Count> Int
body _ = 7 + perform tick 1

run :: Int -> Int
run k = handle body () with { return x -> x + k; TICK }

pub main :: Int
main = run 5
";

const LOG: &str = "\
effect Count { tick :: Int -> Int }
effect Log { say :: Int -> Int }
";

const SAME_NAME: &str = "\
effect A { get :: Int -> Int }
effect B { get :: Int -> Int }

pub main :: Int
main = handle (handle (perform A.get 1 + perform B.get 1) with { return x -> x; B.get n -> resume (n + 100) }) with { return x -> x; A.get n -> resume (n + 10) }
";

fn count(clause: &str) -> String {
    COUNT.replace("TICK", clause)
}

/// The program where a function handles `tick` and its caller handles `say`.
fn handled_in_a_function(public: &str) -> String {
    format!(
        "{public}effect Count {{ tick :: Int -> Int }}
{public}effect Log {{ say :: Int -> Int }}

{public}body :: () -> <Count, Log> Int
body _ = perform tick 1 + perform say 2

{public}run :: Int -> <Log> Int
run k = handle body () with {{ return x -> x + k; tick n -> (resume n) + 1 }}

pub main :: Int
main = handle run 5 with {{ return x -> x; say n -> resume (n * 10) }}
"
    )
}

/// A directory with a project, removed on drop.
struct Project {
    dir: PathBuf,
    files: BTreeMap<String, String>,
}

impl Project {
    fn new(modules: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("emet_adr0161_{}_{next}", std::process::id()));
        let mut files = BTreeMap::new();
        files.insert(
            "emet.toml".to_owned(),
            "[package]\nname = \"effects\"\nversion = \"0.1.0\"\n".to_owned(),
        );
        for (name, source) in modules {
            files.insert(format!("src/{name}.emet"), (*source).to_owned());
        }
        fs::create_dir_all(dir.join("src")).expect("create the project");
        for (path, text) in &files {
            fs::write(dir.join(path), text).expect("write a file of the project");
        }
        Self { dir, files }
    }

    fn evaluate(&self) -> Result<String, DiagnosticBag> {
        let program = EmbedEngine::new().load_memory_project(&self.files)?;
        Ok(show(
            &program.call_function("main", Vec::new())?.result.value,
        ))
    }

    fn run(&self, target: TargetTriple) -> Result<String, String> {
        let is_wasm = target == TargetTriple::Wasm32WasiP1;
        let config = BuildConfig {
            target,
            emit: if is_wasm {
                EmitKind::Wasm
            } else {
                EmitKind::Exe
            },
            ..BuildConfig::default()
        };
        let artifacts = compile_package_to_artifacts(&self.dir, &config)
            .map_err(|bag| format!("{:#?}", bag.resolve()))?;
        let path = self.dir.join(if is_wasm { "out.wasm" } else { "out" });
        fs::write(&path, &artifacts.wasm).expect("write the program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
        }
        let mut command = if is_wasm {
            let mut command = Command::new(wasmtime());
            command.args(["run", "-W", "max-memory-size=1073741824"]);
            command.arg(&path);
            command
        } else {
            Command::new(&path)
        };
        let output = output_within(&mut command, TIME_LIMIT)?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(format!("{output:?}"))
        }
    }

    /// The results of the evaluator, the native program, and the wasm program.
    fn results(&self) -> Vec<(&'static str, Result<String, String>)> {
        let evaluated = self
            .evaluate()
            .map_err(|bag| format!("{:#?}", bag.resolve()));
        let mut results = vec![("evaluator", evaluated)];
        if let Some(target) = host_target() {
            results.push(("native", self.run(target)));
        }
        results.push(("wasm", self.run(TargetTriple::Wasm32WasiP1)));
        results
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The time that a program may take. It is long, because the tests share the machine.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// Runs a program that prints little, and stops it after `limit`.
fn output_within(command: &mut Command, limit: Duration) -> Result<Output, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let start = Instant::now();
    // Linux refuses to run a file while another test forks with it open for writing.
    let mut child = loop {
        match command.spawn() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy && start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(20));
            }
            child => break child.expect("run the program"),
        }
    };
    while child.try_wait().expect("wait for the program").is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("did not end in {limit:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(child.wait_with_output().expect("read the output"))
}

fn show(value: &Value) -> String {
    match value {
        Value::Int(n) => n.to_string(),
        Value::Nat(n) => n.to_string(),
        Value::String(text) => text.to_string(),
        other => format!("{other:?}"),
    }
}

fn host_target() -> Option<TargetTriple> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(TargetTriple::Aarch64AppleDarwin)
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(TargetTriple::Aarch64UnknownLinuxGnu)
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        Some(TargetTriple::X86_64UnknownLinuxGnu)
    } else {
        None
    }
}

fn assert_value(name: &str, modules: &[(&str, &str)], expected: &str) {
    for (way, actual) in Project::new(modules).results() {
        assert_eq!(actual.as_deref(), Ok(expected), "{name}: {way}");
    }
}

#[test]
fn adr0161_i1_examples() {
    let main = |text: &str| format!("{LOG}\npub main :: Int\nmain = {text}\n");
    let rows: Vec<(&str, String, &str)> = vec![
        ("the example", count("tick n -> resume (n + 1)"), "14"),
        ("a resumption that is not in tail position", count("tick n -> (resume n) + 1"), "14"),
        ("no resumption", count("tick n -> n + 40"), "41"),
        ("handled in a function", handled_in_a_function(""), "27"),
        ("handled in a public function", handled_in_a_function("pub "), "27"),
        (
            "two handlers in one function",
            main("handle (handle (perform tick 1 + perform say 2) with { return x -> x; tick n -> (resume n) + 1 }) with { return x -> x; say n -> resume (n * 10) }"),
            "22",
        ),
        ("operations with the same name", SAME_NAME.to_owned(), "112"),
        (
            "a clause that performs an outer operation",
            main("handle (handle (handle (perform tick 1 + perform say 2) with { return x -> x; say n -> (resume n) + 1 }) with { return x -> x; tick n -> resume (perform say n) }) with { return x -> x; say n -> resume (n * 10) }"),
            "13",
        ),
        (
            "a return clause that performs",
            main("handle (handle (perform tick 1) with { return x -> x + perform tick 1000; tick n -> (resume (n + 100)) + 1 }) with { return x -> x; tick n -> resume (n + 1) }"),
            "1103",
        ),
        (
            "two handlers of the same operation",
            format!(
                "{LOG}\nonce :: () -> <Count> Int\nonce _ = perform tick 1\n\npub main :: Int\nmain = handle (handle once () with {{ return x -> x; tick n -> (resume (n + 100)) + 1 }}) with {{ return x -> x; tick n -> resume (n + 1) }}\n"
            ),
            "102",
        ),
        (
            "a function that is an argument",
            "effect Note { note :: Int -> () }\n\nnoted :: Int -> <Note> Int\nnoted n = case perform note n of { () -> 0 }\n\ngo :: () -> <Note> Int\ngo _ = noted 1\n\nnotes :: (() -> <Note> Int) -> Int\nnotes action = handle action () with { return _ -> 0; note n -> n + 10 * resume () }\n\npub main :: Int\nmain = notes go\n".to_owned(),
            "1",
        ),
        (
            "a list that is an argument",
            "effect Count { tick :: Int -> Int }\n\nlen :: List Int -> Int\nlen [] = 0\nlen (_ : xs) = 1 + len xs\n\nbody :: () -> <Count> Int\nbody _ = 7 + perform tick 1\n\nrun :: List Int -> Int\nrun k = handle body () with { return x -> x + len k; tick n -> resume (n + 1) }\n\npub main :: Int\nmain = run [4, 5, 6]\n".to_owned(),
            "12",
        ),
    ];
    for (name, source, expected) in &rows {
        assert_value(name, &[("main", source)], expected);
    }
}

#[test]
fn adr0161_i1_i2_effects_with_the_same_name_in_two_modules() {
    // The effects have the same name, so the evaluator takes them for one effect.
    let library =
        "pub effect E { op :: Int -> Int }\n\npub ask :: Int -> <E> Int\nask n = perform E.op n\n";
    let main = "\
import package::library::{ask}

effect E { op :: Int -> Int }

around :: (Int -> <E> Int) -> Int
around f = handle (f 1 + perform E.op 2) with { return x -> x; E.op n -> (resume (n + 10)) + 100 }

pub main :: Int
main = around ask
";
    assert_value(
        "two modules",
        &[("library", library), ("main", main)],
        "223",
    );
}

/// The names of the operations in the module, from its text.
fn operation_names(module: &FrontendCoreModule) -> BTreeSet<String> {
    let text = format!("{module:#?}");
    let names = text.lines().filter_map(|line| {
        let name = line.trim_start().strip_prefix("op: \"")?;
        name.strip_suffix("\",").map(str::to_owned)
    });
    names.collect()
}

#[test]
fn adr0161_i2_i3_operation_names() {
    let names = |source: &str| {
        let bytes = compile_source_to_mcore_ir("main.emet", source, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()));
        operation_names(&FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir"))
    };
    assert_eq!(
        names(SAME_NAME),
        ["A.get", "B.get"].map(String::from).into()
    );
    assert_eq!(
        names(&count("tick n -> resume (n + 1)")),
        ["Count.tick".to_owned()].into()
    );

    let setting = || HostEffectSpec {
        name: "Setting".to_owned(),
        ops: vec![HostEffectOpSpec {
            op: "getNum".to_owned(),
            args: vec!["String".to_owned()],
            ret: "Int".to_owned(),
        }],
    };
    let host_names = |main: &str| {
        let engine = EmbedEngine::new().with_host_module(HostModuleSpec {
            module_name: "Golem".to_owned(),
            opaque_types: Vec::new(),
            functions: Vec::new(),
            effects: vec![setting()],
        });
        let options = EmbedCompileOptions {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmbedEmitKind::StaticLib,
            ..EmbedCompileOptions::default()
        };
        let bytes = engine
            .compile_memory_project(&Project::new(&[("main", main)]).files, &options)
            .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()))
            .mcore_ir;
        operation_names(&FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir"))
    };
    assert_eq!(
        host_names(
            "import Golem\n\npub run :: () -> <Setting> Int\nrun () = perform Setting.getNum \"k\"\n"
        ),
        ["getNum".to_owned()].into()
    );
    assert_eq!(
        host_names(
            "import Golem\neffect Local { getNum :: String -> Int }\n\npub run :: () -> <Setting> Int\nrun () = handle (perform Setting.getNum \"k\" + perform Local.getNum \"m\") with { return r -> r; Local.getNum _ -> (resume 5) + 1 }\n"
        ),
        ["Local.getNum", "getNum"].map(String::from).into()
    );
}

/// Builds the program to mcore-ir: the exit code, the file, and the messages.
fn build_mcore_ir(project: &Project, options: &[&str]) -> (i32, Vec<u8>, String) {
    let output = project.dir.join("out.mcor");
    let _ = fs::remove_file(&output);
    let mut args: Vec<String> = ["build", "--emit", "mcore-ir", "-o"]
        .iter()
        .chain(options)
        .map(|arg| (*arg).to_owned())
        .collect();
    args.insert(4, output.to_string_lossy().into_owned());
    args.push(
        project
            .dir
            .join("src/main.emet")
            .to_string_lossy()
            .into_owned(),
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = run_cli(&args, &mut stdout, &mut stderr);
    let bytes = fs::read(&output).unwrap_or_default();
    (code, bytes, String::from_utf8_lossy(&stderr).into_owned())
}

#[test]
fn adr0161_i4_programs_without_effects() {
    let source = "\
data Shape = Dot | Box Int Int

area :: Shape -> Int
area Dot = 0
area (Box w h) = w * h

total :: List Shape -> Int
total [] = 0
total (x : xs) = area x + total xs

twice :: (Int -> Int) -> Int -> Int
twice f x = f (f x)

pub main :: Int
main = twice (\\n -> n + 1) (total [Dot, Box 2 3, Box 4 5])
";
    let (code, bytes, messages) = build_mcore_ir(&Project::new(&[("main", source)]), &[]);
    assert_eq!(code, 0, "{messages}");
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0161/pure.mcor");
    let saved = fs::read(fixture).expect("read the saved mcore-ir");
    let decode = |bytes: &[u8]| FrontendCoreModule::from_binary_bytes(bytes).expect("decode");
    assert!(
        bytes == saved,
        "mcore-ir changed:\n{:#?}\nfrom:\n{:#?}",
        decode(&bytes),
        decode(&saved)
    );
}

#[test]
fn adr0161_i5_dump_mssa_keeps_the_archive() {
    let project = Project::new(&[("main", &count("tick n -> resume (n + 1)"))]);
    let (code, plain, _) = build_mcore_ir(&project, &[]);
    assert_eq!(code, 0);
    assert!(!plain.is_empty());
    let (code, dumped, messages) = build_mcore_ir(&project, &["--dump-mssa"]);
    assert_eq!(code, 0, "{messages}");
    assert_eq!(dumped, plain);
    let notes: Vec<&str> = messages
        .lines()
        .filter(|line| line.contains("--dump-mssa"))
        .collect();
    assert_eq!(notes.len(), 1, "{messages}");
    assert!(notes[0].contains("--emit exe") && notes[0].contains("--emit wasm"));
}

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("a small number")
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// The shapes that a random program can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Shape {
    NestedHandlers,
    SameOperationTwice,
    SameNameInTwoEffects,
    PerformInClause,
    PerformInReturn,
    EffectfulArgument,
    PureArgument,
    EffectfulMap,
    BranchInClause,
    ReusedInClause,
    ReusedInCase,
    ReusedInArgument,
}

const SHAPES: [Shape; 12] = [
    Shape::NestedHandlers,
    Shape::SameOperationTwice,
    Shape::SameNameInTwoEffects,
    Shape::PerformInClause,
    Shape::PerformInReturn,
    Shape::EffectfulArgument,
    Shape::PureArgument,
    Shape::EffectfulMap,
    Shape::BranchInClause,
    Shape::ReusedInClause,
    Shape::ReusedInCase,
    Shape::ReusedInArgument,
];

/// The effects that may be performed: `A`, `B`.
type Row = [bool; 2];
const EFFECTS: [&str; 2] = ["A", "B"];
const OPERATIONS: [[&str; 2]; 2] = [["a", "g"], ["b", "g"]];

struct Generator<'r> {
    rng: &'r mut Rng,
    prefix: String,
    reuse: bool,
    names: usize,
    /// The functions so far, with their effects.
    functions: Vec<(String, Row)>,
    performed: BTreeSet<(usize, usize)>,
    shapes: BTreeSet<Shape>,
}

/// Where an expression is.
#[derive(Clone)]
struct Place {
    row: Row,
    vars: Vec<String>,
    /// The effects of the handlers around the expression in its function.
    handled: Vec<usize>,
    depth: usize,
}

impl Place {
    fn deeper(&self, by: usize) -> Self {
        Self {
            depth: self.depth.saturating_sub(by),
            ..self.clone()
        }
    }

    fn with(&self, vars: &[&String]) -> Self {
        let mut place = self.clone();
        place.vars.extend(vars.iter().map(|var| (*var).clone()));
        place
    }
}

impl Generator<'_> {
    fn fresh(&mut self, place: &Place, shape: Shape) -> String {
        self.names += 1;
        let number = if self.reuse {
            self.names % 2
        } else {
            self.names
        };
        let name = format!("v{number}");
        if place.vars.contains(&name) {
            self.shapes.insert(shape);
        }
        name
    }

    fn literal(&mut self) -> String {
        format!("(i {})", self.rng.below(10))
    }

    fn expr(&mut self, place: &Place) -> String {
        let is_effectful = place.row.contains(&true);
        let mut kinds = vec!["literal", "var"];
        if place.depth > 0 {
            kinds.extend(["add", "add", "if", "case", "handle", "handle", "handle"]);
            kinds.extend(["argument", "argument", "pass", "map", "call", "call"]);
        }
        if is_effectful {
            kinds.extend(["perform"; 4]);
        }
        let next = place.deeper(1);
        match self.rng.pick(&kinds) {
            "var" if !place.vars.is_empty() => place.vars[self.rng.below(place.vars.len())].clone(),
            "add" => format!("({} + {})", self.expr(&next), self.expr(&next)),
            "if" => {
                let limit = self.rng.below(20);
                let (cond, yes, no) = (self.expr(&next), self.expr(&next), self.expr(&next));
                format!("(({cond} > {limit}) ? {yes} : {no})")
            }
            "case" => {
                let (x, y) = (self.expr(&next), self.expr(&next));
                let name = self.fresh(place, Shape::ReusedInCase);
                let other = format!("{name}q");
                let body = self.expr(&next.with(&[&name, &other]));
                format!("(case ({x}, {y}) of {{ ({name}, {other}) -> {body} }})")
            }
            "handle" => self.handle(place),
            "argument" => {
                let (helper, row) = self.helper(place);
                let name = self.fresh(place, Shape::ReusedInArgument);
                let body = self.expr(
                    &Place {
                        row,
                        ..next.clone()
                    }
                    .with(&[&name]),
                );
                self.shapes.insert(if body.contains("perform") {
                    Shape::EffectfulArgument
                } else {
                    Shape::PureArgument
                });
                format!("({helper} (\\{name} -> {body}) {})", self.expr(&next))
            }
            "pass" => {
                let (helper, row) = self.helper(place);
                match self.function(row) {
                    Some(function) => format!("({helper} {function} {})", self.expr(&next)),
                    None => self.expr(&next),
                }
            }
            "map" => {
                let name = self.fresh(place, Shape::ReusedInArgument);
                let body = self.expr(&next.with(&[&name]));
                if body.contains("perform") {
                    self.shapes.insert(Shape::EffectfulMap);
                }
                let (x, y) = (self.expr(&next), self.expr(&next));
                format!("(sum (map (\\{name} -> {body}) [{x}, {y}]))")
            }
            "call" => match self.function(place.row) {
                Some(function) => format!("({function} {})", self.expr(&next)),
                None => self.expr(&next),
            },
            "perform" => {
                let effects: Vec<usize> = (0..2).filter(|e| place.row[*e]).collect();
                let effect = self.rng.pick(&effects);
                let operation = self.rng.below(2);
                self.performed.insert((effect, operation));
                let argument = if place.depth > 0 {
                    self.expr(&next)
                } else {
                    self.literal()
                };
                let name = OPERATIONS[effect][operation];
                format!("(perform {}.{name} {argument})", EFFECTS[effect])
            }
            _ => self.literal(),
        }
    }

    /// A function that takes a function, and the effects that its argument may have.
    fn helper(&mut self, place: &Place) -> (&'static str, Row) {
        match self.rng.below(3) {
            0 => ("app", place.row),
            1 => ("lp", place.row),
            _ => ("hA", [true, place.row[1]]),
        }
    }

    /// A function whose effects are in `row`.
    fn function(&mut self, row: Row) -> Option<String> {
        let fits = |own: &Row| (0..2).all(|e| !own[e] || row[e]);
        let names: Vec<&String> = self
            .functions
            .iter()
            .filter(|(_, own)| fits(own))
            .map(|(name, _)| name)
            .collect();
        (!names.is_empty()).then(|| names[self.rng.below(names.len())].clone())
    }

    fn handle(&mut self, place: &Place) -> String {
        let next = place.deeper(1);
        let effect = self.rng.below(2);
        if !place.handled.is_empty() {
            self.shapes.insert(Shape::NestedHandlers);
        }
        if place.handled.contains(&effect) {
            self.shapes.insert(Shape::SameOperationTwice);
        }
        let mut inside = next.clone();
        inside.row[effect] = true;
        inside.handled.push(effect);
        let body = self.expr(&inside);
        let name = self.fresh(place, Shape::ReusedInClause);
        let returned = self.expr(&next.with(&[&name]));
        if returned.contains("perform") {
            self.shapes.insert(Shape::PerformInReturn);
        }
        let mut clauses = vec![format!("return {name} -> {returned}")];
        for operation in OPERATIONS[effect] {
            let name = self.fresh(place, Shape::ReusedInClause);
            let within = next.with(&[&name]);
            let (x, y) = (self.expr(&within), self.expr(&within));
            let clause = match self.rng.below(5) {
                0 | 1 => format!("resume {x}"),
                2 => format!("(resume {x}) + {y}"),
                3 => x,
                _ => {
                    self.shapes.insert(Shape::BranchInClause);
                    let (first, second) = (self.rng.below(5), 5 + self.rng.below(5));
                    let other = format!("{name}z");
                    let last = self.expr(&within.with(&[&other]));
                    format!(
                        "case {name} of {{ {first} -> resume {x}; {second} -> (resume {y}) + {name}; {other} -> {last} }}"
                    )
                }
            };
            if clause.contains("perform") {
                self.shapes.insert(Shape::PerformInClause);
            }
            clauses.push(format!(
                "{}.{operation} {name} -> {clause}",
                EFFECTS[effect]
            ));
        }
        format!("(handle {body} with {{ {} }})", clauses.join("; "))
    }

    /// The declarations of a program: each name, and its text without `pub`.
    fn program(&mut self) -> Vec<(String, String)> {
        let mut declarations = Vec::new();
        for number in 0..self.rng.below(4) {
            let row = [self.rng.below(3) > 0, self.rng.below(3) > 0];
            let place = Place {
                row,
                vars: vec!["x".to_owned()],
                handled: Vec::new(),
                depth: 3,
            };
            let body = self.expr(&place);
            let name = format!("{}f{number}", self.prefix);
            let effects: Vec<&str> = (0..2).filter(|e| row[*e]).map(|e| EFFECTS[e]).collect();
            let result = if effects.is_empty() {
                "Int".to_owned()
            } else {
                format!("<{} | e> Int", effects.join(", "))
            };
            let text = format!("{name} :: Int -> {result}\n{name} x = {body}\n");
            declarations.push((name.clone(), text));
            self.functions.push((name, row));
        }
        let place = Place {
            row: [true, true],
            vars: Vec::new(),
            handled: vec![0, 1],
            depth: 4,
        };
        let body = self.expr(&place);
        let name = self.prefix.clone();
        declarations.push((
            name.clone(),
            format!(
                "{name} :: Int\n{name} = handle (handle {body} with {{ return r -> r; A.a n -> resume (n + 3); A.g n -> (resume (n + 1)) + 20 }}) with {{ return r -> r; B.b n -> (resume (n + 1)) + 30; B.g n -> resume (n + 7) }}\n"
            ),
        ));
        if [(0, 1), (1, 1)]
            .iter()
            .all(|op| self.performed.contains(op))
        {
            self.shapes.insert(Shape::SameNameInTwoEffects);
        }
        declarations
    }
}

const HELPERS: [(&str, &str); 5] = [
    ("i", "i :: Int -> Int\ni x = x\n"),
    (
        "lp",
        "lp :: (Int -> <|e> Int) -> Int -> <|e> Int\nlp f x = lpn f 3 x\n",
    ),
    (
        "lpn",
        "lpn :: (Int -> <|e> Int) -> Int -> Int -> <|e> Int\nlpn f n x = (n <= 0) ? x : lpn f (n - 1) (f x)\n",
    ),
    (
        "app",
        "app :: (Int -> <|e> Int) -> Int -> <|e> Int\napp f x = f x + 1\n",
    ),
    (
        "hA",
        "hA :: (Int -> <A | e> Int) -> Int -> <|e> Int\nhA f x = handle f x with { return r -> r + 1; A.a n -> (resume (n + 2)) + 3; A.g n -> resume (n + 4) }\n",
    ),
];

const PROGRAMS: usize = 300;
/// The programs in one build.
const GROUP: usize = 25;

#[test]
fn adr0161_i1_random_programs() {
    let mut rng = Rng(161);
    let mut counts: BTreeMap<Shape, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    for group in 0..PROGRAMS / GROUP {
        // Half of the programs export all of their functions. A public function that nothing
        // calls cannot be built with an effect, so those programs have none.
        let is_public = group % 2 == 1;
        let mut declarations: Vec<(String, String)> = Vec::new();
        for number in 0..GROUP {
            let mut generator = Generator {
                rng: &mut rng,
                prefix: format!("p{number}"),
                reuse: number % 2 == 1,
                names: 0,
                functions: Vec::new(),
                performed: BTreeSet::new(),
                shapes: BTreeSet::new(),
            };
            declarations.extend(generator.program());
            for shape in generator.shapes {
                *counts.entry(shape).or_default() += 1;
            }
        }
        let values: Vec<String> = (0..GROUP).map(|n| format!("show p{n}")).collect();
        let mut source = format!(
            "pub main :: String\nmain = {}\n",
            values.join(" ++ \" \" ++ ")
        );
        let public = if is_public { "pub " } else { "" };
        let mut used = source.clone();
        for (name, text) in
            declarations
                .iter()
                .rev()
                .cloned()
                .chain(["hA", "app", "lp", "lpn", "i"].iter().map(|name| {
                    let helper = HELPERS.iter().find(|helper| helper.0 == *name);
                    ((*name).to_owned(), helper.expect("a helper").1.to_owned())
                }))
        {
            let calls = used
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == name);
            if calls || !is_public {
                used.push_str(&text);
                source = format!("{public}{text}\n{source}");
            }
        }
        source = format!(
            "{public}effect A {{ a :: Int -> Int; g :: Int -> Int }}\n{public}effect B {{ b :: Int -> Int; g :: Int -> Int }}\n\n{source}"
        );
        let results = Project::new(&[("main", &source)]).results();
        let expected = results[0].1.clone();
        let expected = expected.unwrap_or_else(|e| panic!("group {group}: {e}\n{source}"));
        assert_eq!(expected.split(' ').count(), GROUP);
        for (way, actual) in &results[1..] {
            match actual {
                Ok(actual) if *actual == expected => {}
                Ok(actual) => {
                    let pairs = expected.split(' ').zip(actual.split(' ')).enumerate();
                    for (number, (right, value)) in pairs.filter(|(_, (a, b))| a != b) {
                        let texts: Vec<&str> = declarations
                            .iter()
                            .filter(|(name, _)| {
                                name.split('f').next() == Some(&format!("p{number}"))
                            })
                            .map(|(_, text)| text.as_str())
                            .collect();
                        wrong.push(format!(
                            "group {group}, {way}: expected {right}, got {value}\n{}",
                            texts.join("\n")
                        ));
                    }
                }
                Err(message) => wrong.push(format!("group {group}, {way}: {message}")),
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for shape in SHAPES {
        let count = counts.get(&shape).copied().unwrap_or(0);
        assert!(count >= 10, "{shape:?} occurs in {count} programs");
    }
}
