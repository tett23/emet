//! Emet ADR 0184: the exports of a program come with the public data types of the package,
//! and the structured types name the module that declares them.

use std::collections::{BTreeMap, BTreeSet};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::embed::{EmbedEngine, TypeStruct};
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_call_cbor, emet_engine_free,
    emet_engine_new, emet_ide_query_cbor, emet_load_memory_project, emet_program_exports_cbor,
    emet_program_free,
};
use emet::json::{JsonValue, parse_json, render_json};

const MAIN: &str = "src/main.emet";
const ONE: &str = "src/one.emet";

type Files = BTreeMap<String, String>;

fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn object(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// The files of a package whose entry is `entry`.
fn package(entry: &str, sources: &[(&str, &str)]) -> Files {
    let manifest = format!("[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"{entry}\"\n");
    std::iter::once(("emet.toml".to_owned(), manifest))
        .chain(
            sources
                .iter()
                .map(|(name, source)| ((*name).to_owned(), (*source).to_owned())),
        )
        .collect()
}

/// Adds the dependency `dep`, whose module `dep::shapes` declares `Square`.
fn with_dependency(mut files: Files) -> Files {
    files
        .get_mut("emet.toml")
        .expect("a manifest")
        .push_str("\n[dependencies]\ndep = { path = \"dep\" }\n");
    for (name, content) in [
        (
            "dep/emet.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
        ),
        ("dep/src/main.emet", "pub unit :: Unit\nunit = ()\n"),
        ("dep/src/shapes.emet", "pub data Square = Square Nat\n"),
    ] {
        files.insert(name.to_owned(), content.to_owned());
    }
    files
}

fn files_json(files: &Files) -> JsonValue {
    JsonValue::Object(files.iter().map(|(k, v)| (k.clone(), text(v))).collect())
}

/// The value of a response, whose buffer is released.
fn taken(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null());
    let value = parse_cbor(unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) });
    unsafe { emet_buffer_free(buf) };
    value.expect("a CBOR response")
}

struct Engine(*mut EmetEngine);

impl Engine {
    fn new() -> Self {
        Self(emet_engine_new())
    }

    fn load(&self, files: &Files) -> Program {
        let req = encode_cbor(&object(vec![("files", files_json(files))])).expect("encodes");
        let mut program = std::ptr::null_mut();
        let mut out = EmetBytes::empty();
        let rc = unsafe {
            emet_load_memory_project(
                self.0,
                req.as_ptr(),
                req.len(),
                &raw mut program,
                &raw mut out,
            )
        };
        if rc != 0 {
            panic!("{}", render_json(&taken(out)));
        }
        unsafe { emet_buffer_free(out) };
        Program(program)
    }

    /// The result of the `exports` query with `entries`.
    fn query(&self, mut entries: Vec<(&str, JsonValue)>) -> JsonValue {
        entries.push(("kind", text("exports")));
        let req = encode_cbor(&object(entries)).expect("encodes");
        let mut out = EmetBytes::empty();
        let rc = unsafe { emet_ide_query_cbor(self.0, req.as_ptr(), req.len(), &raw mut out) };
        assert_eq!(rc, 0);
        result(&taken(out))
    }

    fn query_file(&self, files: &Files, file: &str) -> JsonValue {
        self.query(vec![("files", files_json(files)), ("file", text(file))])
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { emet_engine_free(self.0) };
    }
}

struct Program(*mut EmetProgram);

impl Program {
    fn exports(&self) -> JsonValue {
        let mut out = EmetBytes::empty();
        let rc = unsafe { emet_program_exports_cbor(self.0, &raw mut out) };
        assert_eq!(rc, 0);
        result(&taken(out))
    }

    /// The `$data` that the constant `name` gives.
    fn data(&self, name: &str) -> JsonValue {
        let req = object(vec![
            ("fn", text(name)),
            ("args", JsonValue::Array(Vec::new())),
        ]);
        let req = encode_cbor(&req).expect("encodes");
        let mut out = EmetBytes::empty();
        let rc = unsafe { emet_call_cbor(self.0, req.as_ptr(), req.len(), &raw mut out) };
        let response = taken(out);
        assert_eq!(rc, 0, "{}", render_json(&response));
        response
            .get("value")
            .and_then(|value| value.get("$data"))
            .unwrap_or_else(|| panic!("a data value: {}", render_json(&response)))
            .clone()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        unsafe { emet_program_free(self.0) };
    }
}

fn result(response: &JsonValue) -> JsonValue {
    response.get("result").expect("a result").clone()
}

fn items<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    value
        .get(key)
        .and_then(JsonValue::as_array)
        .unwrap_or_else(|| panic!("an array `{key}`"))
}

fn string<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("a string `{key}`"))
}

/// The module and the name of each data type, in order.
fn listed(exports: &JsonValue) -> Vec<(&str, &str)> {
    items(exports, "data_types")
        .iter()
        .map(|t| (string(t, "module"), string(t, "name")))
        .collect()
}

fn data_type<'a>(exports: &'a JsonValue, module: &str, name: &str) -> &'a JsonValue {
    let mut found = items(exports, "data_types")
        .iter()
        .filter(|t| string(t, "module") == module && string(t, "name") == name);
    let first = found.next().unwrap_or_else(|| panic!("{module} {name}"));
    assert!(found.next().is_none(), "{module} {name} is listed once");
    first
}

fn export<'a>(exports: &'a JsonValue, name: &str) -> &'a JsonValue {
    items(exports, "exports")
        .iter()
        .find(|e| string(e, "name") == name)
        .unwrap_or_else(|| panic!("an export `{name}`"))
}

/// The `origin` of each type constructor inside `ty`, with the name.
fn origins(ty: &JsonValue, out: &mut Vec<(String, Option<String>)>) {
    match ty {
        JsonValue::Array(xs) => xs.iter().for_each(|x| origins(x, out)),
        JsonValue::Object(entries) => {
            if matches!(string(ty, "kind"), "con" | "qual_con") {
                let origin = ty.get("origin").expect("`origin` is always there");
                assert!(origin.is_null() || origin.as_str().is_some());
                out.push((
                    string(ty, "name").to_owned(),
                    origin.as_str().map(str::to_owned),
                ));
            } else {
                assert!(ty.get("origin").is_none());
            }
            for (key, value) in entries {
                if matches!(
                    key.as_str(),
                    "args" | "elem" | "elems" | "param" | "ret" | "head"
                ) {
                    origins(value, out);
                }
            }
        }
        _ => {}
    }
}

/// The type constructors in the signature of the function `name`, with their origins.
fn origins_of(exports: &JsonValue, name: &str) -> Vec<(String, Option<String>)> {
    let export = export(exports, name);
    let mut out = Vec::new();
    origins(export.get("params").expect("params"), &mut out);
    origins(export.get("return_type").expect("return type"), &mut out);
    out
}

fn from(name: &str, module: &str) -> (String, Option<String>) {
    (name.to_owned(), Some(module.to_owned()))
}

fn builtin(name: &str) -> (String, Option<String>) {
    (name.to_owned(), None)
}

fn json(source: &str) -> JsonValue {
    parse_json(source).expect("JSON")
}

/// `value` without the keys `dropped`, at any depth.
fn without(value: &JsonValue, dropped: &[&str]) -> JsonValue {
    match value {
        JsonValue::Array(xs) => JsonValue::Array(xs.iter().map(|x| without(x, dropped)).collect()),
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .iter()
                .filter(|(k, _)| !dropped.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), without(v, dropped)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The package that the tests of I1, I2 and I5 read.
fn mixed() -> Files {
    let main = "\
import dep::shapes::*
import \"./one.emet\"

pub data Shade = Dark | Tone Nat

data Hidden = Hidden

pub(package) data Inner a = Inner a (List a)

pub newtype Name = Name String

pub data Page = Page { pub title :: String, grade :: Grade, sizes :: List Nat }

pub data Term a where {
  TNat :: Nat -> Term Nat
  TPair :: Term a -> Term b -> Term (a, b)
}

pub dark :: Shade
dark = Dark

pub tone :: Shade
tone = Tone 3

pub(package) inner :: Inner Nat
inner = Inner 1 [2]

pub named :: Name
named = Name \"n\"

pub page :: Page
page = Page { title = \"t\", grade = Rated 2, sizes = [1, 2] }

pub term :: Term Nat
term = TNat 1

pub pair :: Term (Nat, Nat)
pair = TPair (TNat 1) (TNat 2)

pub plainly :: Grade
plainly = Plainly

pub rated :: Grade
rated = Rated 1

pub square :: Square
square = Square 1
";
    let one = "pub data Grade = Plainly | Rated Nat\n";
    with_dependency(package(MAIN, &[(MAIN, main), (ONE, one)]))
}

const GRADE: &str = r#"{
  "name": "Grade", "module": "package::one", "file": "src/one.emet",
  "visibility": "pub", "declaration_line": 1, "params": [],
  "constructors": [
    { "name": "Plainly", "fields": [],
      "result": { "kind": "con", "name": "Grade", "args": [], "origin": "package::one" } },
    { "name": "Rated",
      "fields": [ { "name": null, "visibility": null,
        "type": { "kind": "con", "name": "Nat", "args": [], "origin": null } } ],
      "result": { "kind": "con", "name": "Grade", "args": [], "origin": "package::one" } }
  ]
}"#;

#[test]
fn adr0184_i1_the_list_has_each_public_data_type_of_the_package() {
    let engine = Engine::new();
    let program = engine.load(&mixed());
    let exports = program.exports();
    assert_eq!(
        listed(&exports),
        [
            ("package", "Shade"),
            ("package", "Inner"),
            ("package", "Name"),
            ("package", "Page"),
            ("package", "Term"),
            ("package::one", "Grade"),
        ]
    );
    assert_eq!(data_type(&exports, "package::one", "Grade"), &json(GRADE));

    let inner = data_type(&exports, "package", "Inner");
    assert_eq!(string(inner, "visibility"), "pub(package)");
    assert_eq!(string(inner, "file"), MAIN);
    assert_eq!(
        inner.get("declaration_line").and_then(JsonValue::as_u64),
        Some(8)
    );
    assert_eq!(inner.get("params"), Some(&json(r#"["a"]"#)));
    assert_eq!(
        items(inner, "constructors")[0].get("fields"),
        Some(&json(
            r#"[{ "name": null, "visibility": null, "type": { "kind": "var", "name": "a" } },
                { "name": null, "visibility": null,
                  "type": { "kind": "list", "elem": { "kind": "var", "name": "a" } } }]"#
        ))
    );

    let name = data_type(&exports, "package", "Name");
    assert_eq!(items(&items(name, "constructors")[0], "fields").len(), 1);

    let page = data_type(&exports, "package", "Page");
    let fields: Vec<_> = items(&items(page, "constructors")[0], "fields")
        .iter()
        .map(|f| (string(f, "name"), string(f, "visibility")))
        .collect();
    assert_eq!(
        fields,
        [("title", "pub"), ("grade", "private"), ("sizes", "private")]
    );

    let term = data_type(&exports, "package", "Term");
    let results: Vec<_> = items(term, "constructors")
        .iter()
        .map(|c| {
            let result = c.get("result").expect("a result");
            (
                string(c, "name"),
                items(c, "fields").len(),
                items(result, "args"),
            )
        })
        .collect();
    let nat = json(r#"[{ "kind": "con", "name": "Nat", "args": [], "origin": null }]"#);
    let pair = json(
        r#"[{ "kind": "tuple",
              "elems": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }] }]"#,
    );
    assert_eq!(
        results,
        [
            ("TNat", 1, nat.as_array().expect("an array")),
            ("TPair", 2, pair.as_array().expect("an array")),
        ]
    );
}

#[test]
fn adr0184_i1_a_program_without_public_data_has_an_empty_list() {
    let engine = Engine::new();
    let main = "data Hidden = Hidden\npub one :: Nat\none = 1\n";
    let exports = engine.load(&package(MAIN, &[(MAIN, main)])).exports();
    assert_eq!(items(&exports, "data_types"), []);
}

#[test]
fn adr0184_i1_a_file_has_the_key_that_the_host_gave() {
    let engine = Engine::new();
    let main = "import \"./one.emet\"\npub grade :: Grade\ngrade = Grade\n";
    let one = "pub data Grade = Grade\n";
    let files = package(MAIN, &[(MAIN, main), ("./src/one.emet", one)]);
    for exports in [
        engine.load(&files).exports(),
        engine.query_file(&files, MAIN),
        engine.query(vec![
            ("files", files_json(&files)),
            ("file", text("./src/one.emet")),
            ("source", text(one)),
        ]),
    ] {
        let grade = data_type(&exports, "package::one", "Grade");
        assert_eq!(string(grade, "file"), "./src/one.emet");
    }
}

#[test]
fn adr0184_i1_an_error_keeps_the_declarations() {
    let engine = Engine::new();
    let main = "import \"./one.emet\"\ntype Alias = Grade\npub data Box = Box Alias\n";
    let one = "pub data Grade = Plainly | Rated Nat\n";
    let field_of = |exports: &JsonValue| {
        let constructor = &items(data_type(exports, "package", "Box"), "constructors")[0];
        let mut field = Vec::new();
        origins(
            items(constructor, "fields")[0].get("type").expect("a type"),
            &mut field,
        );
        field
    };
    let both = [("package", "Box"), ("package::one", "Grade")];

    let wrong_type = format!("{main}pub bad :: Nat\nbad = \"s\"\n");
    let exports = engine.query_file(&package(MAIN, &[(MAIN, &wrong_type), (ONE, one)]), ONE);
    assert!(!items(&exports, "diagnostics").is_empty());
    assert_eq!(listed(&exports), both);
    assert_eq!(data_type(&exports, "package::one", "Grade"), &json(GRADE));
    assert_eq!(field_of(&exports), [from("Grade", "package::one")]);

    // Nothing is checked, so the types come from the syntax with the aliases.
    let cycle = format!("{one}import \"./main.emet\"\n");
    let exports = engine.query_file(&package(MAIN, &[(MAIN, main), (ONE, &cycle)]), ONE);
    assert!(!items(&exports, "diagnostics").is_empty());
    assert_eq!(listed(&exports), both);
    assert_eq!(data_type(&exports, "package::one", "Grade"), &json(GRADE));
    assert_eq!(field_of(&exports), [builtin("Alias")]);
}

#[test]
fn adr0184_i3_a_type_can_have_the_name_of_a_standard_one() {
    let engine = Engine::new();
    let main = "pub data Maybe a = None | Some a\npub v :: Maybe Bool\nv = Some True\n";
    let program = engine.load(&package(MAIN, &[(MAIN, main)]));
    assert_eq!(string(&program.data("v"), "module"), "package");
    assert_eq!(
        origins_of(&program.exports(), "v"),
        [from("Maybe", "package"), builtin("Bool")]
    );
}

#[test]
fn adr0184_i2_returned_values_match_the_list() {
    let engine = Engine::new();
    let program = engine.load(&mixed());
    let exports = program.exports();
    let mut seen = BTreeSet::new();
    for name in [
        "dark", "tone", "inner", "named", "page", "term", "pair", "plainly", "rated",
    ] {
        let value = program.data(name);
        let listed = data_type(&exports, string(&value, "module"), string(&value, "type"));
        let constructors: Vec<_> = items(listed, "constructors")
            .iter()
            .filter(|c| string(c, "name") == string(&value, "ctor"))
            .collect();
        let [constructor] = constructors[..] else {
            panic!("one constructor for `{name}`");
        };
        let fields = items(constructor, "fields");
        assert_eq!(fields.len(), items(&value, "fields").len(), "{name}");
        if let Some(names) = value.get("field_names") {
            let declared = fields.iter().map(|f| text(string(f, "name"))).collect();
            assert_eq!(names, &JsonValue::Array(declared), "{name}");
        }
        // The type of the function points to the same declaration.
        assert_eq!(
            origins_of(&exports, name)[0],
            from(string(&value, "type"), string(&value, "module"))
        );
        seen.insert(string(constructor, "name").to_owned());
    }
    let all: BTreeSet<String> = items(&exports, "data_types")
        .iter()
        .flat_map(|t| items(t, "constructors"))
        .map(|c| string(c, "name").to_owned())
        .collect();
    assert_eq!(seen, all, "every constructor is compared");
}

#[test]
fn adr0184_i3_origins_find_the_declarations() {
    let engine = Engine::new();
    let main = "\
import package::a
import package::b
import package::names::{Mark}
import package::more::{more}
import dep::shapes::*
import std::Identity::*

pub data Tree a = Leaf | Node (Tree a) a

pub qualified :: A.Grade -> B.Grade -> Nat
qualified _ _ = 1

pub nested :: List (Mark, Tree Mark) -> (Mark -> Maybe Mark) -> Nat
nested _ _ = 1

pub square :: Square -> Identity Nat -> Bool
square _ _ = True
";
    let files = with_dependency(package(
        MAIN,
        &[
            (MAIN, main),
            ("src/a.emet", "pub data Grade = GradeA\n"),
            ("src/b.emet", "pub data Grade = GradeB Nat\n"),
            ("src/names.emet", "pub data Mark = Mark\n"),
            // The entry does not import the `Mark` of this module.
            (
                "src/more.emet",
                "pub data Mark = Other\npub more :: Nat\nmore = 1\n",
            ),
        ],
    ));
    let exports = engine.load(&files).exports();

    assert_eq!(
        origins_of(&exports, "qualified"),
        [
            from("Grade", "package::a"),
            from("Grade", "package::b"),
            builtin("Nat")
        ]
    );
    let constructor = |module| {
        let grade = data_type(&exports, module, "Grade");
        string(&items(grade, "constructors")[0], "name")
    };
    assert_eq!(constructor("package::a"), "GradeA");
    assert_eq!(constructor("package::b"), "GradeB");

    let mark = || from("Mark", "package::names");
    assert_eq!(
        origins_of(&exports, "nested"),
        [
            mark(),
            from("Tree", "package"),
            mark(),
            mark(),
            builtin("Maybe"),
            mark(),
            builtin("Nat"),
        ]
    );

    assert_eq!(
        origins_of(&exports, "square"),
        [
            from("Square", "dep::shapes"),
            builtin("Identity"),
            builtin("Nat"),
            builtin("Bool")
        ]
    );
}

#[test]
fn adr0184_i3_a_private_type_has_an_origin_and_no_declaration() {
    let engine = Engine::new();
    // A public function with a private type is `E03008`, so only a query answers.
    let main = "data Hidden = Hidden\npub hidden :: Hidden\nhidden = Hidden\n";
    let exports = engine.query_file(&package(MAIN, &[(MAIN, main)]), MAIN);
    assert_eq!(origins_of(&exports, "hidden"), [from("Hidden", "package")]);
    assert_eq!(listed(&exports), []);
}

#[test]
fn adr0184_i3_an_alias_keeps_the_module_of_its_definition() {
    let engine = Engine::new();
    let main = "\
import package::one::{Alias, Pair}

pub data Grade = Local

pub alias :: Alias -> Grade
alias _ = Local

pub pair :: Pair Grade -> Nat
pair _ = 1

pub data Holder = Holder Alias
";
    let one = "\
import package::two::{Deep}

pub data Grade = Plainly

pub type Alias = Grade

pub type Pair a = (a, Deep, Alias)
";
    let two = "pub type Deep = List Low\npub data Low = Low\n";
    let files = package(MAIN, &[(MAIN, main), (ONE, one), ("src/two.emet", two)]);
    let exports = engine.load(&files).exports();
    assert_eq!(
        origins_of(&exports, "alias"),
        [from("Grade", "package::one"), from("Grade", "package")]
    );
    assert_eq!(
        origins_of(&exports, "pair"),
        [
            from("Grade", "package"),
            from("Low", "package::two"),
            from("Grade", "package::one"),
            builtin("Nat")
        ]
    );
    let holder = &items(data_type(&exports, "package", "Holder"), "constructors")[0];
    let mut field = Vec::new();
    origins(
        items(holder, "fields")[0].get("type").expect("a type"),
        &mut field,
    );
    assert_eq!(field, [from("Grade", "package::one")]);
}

#[test]
fn adr0184_i4_a_file_has_the_same_declarations_from_each_entry() {
    let engine = Engine::new();
    let one = "\
pub data Grade = Plainly | Rated Nat
pub data Box a = Box { pub inside :: a, grade :: Grade }
";
    let two = "import \"./one.emet\"\npub data Outer = Outer Grade\n";
    let sources = [(ONE, one), ("src/two.emet", two)];
    let types_of = |entry: &str| -> Vec<JsonValue> {
        let exports = engine.load(&package(entry, &sources)).exports();
        items(&exports, "data_types")
            .iter()
            .filter(|t| string(t, "file") == ONE)
            .cloned()
            .collect()
    };
    let as_entry = types_of(ONE);
    let imported = types_of("src/two.emet");
    assert_eq!(as_entry.len(), 2);
    assert_eq!(string(&as_entry[0], "module"), "package");
    assert_eq!(string(&imported[0], "module"), "package::one");
    let common = |types| without(&JsonValue::Array(types), &["module", "origin"]);
    assert_eq!(common(as_entry), common(imported));
}

#[test]
fn adr0184_i5_the_program_and_the_queries_give_the_same_list() {
    let engine = Engine::new();
    let files = mixed();
    let from_program = engine.load(&files).exports();
    assert_eq!(from_program, engine.query_file(&files, MAIN));
    let elsewhere = engine.query_file(&files, ONE);
    assert_eq!(items(&elsewhere, "exports"), []);
    assert_eq!(
        items(&from_program, "data_types"),
        items(&elsewhere, "data_types")
    );
}

#[test]
fn adr0184_i5_the_rust_functions_give_the_same_list() {
    let engine = EmbedEngine::new();
    let files = mixed();
    let program = engine.load_memory_project(&files).expect("loads");
    let (queried, bag) = engine.query_data_types(&files, ONE);
    assert!(!bag.has_errors(false));
    assert_eq!(program.data_types(), queried);
    let grade = queried.last().expect("a data type");
    assert_eq!((&*grade.name, &*grade.module), ("Grade", "package::one"));
    assert_eq!(
        grade.constructors[1].result,
        TypeStruct::Con {
            name: "Grade".to_owned(),
            args: Vec::new(),
            origin: Some("package::one".to_owned()),
        }
    );
}

#[test]
fn adr0184_i5_a_source_alone_is_the_entry() {
    let engine = Engine::new();
    let source = "pub data Grade = Plainly | Rated Nat\npub mk :: Nat -> Grade\nmk n = Rated n\n";
    let alone = engine.query(vec![("file", text(MAIN)), ("source", text(source))]);
    let project = engine.query_file(&package(MAIN, &[(MAIN, source)]), MAIN);
    assert_eq!(listed(&alone), [("package", "Grade")]);
    assert_eq!(items(&alone, "data_types"), items(&project, "data_types"));
    assert_eq!(
        origins_of(&alone, "mk"),
        [builtin("Nat"), from("Grade", "package")]
    );
}

/// The program of the test of `exports` in ADR 0033.
const ADR0033: &str = "\
import golem::host::*

@cmd(\"block\", \"price-table\", title = \"注意\", neg = -5, big = 99999999999999999999999, rat = 0.75, sym = :ok, ch = 'a', ident = raw_id, tup = (1, ()), xs = [1, 2])
pub priceTable :: Int -> List String -> <HostEff | e> Block
@impl_first
priceTable n xs = make_block \"ok\"
@impl_second
priceTable _ _ = make_block \"fallback\"

@helper_tag
helper :: Int -> Int
helper x = x
";

const TYPES: &str = "\
import \"./one.emet\"

pub type Names a = List (a, Alias)
pub type Reader m = Nat -> m Nat

pub data Tree a = Leaf | Node (Tree a) a

pub names :: Names Nat -> Tree Alias -> Nat
names _ _ = 1

pub reader :: Reader Maybe
reader n = Just n

pub apply :: (Grade -> <File \"a@b\" | e> Tree Grade) -> Grade -> <File \"a@b\" | e> Tree Grade
apply f x = f x

pub record :: { grade :: Grade, size :: Nat } -> Nat
record _ = 1
";

#[test]
fn adr0184_a2_the_other_keys_are_unchanged() {
    let engine = Engine::new();
    let one = "pub data Grade = Plainly | Rated Nat\npub type Alias = Grade\n";
    let types = package(MAIN, &[(MAIN, TYPES), (ONE, one)]);
    let broken = format!("{TYPES}\nbad = = 1\n");
    let broken = package(MAIN, &[(MAIN, &broken), (ONE, one)]);
    let responses = JsonValue::Array(vec![
        engine.query_file(&package(MAIN, &[(MAIN, ADR0033)]), MAIN),
        engine.query(vec![("file", text(MAIN)), ("source", text(ADR0033))]),
        engine.query_file(&types, MAIN),
        engine.load(&types).exports(),
        engine.query(vec![("file", text(MAIN)), ("source", text(TYPES))]),
        engine.query_file(&broken, MAIN),
    ]);
    // Written by this test before the change, with `EMET_WRITE_ADR0184=1`.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/adr0184/exports-before.json"
    );
    if std::env::var_os("EMET_WRITE_ADR0184").is_some() {
        std::fs::write(path, render_json(&responses) + "\n").expect("writes");
    }
    let before = std::fs::read_to_string(path).expect("reads");
    assert_eq!(
        without(&responses, &["data_types", "origin"]),
        json(before.trim_end())
    );
}
