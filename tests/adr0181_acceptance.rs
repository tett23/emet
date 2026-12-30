use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::embed::{EmbedEngine, hover_at, lint_project};
use emet::run_cli;

const MANIFEST: &str = "[package]\nname = \"inferred_rows\"\nversion = \"0.1.0\"\n";
const MODULE: &str = "src/main.emet";

struct ProjectDir(PathBuf);

impl ProjectDir {
    fn create(files: &BTreeMap<String, String>) -> Self {
        let dir = Self(
            std::env::temp_dir().join(format!("emet-adr0181-acceptance-{}", std::process::id())),
        );
        fs::create_dir_all(dir.0.join("src")).expect("create project directory");
        for (file, contents) in files {
            fs::write(dir.0.join(file), contents).expect("write project file");
        }
        dir
    }
}

impl Drop for ProjectDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(subcommand: &str, options: &[&str], input: &Path) -> (i32, String) {
    let args = std::iter::once(subcommand)
        .chain(options.iter().copied())
        .chain(std::iter::once(input.to_str().expect("UTF-8 path")))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut stderr = Vec::new();
    let code = run_cli(&args, &mut Vec::new(), &mut stderr);
    (code, String::from_utf8_lossy(&stderr).into_owned())
}

#[test]
fn adr0181_a1_cli_and_ide_agree_on_resolved_body_rows() {
    let source = "\
effect Count { tick :: Unit -> Int }
pub forward :: Unit -> Int
forward () = perform tick ()
pub main :: Int
main = handle forward () with { tick () -> resume 7 }
";
    let mut files = BTreeMap::from([
        ("emet.toml".to_owned(), MANIFEST.to_owned()),
        (MODULE.to_owned(), source.to_owned()),
    ]);
    let project = ProjectDir::create(&files);
    let source_path = project.0.join(MODULE);
    let output_path = project.0.join("out.mcor");
    let output = output_path.to_str().expect("UTF-8 path");

    let (checked, message) = run("check", &[], &source_path);
    assert_eq!(checked, 0, "{message}");
    let (built, message) = run("build", &["--emit", "mcore-ir", "-o", output], &source_path);
    assert_eq!(built, 0, "{message}");
    assert!(
        fs::read(&output_path)
            .expect("read mcore-ir")
            .starts_with(b"MCOR")
    );

    let hover = hover_at(&files, MODULE, 1, 5).expect("hover over forward");
    assert!(hover.contents.contains("<Count>"), "{}", hover.contents);
    let (exports, diagnostics) = EmbedEngine::new().query_exports(&files, MODULE);
    assert!(
        !diagnostics.has_errors(false),
        "{:?}",
        diagnostics.resolve()
    );
    let forward = exports
        .iter()
        .find(|item| item.name == "forward")
        .expect("forward export");
    assert_eq!(forward.effects, ["Count"]);

    let unhandled = source.replace(
        "handle forward () with { tick () -> resume 7 }",
        "forward ()",
    );
    fs::write(&source_path, &unhandled).expect("replace entry point");
    files.insert(MODULE.to_owned(), unhandled);
    for (subcommand, options) in [
        ("check", &[][..]),
        ("build", &["--emit", "mcore-ir", "-o", output][..]),
    ] {
        let (code, message) = run(subcommand, options, &source_path);
        assert_eq!(code, 1, "{message}");
        assert!(message.contains("E04001"), "{message}");
    }
    let diagnostics = lint_project(&files);
    assert!(
        diagnostics
            .resolve()
            .iter()
            .any(|diagnostic| diagnostic.code().as_str() == "E04001"),
        "{:?}",
        diagnostics.resolve()
    );
}

#[test]
fn adr0181_a2_recursive_rows_and_partial_application_are_distinct() {
    let source = "\
effect Count { tick :: Int -> Int }
evenStep :: Int -> Int
evenStep 0 = perform tick 7
evenStep n = oddStep (n - 1)
oddStep :: Int -> Int
oddStep n = evenStep (n - 1)
deferred :: Int -> Unit -> Int
deferred n () = evenStep n
ignore :: (Unit -> <Count> Int) -> Int
ignore _ = 5
base :: Int
base = oddStep 1
pub main :: Int
main = ignore (deferred 0) + (handle base with { tick n -> resume n })
";
    let result = emet::eval::compile_and_eval(
        "main.emet",
        source,
        "main",
        vec![],
        &emet::eval::EvalConfig::default(),
    )
    .expect("the recursive effect escapes through the zero-argument binding only");
    assert_eq!(
        result.value,
        emet::eval::Value::Int(emet::numeric::BigInt::from_i64(12))
    );
}

#[test]
fn adr0181_i6_mcor_witness_roundtrip_preserves_operation_name() {
    use emet::compiler::mcore_ir::{
        EffectKeyArgExpr, EffectKeyExpr, EffectKeyMatchExpr, FrontendCoreModule, FrontendExpr,
        FrontendFunc, FrontendHandler, FrontendValType, HandlerKind, LiteralIdentity,
        MCORE_BIN_FLAG_EFFECT_KEYS_V2,
    };

    let arg = EffectKeyArgExpr::Type {
        origin: "stdlib".to_owned(),
        name: "List".to_owned(),
        args: vec![EffectKeyArgExpr::EvidenceParam(0)],
    };
    let effect = EffectKeyExpr {
        effect: "Tagged".to_owned(),
        args: vec![
            arg.clone(),
            EffectKeyArgExpr::Tuple(vec![
                EffectKeyArgExpr::Literal(LiteralIdentity::String("where".to_owned())),
                EffectKeyArgExpr::Literal(LiteralIdentity::Int("7".to_owned())),
            ]),
        ],
    };
    let operation = "Tagged.ask".to_owned();
    let module = FrontendCoreModule {
        schema_version: 2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "askAt".to_owned(),
            is_pub: false,
            params: vec!["$effect_witness:a".to_owned()],
            param_types: vec![FrontendValType::EffectWitness],
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: Default::default(),
            unique_params: Default::default(),
            assumes: Vec::new(),
            inline_hint: Default::default(),
            body: FrontendExpr::Handle {
                body: Box::new(FrontendExpr::Perform {
                    eff: Some("Tagged".to_owned()),
                    op: operation.clone(),
                    effect_key: Some(effect.clone()),
                    args: Vec::new(),
                }),
                handlers: vec![FrontendHandler {
                    op: operation,
                    effect_match: Some(EffectKeyMatchExpr::Exact(effect)),
                    params: Vec::new(),
                    kind: HandlerKind::Abortive,
                    body: FrontendExpr::Let {
                        name: "witness".to_owned(),
                        value: Box::new(FrontendExpr::MakeEffectWitness { arg }),
                        body: Box::new(FrontendExpr::IntLit(1)),
                        purity: None,
                    },
                }],
                ret: None,
            },
        }],
        origins: Vec::new(),
        cafs: Vec::new(),
    };
    let bytes = module.to_binary_bytes().expect("encode typed handler");
    assert_ne!(
        u16::from_le_bytes([bytes[6], bytes[7]]) & MCORE_BIN_FLAG_EFFECT_KEYS_V2,
        0
    );
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode typed handler");
    assert_eq!(decoded, module);
    assert_eq!(
        decoded
            .to_binary_bytes()
            .expect("encode roundtripped module"),
        bytes
    );
}

#[test]
fn adr0181_i6_public_entry_requires_concrete_effect_type_arguments() {
    use emet::embed::EmbedCompileOptions;

    let source = "\
pub effect Tagged tag { ask :: tag -> Int }
pub askOnce :: a -> <Tagged a> Int
askOnce tag = perform ask tag
pub main :: Int
main = 0
";
    let files = BTreeMap::from([
        ("emet.toml".to_owned(), MANIFEST.to_owned()),
        (MODULE.to_owned(), source.to_owned()),
    ]);
    let loaded = EmbedEngine::new()
        .load_memory_project(&files)
        .expect("the Emet declaration may export a polymorphic function");
    let result = loaded.compile(&EmbedCompileOptions {
        entry_exports: Some(vec!["askOnce".to_owned()]),
        ..EmbedCompileOptions::default()
    });
    let diagnostics = result.expect_err("public entry has no effect type arguments");
    assert!(
        diagnostics.resolve().iter().any(|diagnostic| {
            diagnostic.code().as_str() == "E09010"
                && diagnostic
                    .message()
                    .contains("requires effect type arguments")
        }),
        "{:?}",
        diagnostics.resolve()
    );
}
