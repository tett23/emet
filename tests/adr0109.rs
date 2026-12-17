use emet::compiler::{BuildConfig, CompileBoundary, compile_module_to_artifacts};
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;

fn compile_src(file: &str, src: &str, boundary: CompileBoundary) -> Result<Vec<u8>, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module(file, src, &mut bag).unwrap_or_else(|| {
        panic!("parse failed for {file}: {bag:?}");
    });
    if bag.has_errors(false) {
        panic!("parse diagnostics for {file}: {bag:?}");
    }
    let cfg = BuildConfig {
        boundary,
        ..BuildConfig::default()
    };
    compile_module_to_artifacts(file, src, &module, &cfg).map(|a| a.wasm)
}

#[test]
fn adr0109_i1_standard_mode_rejects_builtin_redeclarations() {
    let console_src =
        "pub effect Console {\n  print :: String -> Unit\n  readLine :: Unit -> String\n}\n";
    let err_console = compile_src("Console.emet", console_src, CompileBoundary::Standard)
        .expect_err("standard mode must reject Console redeclaration");
    assert!(
        err_console
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E04006"),
        "expected E04006, got: {:?}",
        err_console.resolve()
    );

    let either_src = "pub data Either a b = Left a | Right b\n";
    let err_either = compile_src("Either.emet", either_src, CompileBoundary::Standard)
        .expect_err("standard mode must reject Either redeclaration");
    assert!(
        err_either
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E02104"),
        "expected E02104, got: {:?}",
        err_either.resolve()
    );
}

#[test]
fn adr0109_i2_stdlib_self_allows_own_effect_and_ctors_only() {
    let console_src = include_str!("../stdlib/Console.emet");
    compile_src(
        "stdlib/Console.emet",
        console_src,
        CompileBoundary::StdlibSelf {
            self_module: "Console".to_owned(),
        },
    )
    .expect("stdlib/Console.emet must pass in StdlibSelf mode");

    let either_src = include_str!("../stdlib/Either.emet");
    compile_src(
        "stdlib/Either.emet",
        either_src,
        CompileBoundary::StdlibSelf {
            self_module: "Either".to_owned(),
        },
    )
    .expect("stdlib/Either.emet must pass in StdlibSelf mode");

    let foreign_effect_src = "pub effect File {\n  readFile :: String -> String\n}\n";
    let err_foreign = compile_src(
        "stdlib/Console.emet",
        foreign_effect_src,
        CompileBoundary::StdlibSelf {
            self_module: "Console".to_owned(),
        },
    )
    .expect_err("foreign protected host effect in Console.emet must fail");
    assert!(
        err_foreign
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E04006"),
        "expected E04006, got: {:?}",
        err_foreign.resolve()
    );

    let dup_console_src = concat!(
        "pub effect Console {\n  print :: String -> Unit\n  readLine :: Unit -> String\n}\n",
        "pub effect Console {\n  print :: String -> Unit\n  readLine :: Unit -> String\n}\n",
    );
    let err_dup = compile_src(
        "stdlib/Console.emet",
        dup_console_src,
        CompileBoundary::StdlibSelf {
            self_module: "Console".to_owned(),
        },
    )
    .expect_err("duplicate Console effect in same file must fail");
    assert!(
        err_dup
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E02104"),
        "expected E02104, got: {:?}",
        err_dup.resolve()
    );
}

#[test]
fn adr0109_i3_stdlib_self_registers_opaque_types() {
    for (file, self_module, src) in [
        (
            "stdlib/Array.emet",
            "Array",
            include_str!("../stdlib/Array.emet"),
        ),
        (
            "stdlib/IntMap.emet",
            "IntMap",
            include_str!("../stdlib/IntMap.emet"),
        ),
        ("stdlib/ST.emet", "ST", include_str!("../stdlib/ST.emet")),
    ] {
        compile_src(
            file,
            src,
            CompileBoundary::StdlibSelf {
                self_module: self_module.to_owned(),
            },
        )
        .unwrap_or_else(|bag| {
            panic!("{file} must pass in StdlibSelf mode without E02102: {bag:?}");
        });
    }
}

#[test]
fn adr0109_i4_closure_target_imports_transitive_std_funcs() {
    let src = include_str!("../stdlib/Contravariant.emet");
    let mut bag = DiagnosticBag::new();
    let module = parse_module("stdlib/Contravariant.emet", src, &mut bag)
        .expect("parse stdlib/Contravariant.emet");
    assert!(!bag.has_errors(false));

    let cfg = BuildConfig {
        boundary: CompileBoundary::StdlibSelf {
            self_module: "Contravariant".to_owned(),
        },
        ..BuildConfig::default()
    };
    let artifacts = compile_module_to_artifacts("stdlib/Contravariant.emet", src, &module, &cfg)
        .expect("Contravariant.emet must compile to Wasm");

    assert!(
        artifacts
            .core
            .funcs
            .iter()
            .any(|f| f.name == "Function.const"),
        "expected Function.const to be imported into CoreProgram.funcs"
    );
    assert!(!artifacts.wasm.is_empty(), "expected non-empty Wasm output");
}
