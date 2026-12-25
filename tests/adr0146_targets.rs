//! Emet ADR 0146: native code and WebAssembly calculate with `Float` and `Double` as the
//! evaluator does. A missing `wasmtime` fails the tests. `EMET_WASMTIME` can name another
//! executable.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{TargetTriple, run_build_cli};
use emet::diagnostic::{SourceMap, format_human};
use emet::embed::{
    EmbedCompileOptions, EmbedEmitKind, EmbedEngine, HostDispatchMode, HostEffectOpSpec,
    HostEffectSpec, HostModuleSpec,
};
use emet::eval::{EvalConfig, Value, compile_and_eval};

use wasmtime::wasmtime;

const WASM: &str = "wasm32-wasip1";

/// The targets that this host runs.
fn targets() -> Vec<&'static str> {
    let native = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else {
        None
    };
    native.into_iter().chain([WASM]).collect()
}

fn in_directory<T>(action: impl FnOnce(&Path) -> T) -> T {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("emet_adr0146_{}_{next}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let result = action(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Builds `src` in `dir`. The text of the errors when the build fails.
fn build(dir: &Path, src: &str, target: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write the source");
    let artifact = dir.join("main.out");
    let path = |path: &Path| path.to_str().expect("a UTF-8 path").to_owned();
    let args = [
        path(&input),
        "--emit".to_owned(),
        if target == WASM { "wasm" } else { "exe" }.to_owned(),
        "--target".to_owned(),
        target.to_owned(),
        "-o".to_owned(),
        path(&artifact),
    ];
    let mut stderr = Vec::new();
    match run_build_cli(&args, &mut Vec::new(), &mut stderr) {
        0 => Ok(artifact),
        _ => Err(String::from_utf8_lossy(&stderr).into_owned()),
    }
}

fn output(src: &str, target: &str) -> Output {
    in_directory(|dir| {
        let artifact = build(dir, src, target).unwrap_or_else(|e| panic!("{target}: {e}\n{src}"));
        let mut command = if target == WASM {
            let mut command = Command::new(wasmtime());
            command.arg("run").arg(artifact);
            command
        } else {
            Command::new(artifact)
        };
        command
            .stdin(Stdio::null())
            .output()
            .expect("run the program")
    })
}

/// What the program `src` prints.
fn printed(src: &str, target: &str) -> String {
    let output = output(src, target);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{target}: {stdout}{stderr}");
    stdout.trim_end_matches('\n').to_owned()
}

fn evaluated(src: &str) -> Value {
    compile_and_eval("main.emet", src, "main", Vec::new(), &EvalConfig::default())
        .unwrap_or_else(|bag| {
            let sources = SourceMap::new().with("main.emet", src);
            panic!("{}", format_human(&bag.resolve(), &sources, false))
        })
        .value
}

/// Checks that each target prints the lines of the `String` that the evaluator returns.
fn agree(src: &str) {
    let Value::String(expected) = evaluated(src) else {
        panic!("`main` is no `String`");
    };
    for target in targets() {
        let actual = printed(src, target);
        for (i, (actual, expected)) in actual.lines().zip(expected.lines()).enumerate() {
            assert_eq!(actual, expected, "line {i} on {target}");
        }
        assert_eq!(actual, expected, "{target}");
    }
}

#[test]
fn adr0146_i3_i4_i6_i7_functions_agree() {
    agree(include_str!("adr0146/functions.txt"));
}

#[test]
fn adr0146_i4_i6_structures_and_classes_agree() {
    agree(include_str!("adr0146/structures.txt"));
}

/// `show` and `read` for numbers with pseudorandom bits, and `decode` through `show`.
#[test]
fn adr0146_i5_random_numbers_agree() {
    let mut bits = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = || {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        bits
    };
    let (mut doubles, mut floats) = (Vec::new(), Vec::new());
    while doubles.len() < 150 {
        let x = f64::from_bits(next());
        // Every fourth number is subnormal.
        let x = if doubles.len() % 4 == 0 {
            f64::from_bits(x.to_bits() & 0x800f_ffff_ffff_ffff)
        } else {
            x
        };
        if x.is_finite() {
            doubles.push(format!("({x:e})"));
        }
    }
    while floats.len() < 150 {
        let x = f32::from_bits(next() as u32);
        let x = if floats.len() % 4 == 0 {
            f32::from_bits(x.to_bits() & 0x807f_ffff)
        } else {
            x
        };
        if x.is_finite() {
            floats.push(format!("({x:e})"));
        }
    }
    agree(&format!(
        "import std::Double
import std::Float
import std::List
import std::Read
import std::String

doubles :: List Double
doubles = [{}]

floats :: List Float
floats = [{}]

same :: Double -> Maybe Double -> String
same _ Nothing = \"no number\"
same x (Just y) = x == y ? \"\" : \"another number\"

sameFloat :: Float -> Maybe Float -> String
sameFloat _ Nothing = \"no number\"
sameFloat x (Just y) = x == y ? \"\" : \"another number\"

double :: Double -> String
double x = show x ++ same x (read (show x)) ++ \" \" ++ show (Float.double2Float x)

float :: Float -> String
float x = show x ++ sameFloat x (read (show x)) ++ \" \" ++ show (Double.float2Double x)

pub main :: String
main = String.join \"\\n\" (List.map double doubles) ++ String.join \"\\n\" (List.map float floats)
",
        doubles.join(", "),
        floats.join(", ")
    ));
}

#[test]
fn adr0146_i6_main_prints_a_number() {
    for (ty, expr, expected) in [
        ("Double", "Double.sqrt 2", "1.4142135623730951"),
        ("Float", "Float.sqrt 2", "1.4142135"),
        ("Double", "1e400", "Infinity"),
        ("Float", "0.1 + 0.2", "0.3"),
    ] {
        let src =
            format!("import std::Double\nimport std::Float\n\npub main :: {ty}\nmain = {expr}\n");
        for target in targets() {
            assert_eq!(
                printed(&src, target),
                expected,
                "{expr} :: {ty} on {target}"
            );
        }
    }
}

#[test]
fn adr0146_i6_a_list_without_an_end_fails() {
    for (ty, expr) in [
        ("Double", "Enum.enumFromThenTo x x 5"),
        ("Double", "Enum.enumFromTo x Double.infinity"),
        ("Float", "Enum.enumFromTo x 1.7e7"),
    ] {
        let src = format!(
            "import std::Double\nimport std::Enum\nimport std::List\n\nx :: {ty}\nx = 1\n\n\
             list :: List {ty}\nlist = {expr}\n\npub main :: Int\nmain = List.length list\n"
        );
        for target in targets() {
            let output = output(&src, target);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(70),
                "{expr} on {target}: {stderr}"
            );
            assert!(!stderr.is_empty(), "{expr} on {target}");
        }
    }
}

/// The errors have the places of the functions that need a rational number.
#[test]
fn adr0146_rational_numbers_are_rejected() {
    let src = "\
import std::Double
import std::Fractional
import std::Real

exact :: Double -> Rat
exact x = Real.toRational x

ratio :: Rat -> Double
ratio x = Double.fromRational x

real :: Rat -> Float
real x = Fractional.realToFrac x

whole :: Int -> Rat
whole n = Fractional.realToFrac n

refer :: a -> b -> c -> d -> Int
refer _ _ _ _ = 1

pub main :: Int
main = refer exact ratio real whole
";
    for target in targets() {
        let stderr = in_directory(|dir| build(dir, src, target).expect_err("the build stops"));
        for part in [
            "main.emet:6:11",
            "main.emet:9:11",
            "`Fractional.realToFrac` for `Float` is not supported on this target",
            "main.emet:12:10",
            // A function of ADR 0157 without a floating-point number.
            "error[E09008]: `Fractional.realToFrac` is not supported on this target",
            "main.emet:15:11",
        ] {
            assert!(stderr.contains(part), "{target}: no `{part}` in:\n{stderr}");
        }
        assert_eq!(stderr.matches("error[E09002]").count(), 3, "{stderr}");
        assert_eq!(stderr.matches("error[").count(), 4, "{stderr}");
    }
}

/// The library made from `src`, whose host effect `Echo` has a function for each type.
fn embed(src: &str, options: &EmbedCompileOptions) -> Vec<u8> {
    let host = HostModuleSpec {
        module_name: "Echo".to_owned(),
        opaque_types: Vec::new(),
        functions: Vec::new(),
        effects: vec![HostEffectSpec {
            name: "Echo".to_owned(),
            ops: [("float", "Float"), ("double", "Double")]
                .map(|(op, ty)| HostEffectOpSpec {
                    op: op.to_owned(),
                    args: vec![ty.to_owned()],
                    ret: ty.to_owned(),
                })
                .to_vec(),
        }],
    };
    let files = [
        (
            "emet.toml",
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
        ),
        ("src/main.emet", src),
    ]
    .map(|(name, text)| (name.to_owned(), text.to_owned()));
    EmbedEngine::new()
        .with_host_module(host)
        .compile_memory_project(&files.into(), options)
        .unwrap_or_else(|bag| panic!("{}", format_human(&bag.resolve(), &SourceMap::new(), false)))
        .artifact
}

const BOUNDARY: &str = "\
import Echo

pub narrow :: Float -> Float
narrow x = x

pub single :: Float -> <Echo> Float
single x = perform Echo.float x

pub half :: Double -> <Echo> Double
half x = perform Echo.double (x / 2)
";

/// A function of [`BOUNDARY`], an argument, and the result when the host gives `0.1` for
/// `float` and its argument for `double`.
const CALLS: [(&str, f64, f64); 3] = [
    ("narrow", 0.1, 0.1_f32 as f64),
    ("single", 1.5, 0.1_f32 as f64),
    ("half", 0.2, 0.1),
];

/// mimoid has the bits of a number as an `i64` in the functions of a wasm module.
#[test]
fn adr0146_i3_i6_wasm_host_boundary() {
    let options = EmbedCompileOptions {
        target: TargetTriple::Wasm32WasiP1,
        ..EmbedCompileOptions::default()
    };
    let wasm = embed(BOUNDARY, &options);
    in_directory(|dir| {
        let [module, echo] = ["main.wasm", "echo.wat"].map(|name| dir.join(name));
        std::fs::write(&module, wasm).expect("write the module");
        let tenth = format!("i64.const {}", 0.1_f64.to_bits().cast_signed());
        let functions = [("float", tenth.as_str()), ("double", "local.get 0")].map(|(op, body)| {
            format!("(func (export \"Echo_Echo_{op}\") (param i64) (result i64) {body})")
        });
        std::fs::write(&echo, format!("(module {})", functions.join(" "))).expect("write the host");
        for (function, argument, expected) in CALLS {
            let output = Command::new(wasmtime())
                .arg("run")
                .arg(format!("--preload=golem_host={}", echo.display()))
                .args(["--invoke", function])
                .arg(&module)
                .arg(argument.to_bits().to_string())
                .output()
                .expect("run wasmtime");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let result = stdout.trim().parse().map(f64::from_bits);
            assert_eq!(result, Ok(expected), "{function}: {stderr}");
        }
    });
}

/// The functions of a native library pass the bits of a number as an `int64_t`.
#[cfg(all(unix, not(target_env = "musl")))]
#[test]
fn adr0146_i3_i6_native_host_boundary() {
    let Some(target) = targets().into_iter().find(|target| *target != WASM) else {
        return;
    };
    let options = EmbedCompileOptions {
        target: TargetTriple::parse(target).expect("a target"),
        emit: EmbedEmitKind::StaticLib,
        host_dispatch: HostDispatchMode::DirectExtern,
        ..EmbedCompileOptions::default()
    };
    let library = embed(BOUNDARY, &options);
    let calls: Vec<String> = CALLS
        .iter()
        .map(|(function, argument, _)| {
            let bits = argument.to_bits();
            format!("  printf(\"%lld\\n\", (long long){function}({bits}));\n")
        })
        .collect();
    let main = format!(
        "#include <stdint.h>\n#include <stdio.h>\n\
         extern int64_t narrow(int64_t), single(int64_t), half(int64_t);\n\
         int64_t __mimoid_host_float(int64_t x) {{ return {}; }}\n\
         int64_t __mimoid_host_double(int64_t x) {{ return x; }}\n\
         int main(void) {{\n{}  return 0;\n}}\n",
        0.1_f64.to_bits(),
        calls.concat()
    );
    in_directory(|dir| {
        let [archive, source, program] = ["lib.a", "main.c", "main"].map(|name| dir.join(name));
        std::fs::write(&archive, library).expect("write the library");
        std::fs::write(&source, main).expect("write the C program");
        let status = Command::new("cc")
            .args([&source, &archive])
            .arg("-o")
            .arg(&program)
            .status()
            .expect("run cc");
        assert!(status.success(), "cc fails");
        let output = Command::new(program).output().expect("run the program");
        let results: Vec<f64> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| f64::from_bits(line.parse().expect("the bits of a number")))
            .collect();
        assert_eq!(
            results,
            CALLS.map(|(_, _, expected)| expected),
            "{output:?}"
        );
    });
}
