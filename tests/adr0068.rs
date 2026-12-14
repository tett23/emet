//! Emet ADR 0068: peg-hs parse results are decoded without a CBOR depth limit. This
//! replaces the part of Emet ADR 0018 I2 that rejected peg-hs parse results deeper than 256.

use emet::cbor::{DEFAULT_MAX_CBOR_DEPTH, encode_cbor_with_depth, parse_cbor};
use emet::json::JsonValue;
use emet::peg_json::decode_peg_cbor;

fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn range() -> JsonValue {
    let pos = JsonValue::Object(vec![
        ("offset".to_owned(), JsonValue::Number("0".to_owned())),
        ("line".to_owned(), JsonValue::Number("1".to_owned())),
        ("column".to_owned(), JsonValue::Number("1".to_owned())),
    ]);
    JsonValue::Object(vec![
        ("start".to_owned(), pos.clone()),
        ("end".to_owned(), pos),
    ])
}

/// A `{cst, ast, errors}` payload whose syntax tree is a chain of `nodes` rule nodes.
/// Each rule node takes two CBOR levels (its map and its `children` array).
fn deep_payload(nodes: usize) -> Vec<u8> {
    let leaf = JsonValue::Object(vec![
        ("type".to_owned(), text("token")),
        ("kind".to_owned(), text("Lower")),
        ("label".to_owned(), JsonValue::Null),
        ("range".to_owned(), range()),
        ("text".to_owned(), text("")),
    ]);
    let cst = (0..nodes).fold(leaf, |child, _| {
        JsonValue::Object(vec![
            ("type".to_owned(), text("rule")),
            ("kind".to_owned(), text("Expr")),
            ("label".to_owned(), JsonValue::Null),
            ("range".to_owned(), range()),
            ("children".to_owned(), JsonValue::Array(vec![child])),
        ])
    });
    let root = JsonValue::Object(vec![
        ("cst".to_owned(), cst),
        ("ast".to_owned(), JsonValue::Null),
        ("errors".to_owned(), JsonValue::Array(vec![])),
    ]);
    encode_cbor_with_depth(&root, usize::MAX).expect("encode the payload")
}

#[test]
fn adr0068_i8_peg_hs_result_deeper_than_256_is_accepted() {
    let payload = deep_payload(DEFAULT_MAX_CBOR_DEPTH / 2 + 1);
    assert!(
        parse_cbor(&payload).is_err(),
        "the payload is deeper than 256 CBOR levels"
    );
    let out = decode_peg_cbor(&payload).expect("decode_peg_cbor accepts depth > 256");
    let mut depth = 0;
    let mut node = &out.cst;
    while let Some(child) = node.children.first() {
        depth += 1;
        node = child;
    }
    assert_eq!(depth, DEFAULT_MAX_CBOR_DEPTH / 2 + 1);
    assert!(out.ast.is_none() && out.errors.is_empty());
}
