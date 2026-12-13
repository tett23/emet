use std::ptr;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval, show_value};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::{JsonValue, parse_json, render_json};
use emet::lsp::LspServer;
use emet::stdlib::{embedded_stdlib_source, lookup_qualified, parsed_stdlib_module};
use emet::syntax::parse_module;

const IMPORTS: &str = "import std::ByteString\nimport std::ByteString::Char8\nimport std::Text\nimport std::Text::Encoding\nimport std::Bytes\n";

fn checked(source: &str) -> DiagnosticBag {
    let mut diagnostics = DiagnosticBag::new();
    if let Some(module) = parse_module("packed.emet", source, &mut diagnostics) {
        check_module("packed.emet", source, &module, &mut diagnostics);
    }
    diagnostics
}

fn evaluate(source: &str) -> Result<Value, DiagnosticBag> {
    compile_and_eval(
        "packed.emet",
        source,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .map(|o| o.value)
}

fn evaluate_expression(ty: &str, expression: &str) -> Result<Value, DiagnosticBag> {
    evaluate(&format!("{IMPORTS}\nmain :: {ty}\nmain = {expression}\n"))
}

fn expected(ty: &str, expression: &str, shown: &str) {
    let value = evaluate_expression(ty, expression)
        .unwrap_or_else(|bag| panic!("{expression}: {:?}", bag.resolve()));
    assert_eq!(show_value(&value), shown, "{expression}");
}

fn has_code(bag: &DiagnosticBag, expected: &str) -> bool {
    bag.resolve().iter().any(|d| d.code().as_str() == expected)
}

#[test]
fn adr0045_i1_types_do_not_unify_implicitly() {
    let valid = checked(&format!(
        "{IMPORTS}\na :: String\na = Text.unpack (Text.pack \"ok\")\nb :: ByteString\nb = ByteString.fromBytes (Bytes.fromList [7])\n"
    ));
    assert!(!valid.has_errors(false), "{:?}", valid.resolve());
    for (ty, expr) in [
        ("Text", "\"literal\""),
        ("ByteString", "\"literal\""),
        ("String", "Text.pack \"literal\""),
        ("Bytes", "ByteString.pack [0]"),
        ("ByteString", "Bytes.fromList [0]"),
        ("Text", "ByteString.pack [0]"),
    ] {
        let diagnostics = checked(&format!("{IMPORTS}\nmain :: {ty}\nmain = {expr}\n"));
        assert!(
            has_code(&diagnostics, "E02101"),
            "{ty}: {expr}: {:?}",
            diagnostics.resolve()
        );
    }
}

#[test]
fn adr0045_i2_slicing_and_unicode_operations() {
    expected(
        "List Nat",
        "ByteString.unpack (ByteString.take 2 (ByteString.drop 1 (ByteString.fromBytes (Bytes.fromList [1, 128, 255, 5]))))",
        "[128, 255]",
    );
    expected(
        "List Nat",
        "Bytes.toList (ByteString.toBytes (ByteString.slice 1 3 (ByteString.pack [1, 128, 255, 5])))",
        "[128, 255]",
    );
    expected(
        "String",
        "Text.unpack (Text.take 2 (Text.drop 1 (Text.strip (Text.pack \" あé𐐀 \" ))))",
        "\"é𐐀\"",
    );
    expected("Int", "Text.length (Text.pack \"é𐐀a\")", "3");
    expected(
        "String",
        "Text.unpack (Text.toCaseFold (Text.pack \"Straße Σςİ\"))",
        "\"strasse σσi\\u{307}\"",
    );
    expected(
        "List Nat",
        "ByteString.unpack (Text.Encoding.encodeUtf8 (Text.pack \"é\"))",
        "[195, 169]",
    );
    expected(
        "String",
        "ByteString.Char8.unpack (ByteString.Char8.pack \"éÿ\")",
        "\"éÿ\"",
    );
}

#[test]
fn adr0045_i3_total_access_and_invalid_input() {
    for (module, item, value) in [
        ("ByteString", "Nat", "ByteString.empty"),
        ("Text", "Char", "Text.empty"),
    ] {
        for (name, out) in [
            ("head", item.to_owned()),
            ("last", item.to_owned()),
            ("tail", module.to_owned()),
            ("init", module.to_owned()),
            ("uncons", format!("({item}, {module})")),
            ("unsnoc", format!("({module}, {item})")),
        ] {
            expected(
                &format!("Maybe {out}"),
                &format!("{module}.{name} {value}"),
                "Nothing",
            );
        }
    }
    expected("Maybe Char", "Text.index (Text.pack \"a\") 5", "Nothing");
    expected(
        "Maybe Nat",
        "ByteString.index (ByteString.pack [0]) (-1)",
        "Nothing",
    );
    expected(
        "Maybe Text",
        "Text.Encoding.decodeUtf8 (ByteString.pack [255])",
        "Nothing",
    );
    expected(
        "String",
        "Text.unpack (Text.Encoding.decodeUtf8Lenient (ByteString.pack [255, 97]))",
        "\"�a\"",
    );
    for expression in [
        "ByteString.pack [256]",
        "ByteString.singleton 256",
        "ByteString.cons 256 ByteString.empty",
        "ByteString.snoc ByteString.empty 256",
        "ByteString.Char8.pack \"あ\"",
        "ByteString.Char8.singleton 'あ'",
    ] {
        let bag = evaluate_expression("ByteString", expression)
            .expect_err("out-of-range packing must fail");
        assert!(
            has_code(&bag, "E02101"),
            "{expression}: {:?}",
            bag.resolve()
        );
    }
}

fn call_cbor(source: &str, args: &str) -> (i32, JsonValue) {
    let files = JsonValue::Object(vec![
        (
            "emet.toml".into(),
            JsonValue::String("[package]\nname = \"packed\"\nversion = \"0.1.0\"\n".into()),
        ),
        ("src/main.emet".into(), JsonValue::String(source.into())),
    ]);
    let files = encode_cbor(&files).unwrap();
    let request = parse_json(&format!(r#"{{"fn":"identity","args":{args}}}"#)).unwrap();
    let request = encode_cbor(&request).unwrap();
    let engine = emet_engine_new();
    assert!(!engine.is_null());
    let mut program = ptr::null_mut();
    let mut diagnostic = EmetBytes::empty();
    let status = unsafe {
        emet_load_memory_project(
            engine,
            files.as_ptr(),
            files.len(),
            &mut program,
            &mut diagnostic,
        )
    };
    let debug = (!diagnostic.ptr.is_null())
        .then(|| unsafe { parse_cbor(std::slice::from_raw_parts(diagnostic.ptr, diagnostic.len)) });
    unsafe {
        emet_buffer_free(diagnostic);
        emet_engine_free(engine);
    }
    assert_eq!(status, 0, "{debug:?}");
    let mut output = EmetBytes::empty();
    let status = unsafe { emet_call_cbor(program, request.as_ptr(), request.len(), &mut output) };
    unsafe { emet_program_free(program) };
    assert!(!output.ptr.is_null());
    let response = unsafe { parse_cbor(std::slice::from_raw_parts(output.ptr, output.len)) };
    unsafe { emet_buffer_free(output) };
    (status, response.unwrap())
}

#[test]
fn adr0045_i4_compiled_and_c_abi_values_agree() {
    let source = format!(
        "{IMPORTS}\nmain :: (ByteString, Text, Bool, Bool, String, List Nat)\nmain = (ByteString.reverse (ByteString.pack [42, 255]), Text.toUpper (Text.pack \"straße\"), ByteString.pack [255] > ByteString.pack [0], Text.pack \"𐀀\" > Text.pack \"é\", \"old string\", Bytes.toList (Bytes.fromList [1, 2]))\n"
    );
    let direct = evaluate(&source).unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    let compiled = compile_and_run_compiled(
        "packed.emet",
        &source,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    assert_eq!(direct, compiled.value);

    let classes = format!(
        r#"{IMPORTS}
import std::Semigroup
import std::Monoid
import std::Read
import std::Show

sampleText :: Text
sampleText = Semigroup.append (Monoid.mconcat [Monoid.mempty, Text.pack "\u{{d}}\u{{0}}\"𐐀"]) (Text.pack "あ")

sampleBytes :: ByteString
sampleBytes = Semigroup.append Monoid.mempty (ByteString.pack [0, 255])

readText :: Text -> Maybe Text
readText value = Read.read (Show.show value)

readBytes :: ByteString -> Maybe ByteString
readBytes value = Read.read (Show.show value)

main :: (Maybe Text, Maybe ByteString, Bool, Bool)
main = (readText sampleText, readBytes sampleBytes, sampleText == Text.pack "\u{{d}}\u{{0}}\"𐐀あ", sampleBytes == ByteString.pack [0, 255])
"#
    );
    let direct = evaluate(&classes).unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    let compiled = compile_and_run_compiled(
        "packed_classes.emet",
        &classes,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    assert_eq!(direct, compiled.value);
    let Value::Tuple(values) = direct else {
        panic!("expected tuple")
    };
    for (index, expected) in [
        (0, Value::Text("\r\0\"𐐀あ".into())),
        (1, Value::ByteString(vec![0, 255])),
    ] {
        let Value::Data {
            ctor_name, fields, ..
        } = &values[index]
        else {
            panic!("expected Maybe")
        };
        assert_eq!(ctor_name, "Just");
        assert_eq!(fields, &[expected]);
    }
    assert_eq!(values[2..], [Value::Bool(true), Value::Bool(true)]);

    for (ty, expression, expected) in [
        (
            "Text",
            r#"case Read.read "\"a\"" of { Just result -> result; Nothing -> Text.empty }"#,
            Value::Text("a".into()),
        ),
        (
            "String",
            r#"Show.show (True ? Text.pack "a" : Text.empty)"#,
            Value::String("\"a\"".into()),
        ),
        (
            "Bool",
            "Ord.compare (ByteString.pack [255]) (ByteString.pack [1]) == 1",
            Value::Bool(true),
        ),
        (
            "Bool",
            "Ord.ordering (Text.pack \"é\") (Text.pack \"𐀀\") == LT",
            Value::Bool(true),
        ),
        (
            "Text",
            "Ord.min (Text.pack \"𐀀\") (Text.pack \"é\")",
            Value::Text("é".into()),
        ),
    ] {
        let source = format!(
            "{IMPORTS}\nimport std::Read\nimport std::Show\nimport std::Ord\nmain :: {ty}\nmain = {expression}\n"
        );
        let direct =
            evaluate(&source).unwrap_or_else(|bag| panic!("{expression}: {:?}", bag.resolve()));
        let compiled = compile_and_run_compiled(
            "packed_context.emet",
            &source,
            "main",
            vec![],
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .unwrap_or_else(|bag| panic!("{expression}: {:?}", bag.resolve()));
        assert_eq!(direct, expected, "{expression}");
        assert_eq!(compiled.value, expected, "{expression}");
    }

    for (ty, argument) in [
        ("ByteString", r#"{"$bytestring":"007fff"}"#),
        ("Text", r#"{"$text":"あé𐐀"}"#),
    ] {
        let source = format!("pub identity :: {ty} -> {ty}\nidentity x = x\n");
        let (status, response) = call_cbor(&source, &format!("[{argument}]"));
        assert_eq!(status, 0, "{response:?}");
        assert_eq!(response.get("value"), Some(&parse_json(argument).unwrap()));
    }
    let source = "pub identity :: ByteString -> ByteString\nidentity x = x\n";
    for bad in [r#"[{"$bytestring":"0"}]"#, r#"[{"$bytestring":"zz"}]"#] {
        assert_ne!(call_cbor(source, bad).0, 0);
    }
}

#[test]
fn adr0045_a1_embedded_modules_and_ide_aliases() {
    for (module, alias, function) in [
        ("ByteString", "Data::ByteString", "pack"),
        ("ByteString", "Data.ByteString.Strict", "pack"),
        ("ByteString.Char8", "Data::ByteString::Char8", "unpack"),
        ("Text", "Data::Text", "strip"),
        ("Text.Encoding", "Data::Text::Encoding", "decodeUtf8"),
    ] {
        assert!(embedded_stdlib_source(module).is_some(), "{module}");
        assert!(parsed_stdlib_module(alias).is_some(), "{alias}");
        assert!(
            lookup_qualified(alias, function).is_some(),
            "{alias}.{function}"
        );
    }
    let uri = "file:///tmp/adr0045-packed.emet";
    let mut server = LspServer::new();
    let _ = server.handle_message(
        &parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap(),
    );
    let text = "import std::Data::Text\n\nmain :: Text\nmain = Text.pack \"a\"\n";
    let _ = server.handle_message(&parse_json(&format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{uri}","languageId":"emet","version":1,"text":{}}}}}}}"#,
        render_json(&JsonValue::String(text.into())),
    )).unwrap());
    for (id, method, character, expected) in [
        (2, "textDocument/completion", 12, "pack"),
        (3, "textDocument/hover", 14, "String -> Text"),
    ] {
        let output = server.handle_message(&parse_json(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":3,"character":{character}}}}}}}"#,
        )).unwrap());
        assert!(
            format!("{output:?}").contains(expected),
            "{method}: {output:?}"
        );
    }
}
