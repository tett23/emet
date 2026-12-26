//! Emet ADR 0177: reject unresolved operators without leaving calls to removed functions.

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{FrontendCoreModule, compile_source_to_mcore_ir};

const GENERIC: &str = "
g :: a -> a -> a
g x y = x + y

f :: a -> a -> a
f x y = g x y
";

const UNUSED_CALLER: &str = "
h :: a -> a
h x = f x x
";

const UNRELATED: &str = "
k :: Int -> Int
k x = x
";

fn lower(declarations: &str, main: &str) -> FrontendCoreModule {
    let source = format!("import std::Int\n{declarations}\npub main :: Int8\nmain = {main}\n");
    let bytes = compile_source_to_mcore_ir("main.emet", &source, &BuildConfig::default())
        .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir")
}

#[test]
fn adr0177_i1_i2_a1_unused_callers_are_removed() {
    for (declarations, retains_unrelated) in [
        (GENERIC.to_owned(), false),
        (format!("{GENERIC}{UNUSED_CALLER}"), false),
        (format!("{GENERIC}{UNUSED_CALLER}{UNRELATED}"), true),
    ] {
        let module = lower(&declarations, "f (Int.toInt8 100) (Int.toInt8 100)");
        let has = |name: &str| module.funcs.iter().any(|function| function.name == name);
        for name in ["f", "g", "h"] {
            assert!(!has(name), "unresolved function {name} remained");
        }
        for prefix in ["f__at_", "g__at_"] {
            assert!(
                module
                    .funcs
                    .iter()
                    .any(|function| function.name.starts_with(prefix)),
                "the Int8 version of {prefix} was removed"
            );
        }
        assert_eq!(has("k"), retains_unrelated);
    }

    let module = lower(UNRELATED, "Int.toInt8 (k 42)");
    assert!(module.funcs.iter().any(|function| function.name == "k"));
}
