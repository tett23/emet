//! The helper functions of `std::Haskell`, which convert between the representation of a value
//! in Emet and its representation in mimoid's Haskell (Emet ADR 0153).
//!
//! A value of Haskell can be a thunk. A conversion forces the value it looks into, and passes
//! the parts it does not look into as they are.

use super::{
    FrontendAlt, FrontendExpr, FrontendFunc, FrontendPrimOp, add, app, bit_and, call_closure,
    case_list, char_to_str, cons, eq, func, if_, int, just, let_, lt, make_con, nil, nothing, prim,
    str_append, str_byte_at, str_len, str_lit, sub, tuple2, var,
};
use crate::compiler::mcore::CycleMode;
use crate::haskell_import::haskell_ctor_tag;

const HS_NIL: (u32, &str) = (100, "__HsNil");
const HS_CONS: (u32, &str) = (101, "__HsCons");
const HS_TUPLE2: (u32, &str) = (105, "_Tuple2");
const HS_TUPLE3: (u32, &str) = (106, "_Tuple3");
const HS_TEXT: &str = "Data.Text.Internal.Text";
/// The bytes, the position of the first byte, and the number of bytes (Emet ADR 0160).
const HS_BYTE_STRING: &str = "Data.ByteString.Internal.BytesSlice";

/// The helper that stops on a number that is not a Unicode scalar value, by calling
/// `INVALID_CHAR`, a builtin of mimoid (mimoid ADR 0191).
pub(super) const TO_CHAR: &str = "__emet_hs_to_char";
pub(super) const INVALID_CHAR: &str = "__invalid_char";

/// The helper function and the arity of the function `name` of `std::Haskell`.
pub(super) fn helper(name: &str) -> Option<(&'static str, usize)> {
    Some(match name.strip_prefix("Haskell.")? {
        // The two representations are the same.
        "fromInt" | "toInt" | "fromInteger" | "toInteger" | "fromDouble" | "toDouble"
        | "fromFloat" | "toFloat" | "fromChar" | "fromBool" | "toBool" | "fromUnit" | "toUnit" => {
            ("__emet_hs_force", 1)
        }
        "fromByteString" => ("__emet_hs_from_byte_string", 1),
        "toByteString" => ("__emet_hs_to_byte_string", 1),
        "fromOrdering" => ("__emet_hs_from_ordering", 1),
        "toOrdering" => ("__emet_hs_to_ordering", 1),
        "toChar" => (TO_CHAR, 1),
        "fromString" => ("__emet_hs_from_string", 1),
        "toString" => ("__emet_hs_to_string", 1),
        "fromText" => ("__emet_hs_from_text", 1),
        "toText" => ("__emet_hs_to_text", 1),
        "fromList" => ("__emet_hs_from_list", 1),
        "toList" => ("__emet_hs_to_list", 1),
        "uncons" => ("__emet_hs_uncons", 1),
        "fromMaybe" => ("__emet_hs_from_maybe", 1),
        "toMaybe" => ("__emet_hs_to_maybe", 1),
        "fromEither" => ("__emet_hs_from_either", 1),
        "toEither" => ("__emet_hs_to_either", 1),
        "fromPair" => ("__emet_hs_from_pair", 1),
        "toPair" => ("__emet_hs_to_pair", 1),
        "fromTriple" => ("__emet_hs_from_triple", 1),
        "toTriple" => ("__emet_hs_to_triple", 1),
        "fromFun" => ("__emet_hs_from_fun", 1),
        "toFun" => ("__emet_hs_to_fun", 2),
        "fromFun2" => ("__emet_hs_from_fun2", 1),
        "toFun2" => ("__emet_hs_to_fun2", 3),
        _ => return None,
    })
}

fn force(e: FrontendExpr) -> FrontendExpr {
    FrontendExpr::Force(Box::new(e))
}

fn thunk(name: &str, value: FrontendExpr, body: FrontendExpr) -> FrontendExpr {
    FrontendExpr::LetThunk {
        name: name.to_owned(),
        cycle_mode: CycleMode::Blackhole,
        value: Box::new(value),
        body: Box::new(body),
    }
}

fn tail_call(name: &str, args: Vec<FrontendExpr>) -> FrontendExpr {
    FrontendExpr::App {
        func: name.to_owned(),
        args,
        is_tail: true,
    }
}

fn closure(name: &str, captures: &[&str]) -> FrontendExpr {
    FrontendExpr::Closure {
        func: name.to_owned(),
        captures: captures.iter().map(|c| var(c)).collect(),
    }
}

/// The constructors that the helpers use, with their tags and arities, except those that
/// `ensure_standard_ctors` declares itself.
pub(super) fn constructors() -> impl Iterator<Item = (u32, &'static str, usize)> {
    let fixed = [
        (0, "Left", 1),
        (1, "Right", 1),
        (0, "__Tuple3", 3),
        (HS_NIL.0, HS_NIL.1, 0),
        (HS_CONS.0, HS_CONS.1, 2),
        (HS_TUPLE2.0, HS_TUPLE2.1, 2),
        (HS_TUPLE3.0, HS_TUPLE3.1, 3),
    ];
    let hashed = [
        ("Prelude.Nothing", 0),
        ("Prelude.Just", 1),
        ("Prelude.Left", 1),
        ("Prelude.Right", 1),
        ("Prelude.LT", 0),
        ("Prelude.EQ", 0),
        ("Prelude.GT", 0),
        (HS_TEXT, 3),
        (HS_BYTE_STRING, 3),
    ];
    fixed.into_iter().chain(
        hashed
            .into_iter()
            .map(|(name, arity)| (haskell_ctor_tag(name), name, arity)),
    )
}

/// A constructor: its tag and its name.
type Ctor<'a> = (u32, &'a str);

/// Calls that match `x`, which is forced first, and build the corresponding constructor
/// with the same fields.
fn rebuild(x: &str, ctors: &[(Ctor<'_>, Ctor<'_>, usize)]) -> FrontendExpr {
    FrontendExpr::Case {
        scrutinee: Box::new(force(var(x))),
        alts: ctors
            .iter()
            .map(|((from_tag, from), (to_tag, to), arity)| {
                let bindings: Vec<String> = (0..*arity).map(|i| format!("f{i}")).collect();
                FrontendAlt {
                    tag: *from_tag,
                    ctor_name: (*from).to_owned(),
                    body: make_con(*to_tag, to, bindings.iter().map(|b| var(b)).collect()),
                    bindings,
                }
            })
            .collect(),
        default: None,
    }
}

fn case_hs_list(xs: FrontendExpr, on_nil: FrontendExpr, on_cons: FrontendExpr) -> FrontendExpr {
    let alt = |(tag, name): Ctor<'_>, bindings: &[&str], body| FrontendAlt {
        tag,
        ctor_name: name.to_owned(),
        bindings: bindings.iter().map(|b| (*b).to_owned()).collect(),
        body,
    };
    FrontendExpr::Case {
        scrutinee: Box::new(force(xs)),
        alts: vec![alt(HS_NIL, &[], on_nil), alt(HS_CONS, &["h", "t"], on_cons)],
        default: None,
    }
}

fn hs(name: &str) -> Ctor<'_> {
    (haskell_ctor_tag(name), name)
}

fn hs_con(ctor: Ctor<'_>, fields: Vec<FrontendExpr>) -> FrontendExpr {
    make_con(ctor.0, ctor.1, fields)
}

pub(super) fn build(name: &str) -> Option<FrontendFunc> {
    let maybe = [
        ((0, "Nothing"), hs("Prelude.Nothing"), 0),
        ((1, "Just"), hs("Prelude.Just"), 1),
    ];
    let either = [
        ((0, "Left"), hs("Prelude.Left"), 1),
        ((1, "Right"), hs("Prelude.Right"), 1),
    ];
    let pair = [((0, "__Tuple2"), HS_TUPLE2, 2)];
    let triple = [((0, "__Tuple3"), HS_TUPLE3, 3)];
    fn inverse<'a, const N: usize>(
        ctors: [(Ctor<'a>, Ctor<'a>, usize); N],
    ) -> [(Ctor<'a>, Ctor<'a>, usize); N] {
        ctors.map(|(a, b, n)| (b, a, n))
    }
    let body = match name {
        "__emet_hs_force" => force(var("x")),
        "__emet_hs_from_maybe" => rebuild("x", &maybe),
        "__emet_hs_to_maybe" => rebuild("x", &inverse(maybe)),
        "__emet_hs_from_either" => rebuild("x", &either),
        "__emet_hs_to_either" => rebuild("x", &inverse(either)),
        "__emet_hs_from_pair" => rebuild("x", &pair),
        "__emet_hs_to_pair" => rebuild("x", &inverse(pair)),
        "__emet_hs_from_triple" => rebuild("x", &triple),
        "__emet_hs_to_triple" => rebuild("x", &inverse(triple)),
        "__emet_hs_from_ordering" => let_(
            "n",
            force(var("x")),
            if_(
                lt(var("n"), int(0)),
                hs_con(hs("Prelude.LT"), vec![]),
                if_(
                    eq(var("n"), int(0)),
                    hs_con(hs("Prelude.EQ"), vec![]),
                    hs_con(hs("Prelude.GT"), vec![]),
                ),
            ),
        ),
        "__emet_hs_to_ordering" => FrontendExpr::Case {
            scrutinee: Box::new(force(var("x"))),
            alts: [("Prelude.LT", -1), ("Prelude.EQ", 0), ("Prelude.GT", 1)]
                .into_iter()
                .map(|(ctor, n)| FrontendAlt {
                    tag: haskell_ctor_tag(ctor),
                    ctor_name: ctor.to_owned(),
                    bindings: Vec::new(),
                    body: int(n),
                })
                .collect(),
            default: None,
        },
        "__emet_hs_uncons" => case_hs_list(var("x"), nothing(), just(tuple2(var("h"), var("t")))),
        // The tail is built when Haskell asks for it.
        "__emet_hs_from_list" => case_list(
            force(var("x")),
            hs_con(HS_NIL, vec![]),
            "h",
            "t",
            thunk(
                "rest",
                app("__emet_hs_from_list", vec![var("t")]),
                hs_con(HS_CONS, vec![var("h"), var("rest")]),
            ),
        ),
        // Two loops, so that a long list does not use the stack.
        "__emet_hs_to_list" => tail_call("__emet_hs_to_list_loop", vec![var("x"), nil()]),
        "__emet_hs_to_list_loop" => {
            return Some(func(
                name,
                &["xs", "acc"],
                case_hs_list(
                    var("xs"),
                    tail_call("__emet_hs_reverse_onto", vec![var("acc"), nil()]),
                    tail_call(name, vec![var("t"), cons(var("h"), var("acc"))]),
                ),
            ));
        }
        "__emet_hs_reverse_onto" => {
            return Some(func(
                name,
                &["xs", "acc"],
                case_list(
                    var("xs"),
                    var("acc"),
                    "h",
                    "t",
                    tail_call(name, vec![var("t"), cons(var("h"), var("acc"))]),
                ),
            ));
        }
        "__emet_hs_from_string" => let_(
            "s",
            force(var("x")),
            tail_call(
                "__emet_hs_from_string_loop",
                vec![
                    var("s"),
                    sub(str_len(var("s")), int(1)),
                    hs_con(HS_NIL, vec![]),
                ],
            ),
        ),
        // From the last byte to the first. A continuation byte is not the start of a character.
        "__emet_hs_from_string_loop" => {
            let next = |acc| tail_call(name, vec![var("s"), sub(var("i"), int(1)), acc]);
            return Some(func(
                name,
                &["s", "i", "acc"],
                if_(
                    lt(var("i"), int(0)),
                    var("acc"),
                    if_(
                        eq(
                            bit_and(str_byte_at(var("s"), var("i")), int(0xC0)),
                            int(0x80),
                        ),
                        next(var("acc")),
                        let_(
                            "c",
                            app("__emet_utf8_decode_at", vec![var("s"), var("i")]),
                            next(hs_con(HS_CONS, vec![var("c"), var("acc")])),
                        ),
                    ),
                ),
            ));
        }
        TO_CHAR => {
            let invalid = || FrontendExpr::BuiltinCall {
                name: INVALID_CHAR.to_owned(),
                args: Vec::new(),
            };
            let if_below = |limit, yes, no| if_(lt(var("c"), int(limit)), yes, no);
            let_(
                "c",
                force(var("x")),
                if_below(
                    0xD800,
                    if_below(0, invalid(), var("c")),
                    if_below(0xE000, invalid(), if_below(0x11_0000, var("c"), invalid())),
                ),
            )
        }
        "__emet_hs_to_string" => tail_call("__emet_hs_to_string_loop", vec![var("x"), str_lit("")]),
        "__emet_hs_to_string_loop" => {
            return Some(func(
                name,
                &["xs", "acc"],
                case_hs_list(
                    var("xs"),
                    var("acc"),
                    let_(
                        "c",
                        app(TO_CHAR, vec![var("h")]),
                        tail_call(
                            name,
                            vec![var("t"), str_append(var("acc"), char_to_str(var("c")))],
                        ),
                    ),
                ),
            ));
        }
        "__emet_hs_from_text" => let_(
            "b",
            app("__emet_utf8_encode", vec![force(var("x"))]),
            let_(
                "n",
                prim(FrontendPrimOp::BytesLen, vec![var("b")]),
                hs_con(hs(HS_TEXT), vec![var("b"), int(0), var("n")]),
            ),
        ),
        "__emet_hs_to_text" => FrontendExpr::Case {
            scrutinee: Box::new(force(var("x"))),
            alts: vec![FrontendAlt {
                tag: haskell_ctor_tag(HS_TEXT),
                ctor_name: HS_TEXT.to_owned(),
                bindings: vec!["arr".to_owned(), "off".to_owned(), "len".to_owned()],
                body: let_(
                    "start",
                    force(var("off")),
                    let_(
                        "end",
                        add(var("start"), force(var("len"))),
                        app(
                            "__emet_utf8_decode_lenient",
                            vec![app(
                                "__emet_bytes_slice",
                                vec![var("start"), var("end"), force(var("arr"))],
                            )],
                        ),
                    ),
                ),
            }],
            default: None,
        },
        "__emet_hs_from_byte_string" => let_(
            "b",
            force(var("x")),
            let_(
                "n",
                prim(FrontendPrimOp::BytesLen, vec![var("b")]),
                hs_con(hs(HS_BYTE_STRING), vec![var("b"), int(0), var("n")]),
            ),
        ),
        // Copies the bytes only when the value is a part of them.
        "__emet_hs_to_byte_string" => {
            let part = app(
                "__emet_bytes_slice",
                vec![var("start"), add(var("start"), var("n")), var("b")],
            );
            let is_all = eq(var("n"), prim(FrontendPrimOp::BytesLen, vec![var("b")]));
            FrontendExpr::Case {
                scrutinee: Box::new(force(var("x"))),
                alts: vec![FrontendAlt {
                    tag: haskell_ctor_tag(HS_BYTE_STRING),
                    ctor_name: HS_BYTE_STRING.to_owned(),
                    bindings: vec!["bytes".to_owned(), "off".to_owned(), "len".to_owned()],
                    body: let_(
                        "b",
                        force(var("bytes")),
                        let_(
                            "start",
                            force(var("off")),
                            let_(
                                "n",
                                force(var("len")),
                                if_(
                                    eq(var("start"), int(0)),
                                    if_(is_all, var("b"), part.clone()),
                                    part,
                                ),
                            ),
                        ),
                    ),
                }],
                default: None,
            }
        }
        "__emet_hs_from_fun" => closure("__emet_hs_call_emet", &["x"]),
        "__emet_hs_from_fun2" => closure("__emet_hs_call_emet2_first", &["x"]),
        "__emet_hs_call_emet2_first" => {
            return Some(func(
                name,
                &["f", "a"],
                closure("__emet_hs_call_emet2", &["f", "a"]),
            ));
        }
        // An argument of an Emet function is evaluated before the call.
        "__emet_hs_call_emet" => {
            return Some(func(
                name,
                &["f", "a"],
                force(call_closure(force(var("f")), vec![force(var("a"))])),
            ));
        }
        "__emet_hs_call_emet2" => {
            return Some(func(
                name,
                &["f", "a", "b"],
                force(call_closure(
                    force(var("f")),
                    vec![force(var("a")), force(var("b"))],
                )),
            ));
        }
        "__emet_hs_to_fun" => {
            return Some(func(
                name,
                &["f", "a"],
                force(call_closure(force(var("f")), vec![var("a")])),
            ));
        }
        "__emet_hs_to_fun2" => {
            return Some(func(
                name,
                &["f", "a", "b"],
                force(call_closure(
                    force(call_closure(force(var("f")), vec![var("a")])),
                    vec![var("b")],
                )),
            ));
        }
        _ => return None,
    };
    Some(func(name, &["x"], body))
}
