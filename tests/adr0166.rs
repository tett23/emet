//! Emet ADR 0166: a test calls a function of its own `where` through a value
//! that was evaluated before the test ran.

use std::fs;
use std::process::Command;

const TOP_LEVEL: &str = "\
f :: Unit -> Nat
f () = 9

";

const TESTS: &str = "\
call :: ((Unit -> Nat), Nat) -> Unit -> Nat
call (g, _) () = g ()

snd2 :: ((Unit -> Nat), Nat) -> Nat
snd2 (_, n) = n

tests :: TestTree
tests = describe (snd2 pair == 1 ? \"g\" : \"h\") [it \"tuple\" check, it \"direct\" direct]
  where {
    k :: Nat
    k = 4
    f :: Unit -> Nat
    f () = k
    pair :: ((Unit -> Nat), Nat)
    pair = (f, 1)
    check :: Unit -> <Fail> Unit
    check () = assertEqual \"k\" 4 (call pair ())
    direct :: Unit -> <Fail> Unit
    direct () = assertEqual \"k\" 4 (f ())
  }
";

#[test]
fn adr0166_a1_emet_test() {
    let dir = std::env::temp_dir().join(format!("emet-adr0166-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for (name, top_level) in [("local", ""), ("top_level", TOP_LEVEL)] {
        let file = dir.join(format!("{name}.emet"));
        let imports = "import std::Test::Spec\nimport std::Test::Assert\n\n";
        fs::write(&file, format!("{imports}{top_level}{TESTS}")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_emet"))
            .arg("test")
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
