#![cfg(feature = "haskell-import")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

const MANIFEST: &str = r#"
[package]
name = "adr0141"
version = "0.1.0"

[dependencies]
h = { path = "hs", lang = "haskell" }
"#;

fn host_target() -> TargetTriple {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        TargetTriple::Aarch64AppleDarwin
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        TargetTriple::Aarch64UnknownLinuxGnu
    } else if cfg!(all(target_os = "linux", target_env = "musl")) {
        TargetTriple::X86_64UnknownLinuxMusl
    } else if cfg!(all(target_os = "windows", target_env = "gnu")) {
        TargetTriple::X86_64PcWindowsGnu
    } else if cfg!(target_os = "windows") {
        TargetTriple::X86_64PcWindowsMsvc
    } else {
        TargetTriple::X86_64UnknownLinuxGnu
    }
}

/// A project in a temporary directory, removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(hs_files: &[(&str, &str)], main_emet: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emet_adr0141_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).expect("create src/");
        fs::create_dir_all(dir.join("hs")).expect("create hs/");
        fs::write(dir.join("emet.toml"), MANIFEST).expect("write emet.toml");
        fs::write(dir.join("src/main.emet"), main_emet).expect("write main.emet");
        for (name, src) in hs_files {
            fs::write(dir.join("hs").join(name), src).expect("write Haskell module");
        }
        Self(dir)
    }

    fn assert_checks(&self, label: &str) {
        let bag = check_project_dir(&self.0);
        assert!(!bag.has_errors(false), "{label}: {:#?}", bag.resolve());
    }

    fn build(&self, target: TargetTriple, emit: EmitKind, file: &str) -> PathBuf {
        let cfg = BuildConfig {
            target,
            emit,
            ..BuildConfig::default()
        };
        let art = compile_package_to_artifacts(&self.0, &cfg)
            .unwrap_or_else(|e| panic!("build {file}: {:#?}", e.resolve()));
        let path = self.0.join(file);
        fs::write(&path, &art.wasm).expect("write artifact");
        path
    }

    fn run_native(&self) -> String {
        let exe = self.build(host_target(), EmitKind::Exe, "out_exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("chmod +x");
        }
        stdout_of(Command::new(&exe))
    }

    fn run_wasm(&self) -> Option<String> {
        let bin = std::env::var_os("EMET_WASMTIME").unwrap_or_else(|| "wasmtime".into());
        let found = Command::new(&bin).arg("--version").output().is_ok();
        let wasm = self.build(TargetTriple::Wasm32WasiP1, EmitKind::Auto, "out.wasm");
        found.then(|| {
            let mut cmd = Command::new(&bin);
            cmd.arg("run").arg(&wasm);
            stdout_of(cmd)
        })
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout_of(mut cmd: Command) -> String {
    let out = cmd.output().expect("run artifact");
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Checks, builds, and runs the program on the native target and on wasm32-wasip1.
fn assert_runs(label: &str, hs_files: &[(&str, &str)], main_emet: &str, expected: &str) {
    let p = Project::new(hs_files, main_emet);
    p.assert_checks(label);
    assert_eq!(p.run_native(), expected, "{label} (native)");
    if let Some(out) = p.run_wasm() {
        assert_eq!(out, expected, "{label} (wasm)");
    }
}

/// Checks that the program is rejected once, with `code`, on the line that has `at`.
fn assert_rejected(
    label: &str,
    hs: &str,
    main_emet: &str,
    code: &str,
    at: &str,
    message_parts: &[&str],
    help: Option<&str>,
) {
    let p = Project::new(&[("M.hs", hs)], main_emet);
    let bag = check_project_dir(&p.0);
    let diags = bag.resolve();
    let found: Vec<_> = diags.iter().filter(|d| d.code().as_str() == code).collect();
    assert_eq!(found.len(), 1, "{label}: {diags:#?}");
    let line = main_emet
        .lines()
        .position(|l| l.contains(at))
        .expect("marker line")
        + 1;
    assert_eq!(found[0].span().line, line, "{label}: {diags:#?}");
    for part in message_parts {
        assert!(
            found[0].message().contains(part),
            "{label}: `{part}` not in {}",
            found[0].message()
        );
    }
    assert_eq!(found[0].help(), help, "{label}");
}

const HELP_WRAPPER: &str = "export a wrapper with a concrete type from the Haskell module";
const HELP_FUNCTION: &str = "export a function with a concrete type from the Haskell module";

const SUM_E: &str = r"
ints :: Int -> List Int
ints n = [n, n + 1]

sumE :: List Int -> Int
sumE xs = case xs of {
  [] -> 0;
  h : t -> h + sumE t
}
";

const BOX_HS: &str = r"module M (Box(..), Pair(..), mk, unwrap, nest, total, first, ident) where
data Box a = Box a
data Pair a b = Pair { left :: a, right :: b }
mk :: Int -> Box [Int]
mk n = Box [n, n + 1]
unwrap :: Box [Int] -> Int
unwrap (Box xs) = sum xs
nest :: Int -> Box (Box [Int])
nest n = Box (Box [n, n * 2])
total :: Pair [Int] (Maybe (Box [Int])) -> Int
total (Pair xs m) = sum xs * 10 + maybe 0 unwrap m
first :: Box a -> a
first (Box x) = x
ident :: a -> a
ident x = x
";

#[test]
fn adr0141_i1_instantiated_data_fields_convert_both_ways() {
    let box_hs = [("M.hs", BOX_HS)];
    for (label, main_expr, expected) in [
        ("Haskell to Emet", "case mk 3 of { Box xs -> sumE xs }", "7"),
        ("Emet to Haskell", "unwrap (Box [3, 4])", "7"),
        (
            "nested box",
            "case nest 5 of { Box b -> case b of { Box xs -> sumE xs } }",
            "15",
        ),
        (
            "two parameters",
            "total (Pair (ints 1) (Just (Box (ints 4))))",
            "39",
        ),
        // A call chain between Haskell functions must not leave a Haskell value in a type
        // variable.
        ("type variable of a data type", "sumE (first (mk 3))", "7"),
        ("type variable to concrete", "unwrap (ident (mk 3))", "7"),
        (
            "concrete to type variable",
            "case ident (mk 3) of { Box xs -> sumE xs }",
            "7",
        ),
    ] {
        let main = format!(
            "import h::{{Box, Pair, mk, unwrap, nest, total, first, ident}}\n{SUM_E}\npub main :: Int\nmain = {main_expr}\n"
        );
        assert_runs(label, &box_hs, &main, expected);
    }

    // Two modules export different types of the same name.
    assert_runs(
        "same type name in two modules",
        &[
            (
                "A.hs",
                "module A (Shape(..), circle) where\ndata Shape = Circle [Int] | Dot\ncircle :: Int -> Shape\ncircle n = Circle [n, n]\n",
            ),
            (
                "B.hs",
                "module B (Shape(..), square) where\ndata Shape = Point | Square Int (Maybe Int)\nsquare :: Int -> Shape\nsquare n = Square n (Just 1)\n",
            ),
        ],
        &format!(
            r"import h::A::{{Circle, Dot, circle}}
import h::B::{{Square, Point, square}}
{SUM_E}
a :: Int
a = case circle 4 of {{ Circle xs -> sumE xs; Dot -> 0 }}

b :: Int
b = case square 9 of {{ Point -> 0; Square n m -> case m of {{ Nothing -> 0; Just k -> n + k }} }}

pub main :: Int
main = a * 100 + b
"
        ),
        "810",
    );

    // A type of a user module may reuse the name of a builtin type.
    assert_runs(
        "user type named like a builtin type",
        &[(
            "M.hs",
            "module M (Text(..), mk) where\ndata Text = Text [Int]\nmk :: Int -> Text\nmk n = Text [n, n]\n",
        )],
        &format!(
            "import h::{{mk}}\nimport h::M::{{Text}}\n{SUM_E}\npub main :: Int\nmain = case mk 4 of {{ Text xs -> sumE xs }}\n"
        ),
        "8",
    );
}

const TREE_HS: &str = r"module M (Tree(..), Rose(..), Forest(..), Strict(..), insert, total, same, skewL, skewR, upto, one, sumR, strict, sumS) where
data Tree = Leaf | Node Tree Int Tree
insert :: Int -> Tree -> Tree
insert n Leaf = Node Leaf n Leaf
insert n (Node l x r)
  | n < x = Node (insert n l) x r
  | otherwise = Node l x (insert n r)
total :: Tree -> Int
total Leaf = 0
total (Node l x r) = total l + x + total r
same :: Tree -> Tree
same t = t
skewL :: Int -> Tree
skewL n = if n == 0 then Leaf else Node (skewL (n - 1)) 1 Leaf
skewR :: Int -> Tree
skewR n = if n == 0 then Leaf else Node Leaf 1 (skewR (n - 1))
upto :: Int -> [Int]
upto n = [1 .. n]
data Rose a = Rose a (Forest a)
data Forest a = FNil | FCons (Rose a) (Forest a)
one :: Int -> Rose [Int]
one n = Rose [n] (FCons (Rose [5, 1] FNil) FNil)
sumR :: Rose [Int] -> Int
sumR (Rose xs f) = sum xs + sumF f
sumF :: Forest [Int] -> Int
sumF FNil = 0
sumF (FCons r f) = sumR r + sumF f
data Strict = End | Strict !Int !Strict
strict :: Int -> Strict
strict 0 = End
strict n = Strict n (strict (n - 1))
sumS :: Strict -> Int
sumS End = 0
sumS (Strict n s) = n + sumS s
";

const TREE_EMET: &str = r"import h::{Tree, Leaf, Node, Rose, Forest, FNil, FCons, Strict, End, insert, total, same, skewL, skewR, upto, one, sumR, strict, sumS}

size :: Tree -> Int
size t = case t of {
  Leaf -> 0;
  Node l _ r -> size l + 1 + size r
}

spineL :: Int -> Tree -> Int
spineL acc t = case t of { Leaf -> acc; Node l _ _ -> spineL (acc + 1) l }

spineR :: Int -> Tree -> Int
spineR acc t = case t of { Leaf -> acc; Node _ _ r -> spineR (acc + 1) r }

len :: Int -> List Int -> Int
len acc xs = case xs of { [] -> acc; _ : t -> len (acc + 1) t }

sumRE :: h::Rose (List Int) -> Int
sumRE r = case r of { Rose xs f -> sumE xs + sumFE f }

sumFE :: h::Forest (List Int) -> Int
sumFE f = case f of { FNil -> 0; FCons r g -> sumRE r + sumFE g }

sumSE :: Strict -> Int
sumSE s = case s of { End -> 0; Strict n t -> n + sumSE t }
";

#[test]
fn adr0141_i2_recursive_and_mutually_recursive_data_roundtrip() {
    for (label, main_expr, expected) in [
        ("leaf", "size (same Leaf)", "0"),
        ("one insert", "size (insert 3 Leaf)", "1"),
        ("Emet tree", "total (Node (Node Leaf 1 Leaf) 2 Leaf)", "3"),
        (
            "both ways",
            "total t * 100 + size t\n  where {\n    t = insert 3 (insert 1 (Node Leaf 2 Leaf))\n  }",
            "603",
        ),
        ("mutual recursion to Emet", "sumRE (one 2)", "8"),
        (
            "mutual recursion to Haskell",
            "sumR (Rose (ints 1) (FCons (Rose (ints 4) FNil) FNil))",
            "12",
        ),
        (
            "strict fields",
            "sumSE (strict 4) * 100 + sumS (Strict 5 (Strict 6 End))",
            "1011",
        ),
        ("deep right spine", "spineR 0 (skewR 100000)", "100000"),
        ("long list", "len 0 (upto 1000000)", "1000000"),
    ] {
        let main = format!("{TREE_EMET}\n{SUM_E}\npub main :: Int\nmain = {main_expr}\n");
        assert_runs(label, &[("M.hs", TREE_HS)], &main, expected);
    }

    // The wasm runtime frees a constructor by recursion on all fields but the last, so a tree
    // this deep on the left overflows its stack even without Haskell. Only native runs it.
    let main = format!("{TREE_EMET}\n{SUM_E}\npub main :: Int\nmain = spineL 0 (skewL 100000)\n");
    let p = Project::new(&[("M.hs", TREE_HS)], &main);
    p.assert_checks("deep left spine");
    assert_eq!(p.run_native(), "100000", "deep left spine (native)");
}

const REJECT_HS: &str = r"module M (same, inc, Nest(..), T(..), nest, applied, Flip(..), Flop(..), flipped) where
same :: Eq a => a -> a -> Bool
same x y = x == y
inc :: Int -> Int
inc n = n + 1
data Nest a = E | N a (Nest [a])
nest :: Int -> Nest Int
nest n = N n E
data T f = T (f Int)
applied :: Int -> T []
applied n = T [n]
data Flip a b = Flip a (Flop b a)
data Flop a b = Stop | Flop a (Flip b a)
flipped :: Int -> Flip Int Bool
flipped n = Flip n Stop
";

#[test]
fn adr0141_i3_reject_ineligible_types() {
    const CLASS: &str = "class constraint Eq a is not supported at the Emet boundary";
    const NEST: &str = "data type M.Nest recurses at a different type argument";
    const HKT: &str = "data type M.T takes a type constructor";
    let main = "\npub main :: Int\nmain = 1\n";
    for (label, import, name, reason) in [
        ("class constraint", "import h::{same}", "same", CLASS),
        ("nested recursion", "import h::{nest}", "nest", NEST),
        ("nested type", "import h::{Nest}", "Nest", NEST),
        ("type constructor", "import h::{applied}", "applied", HKT),
        (
            "swapped arguments",
            "import h::{flipped}",
            "flipped",
            "recurses at a different type argument",
        ),
    ] {
        assert_rejected(
            label,
            REJECT_HS,
            &format!("{import}\n{main}"),
            "E03006",
            "import",
            &[&format!("`{name}`"), reason],
            Some(HELP_WRAPPER),
        );
    }
    assert_rejected(
        "qualified reference",
        REJECT_HS,
        "import h\n\npub main :: Int\nmain = h.same 1 1 ? 1 : 0\n",
        "E03006",
        "h.same",
        &["same", CLASS],
        Some(HELP_WRAPPER),
    );
}

#[test]
fn adr0141_i4_unreferenced_ineligible_export_is_allowed() {
    let files = [("M.hs", REJECT_HS)];
    for import in ["import h::{inc}", "import h::*"] {
        assert_runs(
            import,
            &files,
            &format!("{import}\n\npub main :: Int\nmain = inc 41\n"),
            "42",
        );
    }
    assert_rejected(
        "wildcard import does not bring the name",
        REJECT_HS,
        "import h::*\n\npub main :: Int\nmain = same 1 1 ? 1 : 0\n",
        "E02102",
        "main = same",
        &["same"],
        None,
    );
}

#[test]
fn adr0141_i5_check_success_implies_wrapper_exists() {
    use emet::haskell_import::{collect_haskell_dep_sources, compile_haskell_deps};
    use emet::vfs::OsSourceProvider;
    use std::collections::{BTreeMap, BTreeSet};

    let p = Project::new(
        &[
            ("M.hs", REJECT_HS),
            ("Box.hs", &BOX_HS.replace("module M", "module Box")),
        ],
        "",
    );
    let sources =
        collect_haskell_dep_sources(&p.0, "h", "hs", &OsSourceProvider::new(), &BTreeMap::new())
            .expect("collect sources");
    let bundle = compile_haskell_deps(&BTreeMap::from([("h".to_owned(), sources)]), &[])
        .expect("compile Haskell modules");
    let funcs: BTreeSet<&str> = bundle
        .all_deps()
        .flat_map(|d| d.core.funcs.iter().map(|f| f.name.as_str()))
        .collect();
    let exports: Vec<_> = bundle.all_deps().flat_map(|d| &d.exports).collect();
    assert!(exports.iter().any(|e| e.name == "inc"));
    assert!(!exports.iter().any(|e| e.name == "same"));
    for e in exports {
        assert!(funcs.contains(e.wrapper_symbol.as_str()), "{}", e.name);
        assert!(funcs.contains(e.ret_wrapper_symbol.as_str()), "{}", e.name);
    }
}

const MAP_HS: &str = r"module M (Tags(..), mapOf, lists, sumLists, tags, countTags, elems, one, size, pick, Hidden, hide, hiddenInts) where
import qualified Data.Map as M
import qualified Data.Set as S
import qualified Data.Text as T
mapOf :: Int -> M.Map Int Int
mapOf n = M.fromList [(1, n), (2, n + 1)]
lists :: Int -> M.Map Int [Int]
lists n = M.fromList [(1, [n, 1]), (2, [2])]
sumLists :: M.Map Int [Int] -> Int
sumLists m = sum (map sum (M.elems m))
data Tags = Tags (S.Set T.Text) [Int]
tags :: Int -> Tags
tags n = Tags (S.fromList [T.pack (show n), T.pack (show (n + 1))]) [n]
countTags :: Tags -> Int
countTags (Tags s xs) = S.size s * 10 + sum xs
elems :: M.Map k a -> [a]
elems m = M.elems m
one :: k -> a -> M.Map k a
one k x = M.singleton k x
size :: M.Map k a -> Int
size m = M.size m
pick :: Int -> M.Map Int (M.Map Int Int)
pick n = M.singleton 1 (mapOf n)
data Hidden a = Hidden a
hide :: a -> Hidden a
hide x = Hidden x
hiddenInts :: Int -> Hidden [Int]
hiddenInts n = Hidden [n]
";

#[test]
fn adr0141_i6_opaque_contents_stay_in_haskell_form() {
    const IMPORT: &str = "import h::{Tags, mapOf, lists, sumLists, tags, countTags, elems, one, size, pick, hide, hiddenInts}";
    let files = [("M.hs", MAP_HS)];
    for (label, main_expr, expected) in [
        (
            "Map of lists between functions",
            "sumLists m\n  where {\n    m = lists 4\n  }",
            "7",
        ),
        (
            "opaque field",
            "case tags 7 of { Tags s xs -> countTags (Tags s (1 : xs)) }",
            "28",
        ),
        ("elems of Int", "sumE (elems (mapOf 4))", "9"),
        ("singleton of Int", "size (one 1 (2 + 3))", "1"),
        (
            "elems of an opaque type",
            "case elems (pick 4) of { [] -> 0; m : _ -> sumE (elems m) }",
            "9",
        ),
    ] {
        let main = format!("{IMPORT}\n{SUM_E}\npub main :: Int\nmain = {main_expr}\n");
        assert_runs(label, &files, &main, expected);
    }

    for (label, body, at, parts) in [
        (
            "elems of lists",
            "f :: Int -> Int\nf n = case elems (lists n) of { [] -> 0; xs : _ -> sumE xs }",
            "f n =",
            vec![
                "of elems is List Int here, but it is stored inside opaque Haskell type Data.Map.Map",
            ],
        ),
        (
            "singleton of a list",
            "f :: Int -> Int\nf n = case g n of { _ -> n }\n  where {\n    g k = one 1 [k]\n  }",
            "g k =",
            vec!["of one is List a here"],
        ),
        (
            "opaque type of the module",
            "f :: Int -> Int\nf n = case hide \"a\" of { _ -> n }",
            "f n =",
            vec!["of hide is", "opaque Haskell type M.Hidden"],
        ),
        (
            "type variable of a function",
            "f :: h::Hidden a -> a -> h::Hidden a\nf _ x = hide x",
            "f _ x =",
            vec!["of hide is a here"],
        ),
        (
            "local function without a signature",
            "f :: Int -> Int\nf n = case g [n] of { _ -> n }\n  where {\n    g x = hide x\n  }",
            "g x =",
            vec!["of hide is"],
        ),
    ] {
        assert_rejected(
            label,
            MAP_HS,
            &format!("{IMPORT}\n{SUM_E}\n{body}\n\npub main :: Int\nmain = 1\n"),
            "E03006",
            at,
            &parts,
            Some(HELP_FUNCTION),
        );
    }
}
