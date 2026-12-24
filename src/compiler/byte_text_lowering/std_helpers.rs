//! Lowering of the `String`, `Char`, and `Symbol` builtins, and of `Fin.fromInt`
//! (Emet ADR 0157). A `String` has the UTF-8 representation of a `Text`, so a function that
//! means the same for both uses the helper of `Text`.

use super::{
    add, app, bool_lit, call_closure, case_list, char_to_str, concat_reversed, cons, eq, func, ge,
    if_, in_range, int, join, jump, just, let_, lt, make_con, nil, nothing, str_append,
    str_byte_at, str_len, str_lit, str_slice, sub, var,
};
use crate::compiler::exact_int::{self, EXACT_FROM_DECIMAL};
use crate::compiler::mcore_ir::{FrontendAlt, FrontendExpr, FrontendFunc};
use crate::numeric::BigInt;

/// What a parameter or a result of a helper is. Helpers pass integers as raw 64-bit values,
/// so Emet ADR 0144 derives the conversions of an exact `Int` from the kinds of integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// Not an integer.
    Value,
    /// A number of elements to take or to skip.
    Count,
    /// A number of elements that a result holds.
    Length,
    /// A position, or a bound of positions.
    Index,
    /// The number of a character.
    CharCode,
    /// An integer inside a `Maybe`.
    Raw,
}

/// A builtin that a helper implements.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StdHelper {
    pub(crate) builtin: &'static str,
    pub(crate) helper: &'static str,
    pub(crate) params: &'static [Slot],
    #[expect(dead_code, reason = "read by the conversions of Emet ADR 0144")]
    pub(crate) result: Slot,
}

const fn helper(
    builtin: &'static str,
    helper: &'static str,
    params: &'static [Slot],
    result: Slot,
) -> StdHelper {
    StdHelper {
        builtin,
        helper,
        params,
        result,
    }
}

use Slot::{CharCode, Count, Index, Length, Raw, Value};

pub(crate) const STD_HELPERS: &[StdHelper] = &[
    helper("String.length", "__emet_text_length", &[Value], Length),
    helper("String.null", "__emet_text_null", &[Value], Value),
    helper("String.concat", "__emet_text_concat", &[Value], Value),
    helper(
        "String.intercalate",
        "__emet_text_intercalate",
        &[Value, Value],
        Value,
    ),
    helper(
        "String.join",
        "__emet_text_intercalate",
        &[Value, Value],
        Value,
    ),
    helper(
        "String.split",
        "__emet_string_split",
        &[Value, Value],
        Value,
    ),
    helper("String.lines", "__emet_string_lines", &[Value], Value),
    helper("String.unlines", "__emet_text_unlines", &[Value], Value),
    helper("String.words", "__emet_text_words", &[Value], Value),
    helper("String.unwords", "__emet_text_unwords", &[Value], Value),
    helper("String.trim", "__emet_text_strip", &[Value], Value),
    helper(
        "String.startsWith",
        "__emet_text_is_prefix_of",
        &[Value, Value],
        Value,
    ),
    helper(
        "String.endsWith",
        "__emet_text_is_suffix_of",
        &[Value, Value],
        Value,
    ),
    helper(
        "String.contains",
        "__emet_text_is_infix_of",
        &[Value, Value],
        Value,
    ),
    helper(
        "String.replace",
        "__emet_string_replace",
        &[Value, Value, Value],
        Value,
    ),
    helper("String.chars", "__emet_string_chars", &[Value], Value),
    helper(
        "String.fromChars",
        "__emet_string_from_chars",
        &[Value],
        Value,
    ),
    helper("String.take", "__emet_text_take", &[Count, Value], Value),
    helper("String.drop", "__emet_text_drop", &[Count, Value], Value),
    helper("String.reverse", "__emet_text_reverse", &[Value], Value),
    helper("String.fromChar", "__emet_text_singleton", &[Value], Value),
    helper("Char.ord", "__emet_id", &[Value], CharCode),
    helper("Char.chr", "__emet_char_chr", &[CharCode], Value),
    helper("Char.isDigit", "__emet_char_is_digit", &[Value], Value),
    helper(
        "Char.isHexDigit",
        "__emet_char_is_hex_digit",
        &[Value],
        Value,
    ),
    helper(
        "Char.isOctDigit",
        "__emet_char_is_oct_digit",
        &[Value],
        Value,
    ),
    helper("Char.digitToInt", "__emet_char_digit_to_int", &[Value], Raw),
    helper(
        "Char.intToDigit",
        "__emet_char_int_to_digit",
        &[Index],
        Value,
    ),
    helper("Symbol.name", "__emet_symbol_name", &[Value], Value),
    helper(
        "Symbol.fromString",
        "__emet_symbol_from_string",
        &[Value],
        Value,
    ),
    helper("Vec.head", "__emet_vec_head", &[Value], Value),
    helper("Vec.tail", "__emet_vec_tail", &[Value], Value),
    helper("Vec.init", "__emet_vec_init", &[Value], Value),
    helper("Vec.last", "__emet_vec_last", &[Value], Value),
    helper("Vec.index", "__emet_vec_index", &[Value, Value], Value),
    helper("Vec.zip", "__emet_vec_zip", &[Value, Value], Value),
    helper(
        "Vec.zipWith",
        "__emet_vec_zip_with",
        &[Value, Value, Value],
        Value,
    ),
    helper("Read.readInt", "__emet_read_int", &[Value], Value),
    helper("Fin.fromInt", "__emet_fin_from_int", &[Index, Index], Value),
];

/// The methods `read` of the numbers, which have no name in the standard library.
const READ_METHODS: &[StdHelper] = &[
    helper("Int.__read", "__emet_read_int", &[Value], Value),
    helper("Nat.__read", "__emet_read_nat", &[Value], Value),
];

pub(crate) fn std_helper(builtin: &str) -> Option<&'static StdHelper> {
    STD_HELPERS
        .iter()
        .chain(READ_METHODS)
        .find(|h| h.builtin == builtin)
}

/// `read` of the exact integer in the text `s`: digits, after `-` when `signed`. mimoid reads
/// only digits, so the form is checked first (Emet ADR 0158).
fn read_number(name: &str, signed: bool) -> FrontendFunc {
    let digits = || FrontendExpr::BuiltinCall {
        name: EXACT_FROM_DECIMAL.to_owned(),
        args: vec![str_slice(
            var("t"),
            var("start"),
            sub(var("len"), var("start")),
        )],
    };
    let (start, number) = if signed {
        let has_sign = if_(
            eq(var("len"), int(0)),
            bool_lit(false),
            eq(str_byte_at(var("t"), int(0)), int(i64::from(b'-'))),
        );
        let negated = sub(exact_int::lit(&BigInt::zero()), digits());
        (
            if_(has_sign, int(1), int(0)),
            if_(eq(var("start"), int(0)), just(digits()), just(negated)),
        )
    } else {
        (int(0), just(digits()))
    };
    let is_digit = in_range(
        str_byte_at(var("t"), var("i")),
        i64::from(b'0'),
        i64::from(b'9'),
    );
    let check = join(
        "loop",
        &["i"],
        if_(
            ge(var("i"), var("len")),
            number,
            if_(
                is_digit,
                jump("loop", vec![add(var("i"), int(1))]),
                nothing(),
            ),
        ),
        jump("loop", vec![var("start")]),
    );
    let read = if_(ge(var("start"), var("len")), nothing(), check);
    func(
        name,
        &["s"],
        let_(
            "t",
            app("__emet_text_strip", vec![var("s")]),
            let_("len", str_len(var("t")), let_("start", start, read)),
        ),
    )
}

/// `Char.isHexDigit` and `Char.digitToInt` by the ranges of digits: the value of the digit
/// `c`, or `none`.
fn hex_digit(
    found: impl Fn(FrontendExpr) -> FrontendExpr,
    none: impl Fn() -> FrontendExpr,
) -> FrontendExpr {
    let digit = |first: char, value: i64| add(sub(var("c"), int(first as i64)), int(value));
    if_(
        in_range(var("c"), '0' as i64, '9' as i64),
        found(digit('0', 0)),
        if_(
            in_range(var("c"), 'a' as i64, 'f' as i64),
            found(digit('a', 10)),
            if_(
                in_range(var("c"), 'A' as i64, 'F' as i64),
                found(digit('A', 10)),
                none(),
            ),
        ),
    )
}

/// The elements of the string `s`, each built by `element` from the start `p` and the end
/// `end` of a character.
fn chars_with(name: &str, element: FrontendExpr) -> FrontendFunc {
    func(
        name,
        &["s"],
        join(
            "loop",
            &["end", "acc"],
            if_(
                eq(var("end"), int(0)),
                var("acc"),
                let_(
                    "p",
                    app("__emet_utf8_prev_start", vec![var("s"), var("end")]),
                    jump("loop", vec![var("p"), cons(element, var("acc"))]),
                ),
            ),
            jump("loop", vec![str_len(var("s")), nil()]),
        ),
    )
}

fn match_fail() -> FrontendExpr {
    FrontendExpr::BuiltinCall {
        name: mimoid::builtins::MATCH_FAIL_BUILTIN.to_owned(),
        args: Vec::new(),
    }
}

/// The elements `element` of the pairs `x` and `y` of the vectors `xs` and `ys`.
fn vec_zip(name: &str, params: &[&str], element: FrontendExpr) -> FrontendFunc {
    let done = || app("__emet_list_prepend_reversed", vec![var("acc"), nil()]);
    func(
        name,
        params,
        join(
            "loop",
            &["as", "bs", "acc"],
            case_list(
                var("as"),
                done(),
                "x",
                "xt",
                case_list(
                    var("bs"),
                    done(),
                    "y",
                    "yt",
                    let_(
                        "z",
                        element,
                        jump(
                            "loop",
                            vec![var("xt"), var("yt"), cons(var("z"), var("acc"))],
                        ),
                    ),
                ),
            ),
            jump("loop", vec![var("xs"), var("ys"), nil()]),
        ),
    )
}

pub(super) fn build(name: &str) -> Option<FrontendFunc> {
    Some(match name {
        "__emet_read_int" => read_number(name, true),
        "__emet_read_nat" => read_number(name, false),
        "__emet_string_chars" => {
            chars_with(name, app("__emet_utf8_decode_at", vec![var("s"), var("p")]))
        }
        "__emet_string_char_strings" => chars_with(
            name,
            str_slice(var("s"), var("p"), sub(var("end"), var("p"))),
        ),
        "__emet_string_from_chars" => func(
            name,
            &["cs"],
            join(
                "loop",
                &["cur", "acc"],
                case_list(
                    var("cur"),
                    concat_reversed(var("acc")),
                    "hd",
                    "tl",
                    jump(
                        "loop",
                        vec![var("tl"), cons(char_to_str(var("hd")), var("acc"))],
                    ),
                ),
                jump("loop", vec![var("cs"), nil()]),
            ),
        ),
        "__emet_list_prepend_reversed" => func(
            name,
            &["xs", "ys"],
            join(
                "loop",
                &["cur", "acc"],
                case_list(
                    var("cur"),
                    var("acc"),
                    "hd",
                    "tl",
                    jump("loop", vec![var("tl"), cons(var("hd"), var("acc"))]),
                ),
                jump("loop", vec![var("xs"), var("ys")]),
            ),
        ),
        // An empty separator splits the string into its characters.
        "__emet_string_split" => func(
            name,
            &["sep", "s"],
            let_(
                "nl",
                str_len(var("sep")),
                if_(
                    eq(var("nl"), int(0)),
                    app("__emet_string_char_strings", vec![var("s")]),
                    join(
                        "loop",
                        &["pos", "acc"],
                        let_(
                            "found",
                            app(
                                "__emet_str_find_from",
                                vec![var("s"), var("sep"), var("pos")],
                            ),
                            if_(
                                lt(var("found"), int(0)),
                                app(
                                    "__emet_list_prepend_reversed",
                                    vec![
                                        var("acc"),
                                        cons(
                                            str_slice(
                                                var("s"),
                                                var("pos"),
                                                sub(str_len(var("s")), var("pos")),
                                            ),
                                            nil(),
                                        ),
                                    ],
                                ),
                                jump(
                                    "loop",
                                    vec![
                                        add(var("found"), var("nl")),
                                        cons(
                                            str_slice(
                                                var("s"),
                                                var("pos"),
                                                sub(var("found"), var("pos")),
                                            ),
                                            var("acc"),
                                        ),
                                    ],
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0), nil()]),
                    ),
                ),
            ),
        ),
        // The line of `s` from `start` to `end`. A carriage return before the line feed at
        // `end` belongs to the line ending.
        "__emet_string_line" => func(
            name,
            &["s", "start", "end", "ended"],
            let_(
                "stop",
                if_(
                    var("ended"),
                    if_(
                        lt(var("start"), var("end")),
                        if_(
                            eq(str_byte_at(var("s"), sub(var("end"), int(1))), int(13)),
                            sub(var("end"), int(1)),
                            var("end"),
                        ),
                        var("end"),
                    ),
                    var("end"),
                ),
                str_slice(var("s"), var("start"), sub(var("stop"), var("start"))),
            ),
        ),
        "__emet_string_lines" => {
            let line = |start: FrontendExpr| {
                cons(
                    app(
                        "__emet_string_line",
                        vec![var("s"), start, var("end"), var("ended")],
                    ),
                    var("acc"),
                )
            };
            let start = |end: FrontendExpr, ended: bool| {
                let_(
                    "stop",
                    end,
                    jump(
                        "loop",
                        vec![
                            sub(var("stop"), int(1)),
                            var("stop"),
                            bool_lit(ended),
                            nil(),
                        ],
                    ),
                )
            };
            func(
                name,
                &["s"],
                let_(
                    "len",
                    str_len(var("s")),
                    if_(
                        eq(var("len"), int(0)),
                        nil(),
                        join(
                            "loop",
                            &["i", "end", "ended", "acc"],
                            if_(
                                lt(var("i"), int(0)),
                                line(int(0)),
                                if_(
                                    eq(str_byte_at(var("s"), var("i")), int(10)),
                                    jump(
                                        "loop",
                                        vec![
                                            sub(var("i"), int(1)),
                                            var("i"),
                                            bool_lit(true),
                                            line(add(var("i"), int(1))),
                                        ],
                                    ),
                                    jump(
                                        "loop",
                                        vec![
                                            sub(var("i"), int(1)),
                                            var("end"),
                                            var("ended"),
                                            var("acc"),
                                        ],
                                    ),
                                ),
                            ),
                            if_(
                                eq(str_byte_at(var("s"), sub(var("len"), int(1))), int(10)),
                                start(sub(var("len"), int(1)), true),
                                start(var("len"), false),
                            ),
                        ),
                    ),
                ),
            )
        }
        // An empty needle matches before each character and at the end.
        "__emet_string_replace" => func(
            name,
            &["needle", "repl", "s"],
            if_(
                eq(str_len(var("needle")), int(0)),
                let_(
                    "len",
                    str_len(var("s")),
                    join(
                        "loop",
                        &["i", "acc"],
                        if_(
                            ge(var("i"), var("len")),
                            concat_reversed(var("acc")),
                            let_(
                                "w",
                                app(
                                    "__emet_utf8_char_width",
                                    vec![str_byte_at(var("s"), var("i"))],
                                ),
                                jump(
                                    "loop",
                                    vec![
                                        add(var("i"), var("w")),
                                        cons(
                                            var("repl"),
                                            cons(
                                                str_slice(var("s"), var("i"), var("w")),
                                                var("acc"),
                                            ),
                                        ),
                                    ],
                                ),
                            ),
                        ),
                        jump("loop", vec![int(0), cons(var("repl"), nil())]),
                    ),
                ),
                app(
                    "__emet_text_replace",
                    vec![var("needle"), var("repl"), var("s")],
                ),
            ),
        ),
        "__emet_char_chr" => func(
            name,
            &["n"],
            if_(
                in_range(var("n"), 0, 0xD7FF),
                just(var("n")),
                if_(
                    in_range(var("n"), 0xE000, 0x10_FFFF),
                    just(var("n")),
                    nothing(),
                ),
            ),
        ),
        "__emet_char_is_digit" => func(name, &["c"], in_range(var("c"), '0' as i64, '9' as i64)),
        "__emet_char_is_oct_digit" => {
            func(name, &["c"], in_range(var("c"), '0' as i64, '7' as i64))
        }
        "__emet_char_is_hex_digit" => func(
            name,
            &["c"],
            hex_digit(|_| bool_lit(true), || bool_lit(false)),
        ),
        "__emet_char_digit_to_int" => func(name, &["c"], hex_digit(just, nothing)),
        "__emet_char_int_to_digit" => func(
            name,
            &["n"],
            if_(
                in_range(var("n"), 0, 9),
                just(add(var("n"), int('0' as i64))),
                if_(
                    in_range(var("n"), 10, 15),
                    just(add(var("n"), int('a' as i64 - 10))),
                    nothing(),
                ),
            ),
        ),
        // A symbol is the string of its name after a colon.
        "__emet_symbol_name" => func(
            name,
            &["s"],
            str_slice(var("s"), int(1), sub(str_len(var("s")), int(1))),
        ),
        "__emet_symbol_from_string" => func(name, &["s"], str_append(str_lit(":"), var("s"))),
        // The constructors of a `Vec` are those of a list. A `Vec` that these functions
        // receive is not empty, and two of them have the same length, by their types.
        "__emet_vec_head" => func(
            name,
            &["xs"],
            case_list(var("xs"), match_fail(), "hd", "tl", var("hd")),
        ),
        "__emet_vec_tail" => func(
            name,
            &["xs"],
            case_list(var("xs"), match_fail(), "hd", "tl", var("tl")),
        ),
        "__emet_vec_index" => func(
            name,
            &["xs", "at"],
            join(
                "loop",
                &["cur", "i"],
                case_list(
                    var("cur"),
                    match_fail(),
                    "hd",
                    "tl",
                    FrontendExpr::Case {
                        scrutinee: Box::new(var("i")),
                        alts: vec![
                            FrontendAlt {
                                tag: 0,
                                ctor_name: "FZ".to_owned(),
                                bindings: Vec::new(),
                                body: var("hd"),
                            },
                            FrontendAlt {
                                tag: 1,
                                ctor_name: "FS".to_owned(),
                                bindings: vec!["next".to_owned()],
                                body: jump("loop", vec![var("tl"), var("next")]),
                            },
                        ],
                        default: None,
                    },
                ),
                jump("loop", vec![var("xs"), var("at")]),
            ),
        ),
        "__emet_vec_last" => func(
            name,
            &["xs"],
            case_list(
                var("xs"),
                match_fail(),
                "hd0",
                "tl0",
                join(
                    "loop",
                    &["last", "cur"],
                    case_list(
                        var("cur"),
                        var("last"),
                        "hd",
                        "tl",
                        jump("loop", vec![var("hd"), var("tl")]),
                    ),
                    jump("loop", vec![var("hd0"), var("tl0")]),
                ),
            ),
        ),
        "__emet_vec_init" => func(
            name,
            &["xs"],
            case_list(
                var("xs"),
                match_fail(),
                "hd0",
                "tl0",
                join(
                    "loop",
                    &["last", "cur", "acc"],
                    case_list(
                        var("cur"),
                        app("__emet_list_prepend_reversed", vec![var("acc"), nil()]),
                        "hd",
                        "tl",
                        jump(
                            "loop",
                            vec![var("hd"), var("tl"), cons(var("last"), var("acc"))],
                        ),
                    ),
                    jump("loop", vec![var("hd0"), var("tl0"), nil()]),
                ),
            ),
        ),
        "__emet_vec_zip" => vec_zip(
            name,
            &["xs", "ys"],
            make_con(0, "__Tuple2", vec![var("x"), var("y")]),
        ),
        "__emet_vec_zip_with" => vec_zip(
            name,
            &["f", "xs", "ys"],
            call_closure(var("f"), vec![var("x"), var("y")]),
        ),
        // The type of a `Fin` does not hold its bound at run time, so no Emet body has the
        // type of `Fin.fromInt`.
        "__emet_fin_from_int" => func(
            name,
            &["bound", "val"],
            if_(
                lt(var("val"), int(0)),
                nothing(),
                if_(
                    ge(var("val"), var("bound")),
                    nothing(),
                    join(
                        "loop",
                        &["k", "acc"],
                        if_(
                            eq(var("k"), int(0)),
                            just(var("acc")),
                            jump(
                                "loop",
                                vec![sub(var("k"), int(1)), make_con(1, "FS", vec![var("acc")])],
                            ),
                        ),
                        jump("loop", vec![var("val"), make_con(0, "FZ", vec![])]),
                    ),
                ),
            ),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::STD_HELPERS;
    use crate::compiler::byte_text_lowering::build_helper;

    #[test]
    fn every_std_helper_is_built_with_the_arity_of_its_builtin() {
        for h in STD_HELPERS {
            let arity = crate::stdlib::lookup_by_canonical(h.builtin)
                .unwrap_or_else(|| panic!("`{}` is not exported", h.builtin))
                .arity;
            let func = build_helper(h.helper).unwrap_or_else(|| panic!("no `{}`", h.helper));
            assert_eq!(h.params.len(), arity, "{}", h.builtin);
            assert_eq!(func.params.len(), arity, "{}", h.helper);
        }
    }
}
