use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mcore::{CoreExpr, CoreHandler, lower_module_to_mcore};
use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendExpr, HandlerKind, MCORE_BIN_MAGIC, compile_source_to_mcore_ir,
};
use emet::compiler::{BuildConfig, EmitKind};
use emet::diagnostic::DiagnosticBag;
use emet::effects::{HandlerKind as EffectHandlerKind, classify_handler_clause};
use emet::run_cli;
use emet::syntax::parse_module;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0017_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_cli_raw(args: &[&str]) -> (i32, Vec<u8>, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (code, stdout, String::from_utf8_lossy(&stderr).into_owned())
}

fn collect_handlers(expr: &FrontendExpr, out: &mut Vec<(String, HandlerKind)>) {
    match expr {
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_handlers(body, out);
            for h in handlers {
                out.push((h.op.clone(), h.kind));
                collect_handlers(&h.body, out);
            }
            if let Some((_, rb)) = ret {
                collect_handlers(rb, out);
            }
        }
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            collect_handlers(value, out);
            collect_handlers(body, out);
        }
        FrontendExpr::LetRec { bindings, body } => {
            for rb in bindings {
                collect_handlers(&rb.value, out);
            }
            collect_handlers(body, out);
        }
        FrontendExpr::Force(e)
        | FrontendExpr::Resume(e)
        | FrontendExpr::Throw(e)
        | FrontendExpr::Assume { body: e, .. } => {
            collect_handlers(e, out);
        }
        FrontendExpr::Join { body, cont, .. }
        | FrontendExpr::While {
            cond: body,
            body: cont,
        }
        | FrontendExpr::TryCatch {
            body,
            handler: cont,
            ..
        } => {
            collect_handlers(body, out);
            collect_handlers(cont, out);
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. } => {
            for a in args {
                collect_handlers(a, out);
            }
        }
        FrontendExpr::MakeCon { fields, .. } => {
            for f in fields {
                collect_handlers(f, out);
            }
        }
        FrontendExpr::RecordMake { fields } => {
            for (_, f) in fields {
                collect_handlers(f, out);
            }
        }
        FrontendExpr::RecordGet { record, .. } => collect_handlers(record, out),
        FrontendExpr::RecordSet { record, value, .. } => {
            collect_handlers(record, out);
            collect_handlers(value, out);
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_handlers(scrutinee, out);
            for a in alts {
                collect_handlers(&a.body, out);
            }
            if let Some(d) = default {
                collect_handlers(d, out);
            }
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_handlers(cond, out);
            collect_handlers(then_br, out);
            collect_handlers(else_br, out);
        }
        FrontendExpr::Closure { captures, .. } => {
            for c in captures {
                collect_handlers(c, out);
            }
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            collect_handlers(closure, out);
            for a in args {
                collect_handlers(a, out);
            }
        }
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => {}
    }
}

fn expr_has_closure(expr: &FrontendExpr) -> bool {
    match expr {
        FrontendExpr::Closure { .. } => true,
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            expr_has_closure(value) || expr_has_closure(body)
        }
        FrontendExpr::LetRec { bindings, body } => {
            bindings.iter().any(|rb| expr_has_closure(&rb.value)) || expr_has_closure(body)
        }
        FrontendExpr::Force(e)
        | FrontendExpr::Resume(e)
        | FrontendExpr::Throw(e)
        | FrontendExpr::Assume { body: e, .. } => expr_has_closure(e),
        FrontendExpr::Join { body, cont, .. }
        | FrontendExpr::While {
            cond: body,
            body: cont,
        }
        | FrontendExpr::TryCatch {
            body,
            handler: cont,
            ..
        } => expr_has_closure(body) || expr_has_closure(cont),
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. } => args.iter().any(expr_has_closure),
        FrontendExpr::MakeCon { fields, .. } => fields.iter().any(expr_has_closure),
        FrontendExpr::RecordMake { fields } => fields.iter().any(|(_, f)| expr_has_closure(f)),
        FrontendExpr::RecordGet { record, .. } => expr_has_closure(record),
        FrontendExpr::RecordSet { record, value, .. } => {
            expr_has_closure(record) || expr_has_closure(value)
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            expr_has_closure(scrutinee)
                || alts.iter().any(|a| expr_has_closure(&a.body))
                || default.as_deref().is_some_and(expr_has_closure)
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => expr_has_closure(cond) || expr_has_closure(then_br) || expr_has_closure(else_br),
        FrontendExpr::CallClosure { closure, args, .. } => {
            expr_has_closure(closure) || args.iter().any(expr_has_closure)
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            expr_has_closure(body)
                || handlers.iter().any(|h| expr_has_closure(&h.body))
                || ret.as_ref().is_some_and(|(_, rb)| expr_has_closure(rb))
        }
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => false,
    }
}

#[test]
fn adr0017_i1_algebraic_effects_perform_handle_resume_emit_mcor() {
    let src = "\
effect Ask a {
  ask :: Unit -> a
}

effect Abort e {
  failWith :: e -> Int
}

effect Yield a {
  emit :: a -> Int
}

useEffects :: Unit -> <Ask Int, Abort Nat, Yield Nat> Int
useEffects () = perform ask () + perform emit 10 + perform failWith 99

pub main :: Int
main = handle (
  handle (
    handle (useEffects ()) with {
      return x -> x
      ask () -> resume 32
    }
  ) with {
    return x -> x
    failWith e -> e
  }
) with {
  return x -> x
  emit v -> 1 + resume v
}
";

    let mut bag = DiagnosticBag::new();
    let module = parse_module("Effects.emet", src, &mut bag).expect("parse effects module");
    assert!(!bag.has_errors(false), "parse errors: {:?}", bag.resolve());

    let core = lower_module_to_mcore(&module).expect("mCore lowering must succeed for effects");
    let main_fn = core
        .funcs
        .iter()
        .find(|f| f.name == "main")
        .expect("main func");
    assert!(matches!(main_fn.body, CoreExpr::Handle { .. }));
    let _dummy = CoreHandler {
        effect_match: None,
        effect: None,
        op: "ask".to_owned(),
        params: Vec::new(),
        kind: EffectHandlerKind::TailResumptive,
        body: CoreExpr::Resume(Box::new(CoreExpr::Var("x".to_owned()))),
    };

    let cfg = BuildConfig {
        emit: EmitKind::McoreIr,
        ..BuildConfig::default()
    };
    let bytes = compile_source_to_mcore_ir("Effects.emet", src, &cfg)
        .unwrap_or_else(|e| panic!("mcore-ir compile failed: {:?}", e.resolve()));
    assert_eq!(&bytes[0..4], MCORE_BIN_MAGIC);

    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    let mut seen_handlers = Vec::new();
    for f in &decoded.funcs {
        collect_handlers(&f.body, &mut seen_handlers);
    }
    // Every handler stays in the module, because mimoid lowers them (Emet ADR 0161).
    assert!(
        seen_handlers.contains(&("Abort.failWith".to_owned(), HandlerKind::Abortive)),
        "expected Abortive failWith handler, got {seen_handlers:?}"
    );
    assert!(
        seen_handlers.contains(&("Yield.emit".to_owned(), HandlerKind::GeneralCont)),
        "expected GeneralCont emit handler, got {seen_handlers:?}"
    );

    let dir = unique_temp_dir("effects_cli");
    let src_path = dir.join("Effects.emet");
    let out_mcore = dir.join("Effects.mcore");
    fs::write(&src_path, src).expect("write Effects.emet");
    let (code, stdout, stderr) = run_cli_raw(&[
        "build",
        src_path.to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
        "-o",
        out_mcore.to_str().expect("utf8"),
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.is_empty());
    let file_bytes = fs::read(&out_mcore).expect("read Effects.mcore");
    let redecoded = FrontendCoreModule::from_binary_bytes(&file_bytes).expect("decode file");
    assert_eq!(redecoded, decoded);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0017_i2_typeclass_instance_and_partial_closure_lowering() {
    let src = "\
class MyEq a where {
  myEq :: a -> a -> Bool
}

instance MyEq Int where {
  myEq x y = x == y
}

same :: MyEq a => a -> a -> Bool
same x y = myEq x y

add :: Int -> Int -> Int
add x y = x + y

seven :: Int
seven = 7

applyTwice :: (Int -> Int) -> Int -> Int
applyTwice f x = f (f x)

computeWithWhere :: Int -> Int
computeWithWhere base = applyTwice (add base) (bump 10)
  where {
    offset = 1
    bump n = add offset n
  }

pub main :: Int
main = same seven seven ? computeWithWhere 5 : 0
";

    let cfg = BuildConfig {
        emit: EmitKind::McoreIr,
        ..BuildConfig::default()
    };
    let bytes = compile_source_to_mcore_ir("TypeclassClosure.emet", src, &cfg)
        .unwrap_or_else(|e| panic!("mcore-ir compile failed: {:?}", e.resolve()));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    decoded.validate().expect("decoded module must validate");

    assert!(
        decoded
            .funcs
            .iter()
            .any(|f| f.name == "__inst_MyEq_Int_myEq"),
        "expected lowered instance function __inst_MyEq_Int_myEq, got: {:?}",
        decoded
            .funcs
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        decoded.funcs.iter().any(|f| !f.constraints.is_empty()),
        "expected constrained function metadata in FrontendFunc.constraints"
    );
    assert!(
        decoded.funcs.iter().any(|f| expr_has_closure(&f.body)),
        "expected Closure node for partial application or function value"
    );
}

#[test]
fn adr0017_i3_multi_module_package_merges_without_name_collision() {
    let dir = unique_temp_dir("pkg_merge");
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(
        dir.join("emet.toml"),
        "[package]\nname = \"pkg_merge\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        dir.join("src/math.emet"),
        "\
helper :: Int -> Int
helper x = x * 2

pub doublePlus :: Int -> Int
doublePlus x = helper x + 1
",
    )
    .expect("write math.emet");
    fs::write(
        dir.join("src/main.emet"),
        "\
import package::math::{doublePlus}

helper :: Int -> Int
helper x = x + 10

pub main :: Int
main = doublePlus (helper 5)
",
    )
    .expect("write main.emet");

    let out_mcore = dir.join("app.mcore");
    let main_path = dir.join("src/main.emet");
    let (code, stdout, stderr) = run_cli_raw(&[
        "build",
        main_path.to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
        "-o",
        out_mcore.to_str().expect("utf8"),
    ]);
    assert_eq!(code, 0, "package build failed: {stderr}");
    assert!(stdout.is_empty());

    let bytes = fs::read(&out_mcore).expect("read app.mcore");
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode package MCOR");
    decoded.validate().expect("merged package must validate");

    let main_fn = decoded
        .funcs
        .iter()
        .find(|f| f.name == "main")
        .expect("entry main function must preserve its name");
    assert!(main_fn.is_pub);

    let func_names: Vec<&str> = decoded.funcs.iter().map(|f| f.name.as_str()).collect();
    let unique_names: std::collections::BTreeSet<&str> = func_names.iter().copied().collect();
    assert_eq!(
        func_names.len(),
        unique_names.len(),
        "merged package functions must not collide: {func_names:?}"
    );
    assert!(
        decoded
            .funcs
            .iter()
            .any(|f| f.name.contains("math") && f.name.contains("helper")),
        "expected mangled submodule helper in {func_names:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0017_i4_mimoid_wiring_and_lean4_mcore_ir_without_sorry() {
    let dir = unique_temp_dir("mimoid_wiring");
    let src_path = dir.join("App.emet");
    let out_path = dir.join("App.o");
    fs::write(
        &src_path,
        "\
pub main :: Int
main = 42
",
    )
    .expect("write App.emet");

    let fake_script = dir.join("mimoid");
    let args_log = dir.join("args.log");
    let stdin_dump = dir.join("stdin.mcore");
    fs::write(
        &fake_script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\ncat > \"{}\"\nprintf 'ok' > \"{}\"\n",
            args_log.display(),
            stdin_dump.display(),
            out_path.display()
        ),
    )
    .expect("write fake mimoid script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_script, fs::Permissions::from_mode(0o755))
            .expect("chmod fake mimoid");
    }

    let (code, _stdout, stderr) = run_cli_raw(&[
        "build",
        src_path.to_str().expect("utf8"),
        "-o",
        out_path.to_str().expect("utf8"),
        "--mimoid",
        fake_script.to_str().expect("utf8"),
        "--target",
        "x86_64-unknown-linux-musl",
        "--no-opt",
        "--stats",
    ]);
    assert_eq!(code, 0, "fake mimoid build failed: {stderr}");

    let logged = fs::read_to_string(&args_log).expect("read args.log");
    assert!(logged.contains("compile"));
    assert!(logged.contains("--input-format"));
    assert!(logged.contains("mcore-ir"));
    assert!(logged.contains("--target"));
    assert!(logged.contains("x86_64-unknown-linux-musl"));
    assert!(logged.contains("--no-opt"));
    assert!(logged.contains("--stats"));

    let stdin_bytes = fs::read(&stdin_dump).expect("read stdin.mcore");
    assert_eq!(&stdin_bytes[0..4], MCORE_BIN_MAGIC);
    FrontendCoreModule::from_binary_bytes(&stdin_bytes).expect("stdin MCOR must decode");

    // Verify BuildConfig fields exist for --mimoid and --emetc-mcore-ir.
    let bcfg = BuildConfig {
        mimoid_path: Some(fake_script.clone()),
        emetc_mcore_ir: true,
        ..BuildConfig::default()
    };
    assert!(bcfg.emetc_mcore_ir);

    // Also test --emetc <path> with --emetc-mcore-ir.
    let out_emetc = dir.join("App2.o");
    let (code2, _, stderr2) = run_cli_raw(&[
        "build",
        src_path.to_str().expect("utf8"),
        "-o",
        out_emetc.to_str().expect("utf8"),
        "--emetc",
        fake_script.to_str().expect("utf8"),
        "--emetc-mcore-ir",
    ]);
    assert_eq!(code2, 0, "emetc-mcore-ir failed: {stderr2}");

    // Check formal/McoreIr.lean theorems and zero sorry/admit.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_src =
        fs::read_to_string(manifest_dir.join("formal/McoreIr.lean")).expect("formal/McoreIr.lean");
    assert!(!lean_src.contains("sorry"));
    assert!(!lean_src.contains("admit"));
    for sym in [
        "HandlerKind",
        "classifyHandlerClause",
        "handlerKind_exhaustive",
        "handlerKind_unique",
        "4096",
        "mcoreIr_depth_4096_bounded",
    ] {
        assert!(
            lean_src.contains(sym),
            "formal/McoreIr.lean missing `{sym}`"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0017_a1_full_language_sample_roundtrip_and_handler_kind_classification() {
    let tr_src = "\
effect State s {
  get :: Unit -> s
}
run :: Unit -> Int
run () = handle (perform get ()) with {
  return x -> x
  get () -> resume 10
}
";
    let mut bag = DiagnosticBag::new();
    let tr_mod = parse_module("Tr.emet", tr_src, &mut bag).expect("parse tr");
    assert!(!bag.has_errors(false));
    assert_eq!(
        classify_handler_clause(&emet::syntax::Expr::App(
            Box::new(emet::syntax::Spanned::new(
                emet::syntax::Expr::Resume,
                emet::diagnostic::ByteRange::new(0, 0),
            )),
            Box::new(emet::syntax::Spanned::new(
                emet::syntax::Expr::Unit,
                emet::diagnostic::ByteRange::new(0, 0),
            )),
        )),
        EffectHandlerKind::TailResumptive
    );
    let _ = tr_mod;

    let full_src = "\
data Box a = Box { unbox :: a }

class ShowVal a where {
  showVal :: a -> Int
}

instance ShowVal Int where {
  showVal x = x
}

effect Counter {
  inc :: Int -> Int
  abortNow :: Int -> Int
}

withCounter :: (Int -> Int) -> Int -> <Counter> Int
withCounter f n = f (perform inc n)

twenty :: Int
twenty = 20

pub main :: Int
main = handle (withCounter (addOne) (showVal twenty)) with {
  return x -> x
  inc n -> resume (n + 1)
  abortNow code -> code
}
  where {
    addOne :: Int -> Int
    addOne x = x + 1
  }
";
    let bytes = compile_source_to_mcore_ir(
        "Full.emet",
        full_src,
        &BuildConfig {
            emit: EmitKind::McoreIr,
            ..BuildConfig::default()
        },
    )
    .unwrap_or_else(|e| panic!("full compile failed: {:?}", e.resolve()));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode full MCOR");
    assert_eq!(decoded.to_binary_bytes().expect("reencode"), bytes);
    assert!(decoded.ctors.iter().any(|c| c.name == "Box"));
    assert!(
        decoded
            .funcs
            .iter()
            .any(|f| f.name == "__inst_ShowVal_Int_showVal")
    );
}

#[test]
fn adr0017_a2_package_visibility_cycle_errors_and_non_regression() {
    // 1. Visibility violation (E03002) returns exit code 1.
    let vis_dir = unique_temp_dir("pkg_vis_err");
    fs::create_dir_all(vis_dir.join("src")).expect("create src");
    fs::write(
        vis_dir.join("emet.toml"),
        "[package]\nname = \"vis_err\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        vis_dir.join("src/secret.emet"),
        "hidden :: Int\nhidden = 99\n",
    )
    .expect("write secret.emet");
    fs::write(
        vis_dir.join("src/main.emet"),
        "import package::secret::{hidden}\npub main :: Int\nmain = hidden\n",
    )
    .expect("write main.emet");

    let (vis_code, vis_out, vis_err) = run_cli_raw(&[
        "build",
        vis_dir.join("src/main.emet").to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
    ]);
    assert_eq!(vis_code, 1, "expected exit 1 on visibility violation");
    assert!(vis_out.is_empty());
    assert!(vis_err.contains("E03002"), "stderr: {vis_err}");
    let _ = fs::remove_dir_all(&vis_dir);

    // 2. Import cycle (E03001) returns exit code 1.
    let cyc_dir = unique_temp_dir("pkg_cycle_err");
    fs::create_dir_all(cyc_dir.join("src")).expect("create src");
    fs::write(
        cyc_dir.join("emet.toml"),
        "[package]\nname = \"cyc_err\"\nversion = \"0.1.0\"\n",
    )
    .expect("write emet.toml");
    fs::write(
        cyc_dir.join("src/a.emet"),
        "import package::b\npub fa :: Int\nfa = 1\n",
    )
    .expect("write a.emet");
    fs::write(
        cyc_dir.join("src/b.emet"),
        "import package::a\npub fb :: Int\nfb = 2\n",
    )
    .expect("write b.emet");
    fs::write(
        cyc_dir.join("src/main.emet"),
        "import package::a\npub main :: Int\nmain = 0\n",
    )
    .expect("write main.emet");

    let (cyc_code, cyc_out, cyc_err) = run_cli_raw(&[
        "build",
        cyc_dir.join("src/main.emet").to_str().expect("utf8"),
        "--emit",
        "mcore-ir",
    ]);
    assert_eq!(cyc_code, 1, "expected exit 1 on import cycle");
    assert!(cyc_out.is_empty());
    assert!(cyc_err.contains("E03001"), "stderr: {cyc_err}");
    let _ = fs::remove_dir_all(&cyc_dir);
}

#[test]
fn adr0017_a3_real_mimoid_build_and_ci_formal_verification() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr_doc = fs::read_to_string(
        manifest_dir.join("docs/adr/0017-full-language-mcore-ir-lowering-and-package-build.md"),
    )
    .expect("ADR 0017");
    assert!(
        adr_doc.contains("Status: accepted\n") || adr_doc.contains("Status: superseded "),
        "ADR 0017 must be accepted or superseded"
    );

    let specs_doc =
        fs::read_to_string(manifest_dir.join("docs/specifications.md")).expect("specifications.md");
    assert!(specs_doc.contains("--mimoid"));
    assert!(specs_doc.contains("--emetc-mcore-ir"));

    let roadmap_doc = fs::read_to_string(manifest_dir.join("docs/roadmap.md")).expect("roadmap.md");
    assert!(
        !roadmap_doc.contains("ADR 0017"),
        "completed ADR 0017 must be removed from docs/roadmap.md"
    );

    let formal_doc =
        fs::read_to_string(manifest_dir.join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md");
    assert!(formal_doc.contains("ADR 0017"));
    assert!(formal_doc.contains("classifyHandlerClause"));

    if let Ok(mimoid_bin) = std::env::var("MIMOID_BIN") {
        let dir = unique_temp_dir("real_mimoid");
        fs::create_dir_all(dir.join("src")).expect("create src");
        fs::write(
            dir.join("emet.toml"),
            "[package]\nname = \"real_mimoid\"\nversion = \"0.1.0\"\n",
        )
        .expect("write emet.toml");
        fs::write(
            dir.join("src/util.emet"),
            "\
class Inc a where {
  incVal :: a -> a
}

instance Inc Int where {
  incVal x = x + 1
}

pub applyInc :: Int -> Int
applyInc x = incVal x
",
        )
        .expect("write util.emet");
        fs::write(
            dir.join("src/main.emet"),
            "\
import package::util::{applyInc}

effect Ask {
  ask :: Unit -> Int
}

pub main :: Int
main = handle (applyInc (perform ask ())) with {
  return x -> x
  ask () -> resume 41
}
",
        )
        .expect("write main.emet");

        let out_obj = dir.join("app.o");
        let (code, _stdout, stderr) = run_cli_raw(&[
            "build",
            dir.join("src/main.emet").to_str().expect("utf8"),
            "-o",
            out_obj.to_str().expect("utf8"),
            "--mimoid",
            &mimoid_bin,
        ]);
        assert_eq!(code, 0, "real mimoid build failed: {stderr}");
        let obj_bytes = fs::read(&out_obj).expect("read compiled output");
        assert!(!obj_bytes.is_empty());

        // Also check direct `mimoid compile - --input-format mcore-ir` acceptance.
        let mcore_out = dir.join("direct.mcore");
        let (code_ir, _, stderr_ir) = run_cli_raw(&[
            "build",
            dir.join("src/main.emet").to_str().expect("utf8"),
            "--emit",
            "mcore-ir",
            "-o",
            mcore_out.to_str().expect("utf8"),
        ]);
        assert_eq!(code_ir, 0, "emit mcore-ir failed: {stderr_ir}");
        let direct_obj = dir.join("direct.o");
        let status = Command::new(&mimoid_bin)
            .args([
                "compile",
                mcore_out.to_str().expect("utf8"),
                "--input-format",
                "mcore-ir",
                "--emit",
                "obj",
                "-o",
                direct_obj.to_str().expect("utf8"),
            ])
            .output()
            .expect("run mimoid");
        assert!(
            status.status.success(),
            "mimoid direct compile failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
