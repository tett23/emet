use super::{
    PackedAtom, PackedRef, PackedResult, PackedValue, byte, byte_value, expect_bool,
    expect_byte_string, expect_char, expect_list, expect_string, index, offset, packed_error,
    packed_number_error, size_value,
};
use crate::diagnostic::Diagnostic;
use crate::numeric::{BigInt, WorkMeter};
use crate::packed::ByteSlice;

pub(super) fn byte_string<V: PackedValue>(
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    match (op, args) {
        ("__compare" | "__ordering" | "__min" | "__max", [a, b]) => {
            let order = expect_byte_string(a)?
                .as_slice()
                .cmp(expect_byte_string(b)?.as_slice());
            Ok(super::packed_order(op, a, b, order))
        }
        ("empty", []) => Ok(bytes(Vec::new())),
        ("singleton", [item]) => Ok(bytes(vec![byte(item)?])),
        ("pack", [list]) => {
            let packed = expect_list(list)?
                .iter()
                .map(byte)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(bytes(packed))
        }
        ("unpack", [value]) => {
            let items = expect_byte_string(value)?
                .as_slice()
                .iter()
                .copied()
                .map(byte_value)
                .collect();
            Ok(V::from_packed(PackedAtom::List(items)))
        }
        ("fromBytes", [value]) => match value.packed_ref() {
            PackedRef::Bytes(view) => Ok(V::from_packed(PackedAtom::ByteString(view.clone()))),
            _ => Err(packed_error("expected Bytes")),
        },
        ("toBytes", [value]) => Ok(V::from_packed(PackedAtom::Bytes(
            expect_byte_string(value)?.clone(),
        ))),
        ("__show", [value]) => Ok(V::from_packed(PackedAtom::String(show_bytes(
            expect_byte_string(value)?,
        )))),
        ("__read", [value]) => Ok(V::from_packed(PackedAtom::Maybe(
            read_bytes(expect_string(value)?)
                .map(|view| V::from_packed(PackedAtom::ByteString(view))),
        ))),
        ("null" | "length" | "head" | "last" | "tail" | "init" | "uncons" | "unsnoc", [value]) => {
            measure(op, expect_byte_string(value)?)
        }
        ("index", [value, at]) => Ok(V::from_packed(PackedAtom::Maybe(
            index(at)
                .and_then(|at| expect_byte_string(value).ok()?.as_slice().get(at).copied())
                .map(byte_value),
        ))),
        ("slice", [start, end, value]) => Ok(V::from_packed(PackedAtom::ByteString(
            expect_byte_string(value)?.slice(offset(start), offset(end)),
        ))),
        ("take" | "drop" | "splitAt", [n, value]) => {
            let view = expect_byte_string(value)?;
            Ok(split_at(op, view, offset(n)))
        }
        ("cons", [item, value]) => Ok(bytes(
            std::iter::once(byte(item)?)
                .chain(expect_byte_string(value)?.as_slice().iter().copied())
                .collect(),
        )),
        ("snoc", [value, item]) => Ok(bytes(
            expect_byte_string(value)?
                .as_slice()
                .iter()
                .copied()
                .chain(std::iter::once(byte(item)?))
                .collect(),
        )),
        ("append", [a, b]) => Ok(V::from_packed(PackedAtom::ByteString(append(
            expect_byte_string(a)?,
            expect_byte_string(b)?,
        )))),
        ("concat", [list]) => concat::<V>(list, &[], false),
        ("intercalate", [separator, list]) => {
            concat::<V>(list, expect_byte_string(separator)?.as_slice(), false)
        }
        ("reverse", [value]) => Ok(bytes(
            expect_byte_string(value)?
                .as_slice()
                .iter()
                .rev()
                .copied()
                .collect(),
        )),
        (
            "map" | "filter" | "any" | "all" | "find" | "partition" | "takeWhile" | "dropWhile"
            | "span" | "break" | "splitWith",
            [predicate, value],
        ) => scan(op, predicate, expect_byte_string(value)?, invoke),
        ("foldl'" | "foldr", [callback, initial, value]) => {
            let input = expect_byte_string(value)?.as_slice();
            if op == "foldr" {
                input.iter().rev().try_fold(initial.clone(), |acc, &item| {
                    invoke(callback, vec![byte_value(item), acc])
                })
            } else {
                input.iter().try_fold(initial.clone(), |acc, &item| {
                    invoke(callback, vec![acc, byte_value(item)])
                })
            }
        }
        ("elem" | "notElem", [item, value]) => {
            let found = expect_byte_string(value)?.as_slice().contains(&byte(item)?);
            Ok(V::from_packed(PackedAtom::Bool(found == (op == "elem"))))
        }
        ("split", [separator, value]) => {
            let separator = byte(separator)?;
            split_when(expect_byte_string(value)?, |item| Ok(item == separator))
        }
        (
            "isPrefixOf" | "isSuffixOf" | "isInfixOf" | "stripPrefix" | "stripSuffix",
            [needle, value],
        ) => Ok(search(
            op,
            expect_byte_string(needle)?.as_slice(),
            expect_byte_string(value)?,
        )),
        _ => Err(packed_error("invalid ByteString builtin arguments")),
    }
}

fn bytes<V: PackedValue>(contents: Vec<u8>) -> V {
    V::from_packed(PackedAtom::ByteString(ByteSlice::new(contents)))
}

fn measure<V: PackedValue>(op: &str, view: &ByteSlice) -> PackedResult<V> {
    let data = view.as_slice();
    let len = data.len();
    let at = |i: usize| V::from_packed(PackedAtom::ByteString(view.slice(0, i)));
    let after_first = || V::from_packed(PackedAtom::ByteString(view.slice(1, len)));
    let result = match op {
        "null" => V::from_packed(PackedAtom::Bool(data.is_empty())),
        "length" => size_value(len),
        "head" => V::from_packed(PackedAtom::Maybe(data.first().copied().map(byte_value))),
        "last" => V::from_packed(PackedAtom::Maybe(data.last().copied().map(byte_value))),
        "tail" => V::from_packed(PackedAtom::Maybe((!data.is_empty()).then(after_first))),
        "init" => V::from_packed(PackedAtom::Maybe((!data.is_empty()).then(|| at(len - 1)))),
        "uncons" => V::from_packed(PackedAtom::Maybe(data.first().map(|&item| {
            V::from_packed(PackedAtom::Tuple(vec![byte_value(item), after_first()]))
        }))),
        "unsnoc" => V::from_packed(PackedAtom::Maybe(data.last().map(|&item| {
            V::from_packed(PackedAtom::Tuple(vec![at(len - 1), byte_value(item)]))
        }))),
        _ => return Err(packed_error("unknown ByteString measurement")),
    };
    Ok(result)
}

fn split_at<V: PackedValue>(op: &str, view: &ByteSlice, idx: usize) -> V {
    let take = || V::from_packed(PackedAtom::ByteString(view.slice(0, idx)));
    let drop = || {
        V::from_packed(PackedAtom::ByteString(
            view.slice(idx, view.as_slice().len()),
        ))
    };
    match op {
        "take" | "takeWhile" => take(),
        "drop" | "dropWhile" => drop(),
        _ => V::from_packed(PackedAtom::Tuple(vec![take(), drop()])),
    }
}

pub(crate) fn append(a: &ByteSlice, b: &ByteSlice) -> ByteSlice {
    if a.as_slice().is_empty() {
        return b.clone();
    }
    if b.as_slice().is_empty() {
        return a.clone();
    }
    let mut buf = Vec::with_capacity(a.as_slice().len() + b.as_slice().len());
    buf.extend_from_slice(a.as_slice());
    buf.extend_from_slice(b.as_slice());
    ByteSlice::new(buf)
}

fn concat<V: PackedValue>(input: &V, sep: &[u8], trailing: bool) -> PackedResult<V> {
    let items = expect_list(input)?;
    let mut buf = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i != 0 && !trailing {
            buf.extend_from_slice(sep);
        }
        buf.extend_from_slice(expect_byte_string(item)?.as_slice());
        if trailing {
            buf.extend_from_slice(sep);
        }
    }
    Ok(bytes(buf))
}

fn scan<V: PackedValue>(
    op: &str,
    predicate: &V,
    view: &ByteSlice,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let input = view.as_slice();
    if op == "map" {
        let mapped = input
            .iter()
            .map(|&item| byte(&invoke(predicate, vec![byte_value(item)])?));
        return Ok(bytes(mapped.collect::<Result<Vec<_>, _>>()?));
    }
    let mut applies = |item| expect_bool(&invoke(predicate, vec![byte_value(item)])?);
    if op == "splitWith" {
        return split_when(view, applies);
    }
    let mut yes = Vec::new();
    let mut no = Vec::new();
    for (i, &item) in input.iter().enumerate() {
        let matched = applies(item)?;
        match op {
            "any" if matched => return Ok(V::from_packed(PackedAtom::Bool(true))),
            "all" if !matched => return Ok(V::from_packed(PackedAtom::Bool(false))),
            "find" if matched => {
                return Ok(V::from_packed(PackedAtom::Maybe(Some(byte_value(item)))));
            }
            "takeWhile" | "dropWhile" | "span" | "break" if matched == (op == "break") => {
                return Ok(split_at(op, view, i));
            }
            "filter" | "partition" if matched => yes.push(item),
            "partition" => no.push(item),
            _ => {}
        }
    }
    Ok(match op {
        "any" | "all" => V::from_packed(PackedAtom::Bool(op == "all")),
        "find" => V::from_packed(PackedAtom::Maybe(None)),
        "filter" => bytes(yes),
        "partition" => V::from_packed(PackedAtom::Tuple(vec![bytes(yes), bytes(no)])),
        _ => split_at(op, view, input.len()),
    })
}

fn split_when<V: PackedValue>(
    view: &ByteSlice,
    mut separator: impl FnMut(u8) -> PackedResult<bool>,
) -> PackedResult<V> {
    let mut output = Vec::new();
    let input = view.as_slice();
    if !input.is_empty() {
        let mut start = 0;
        for (end, &item) in input.iter().enumerate() {
            if separator(item)? {
                output.push(V::from_packed(PackedAtom::ByteString(
                    view.slice(start, end),
                )));
                start = end + 1;
            }
        }
        output.push(V::from_packed(PackedAtom::ByteString(
            view.slice(start, input.len()),
        )));
    }
    Ok(V::from_packed(PackedAtom::List(output)))
}

fn search<V: PackedValue>(op: &str, query: &[u8], view: &ByteSlice) -> V {
    let input = view.as_slice();
    let result = match op {
        "isPrefixOf" => input.starts_with(query),
        "isSuffixOf" => input.ends_with(query),
        "isInfixOf" => query.is_empty() || input.windows(query.len()).any(|part| part == query),
        "stripPrefix" => {
            return V::from_packed(PackedAtom::Maybe(input.starts_with(query).then(|| {
                V::from_packed(PackedAtom::ByteString(view.slice(query.len(), input.len())))
            })));
        }
        "stripSuffix" => {
            return V::from_packed(PackedAtom::Maybe(input.ends_with(query).then(|| {
                V::from_packed(PackedAtom::ByteString(
                    view.slice(0, input.len() - query.len()),
                ))
            })));
        }
        _ => unreachable!("byte substring operation"),
    };
    V::from_packed(PackedAtom::Bool(result))
}

pub(super) fn char8<V: PackedValue>(
    op: &str,
    args: &[V],
    meter: &mut impl WorkMeter,
) -> PackedResult<V> {
    let to_latin1 = |ch: char| {
        u8::try_from(u32::from(ch)).map_err(|_| packed_error("Char8 requires a Latin-1 character"))
    };
    match (op, args) {
        ("empty", []) => Ok(bytes(Vec::new())),
        ("singleton", [ch]) => Ok(bytes(vec![to_latin1(expect_char(ch)?)?])),
        ("pack", [value]) => Ok(bytes(
            expect_string(value)?
                .chars()
                .map(to_latin1)
                .collect::<Result<Vec<_>, _>>()?,
        )),
        ("unpack", [value]) => Ok(V::from_packed(PackedAtom::String(
            expect_byte_string(value)?
                .as_slice()
                .iter()
                .copied()
                .map(char::from)
                .collect(),
        ))),
        ("cons", [ch, value]) => Ok(bytes(
            std::iter::once(to_latin1(expect_char(ch)?)?)
                .chain(expect_byte_string(value)?.as_slice().iter().copied())
                .collect(),
        )),
        ("snoc", [value, ch]) => Ok(bytes(
            expect_byte_string(value)?
                .as_slice()
                .iter()
                .copied()
                .chain(std::iter::once(to_latin1(expect_char(ch)?)?))
                .collect(),
        )),
        ("head", [value]) => Ok(char_at(expect_byte_string(value)?, Some(0))),
        ("index", [value, at]) => Ok(char_at(expect_byte_string(value)?, index(at))),
        ("lines", [value]) => {
            let view = expect_byte_string(value)?;
            let mut start = 0;
            let mut out = Vec::new();
            for (end, &item) in view.as_slice().iter().enumerate() {
                if item == b'\n' {
                    out.push(V::from_packed(PackedAtom::ByteString(
                        view.slice(start, end),
                    )));
                    start = end + 1;
                }
            }
            if start < view.as_slice().len() {
                out.push(V::from_packed(PackedAtom::ByteString(
                    view.slice(start, view.as_slice().len()),
                )));
            }
            Ok(V::from_packed(PackedAtom::List(out)))
        }
        ("unlines", [list]) => concat(list, b"\n", true),
        ("words", [value]) => {
            let view = expect_byte_string(value)?;
            let input = view.as_slice();
            let mut start = 0;
            let mut out = Vec::new();
            for (end, &item) in input.iter().enumerate() {
                if matches!(item, 9..=13 | 32 | 160) {
                    if start < end {
                        out.push(V::from_packed(PackedAtom::ByteString(
                            view.slice(start, end),
                        )));
                    }
                    start = end + 1;
                }
            }
            if start < input.len() {
                out.push(V::from_packed(PackedAtom::ByteString(
                    view.slice(start, input.len()),
                )));
            }
            Ok(V::from_packed(PackedAtom::List(out)))
        }
        ("unwords", [list]) => concat(list, b" ", false),
        ("readInt", [value]) => {
            let view = expect_byte_string(value)?;
            Ok(V::from_packed(PackedAtom::Maybe(
                read_int(view, meter)?.map(|(number, rest)| {
                    V::from_packed(PackedAtom::Tuple(vec![
                        V::from_packed(PackedAtom::Int(number)),
                        V::from_packed(PackedAtom::ByteString(rest)),
                    ]))
                }),
            )))
        }
        _ => Err(packed_error("invalid ByteString.Char8 builtin arguments")),
    }
}

fn char_at<V: PackedValue>(view: &ByteSlice, at: Option<usize>) -> V {
    V::from_packed(PackedAtom::Maybe(
        at.and_then(|at| view.as_slice().get(at))
            .map(|&item| V::from_packed(PackedAtom::Char(char::from(item)))),
    ))
}

/// The number at the start of `view` and the rest of it. `None` when no number is there.
fn read_int(
    view: &ByteSlice,
    meter: &mut impl WorkMeter,
) -> Result<Option<(BigInt, ByteSlice)>, Box<Diagnostic>> {
    let bytes = view.as_slice();
    let sign = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits = bytes[sign..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 {
        return Ok(None);
    }
    let end = sign + digits;
    let raw = std::str::from_utf8(&bytes[..end]).expect("ASCII digits");
    let parsed = BigInt::from_decimal(raw.strip_prefix('+').unwrap_or(raw), meter)
        .map_err(|err| packed_number_error(&err))?;
    Ok(Some((parsed, view.slice(end, bytes.len()))))
}

pub(crate) fn show_bytes(value: &ByteSlice) -> String {
    format!("ByteString {:?}", value.as_slice())
}

pub(crate) fn read_bytes(value: &str) -> Option<ByteSlice> {
    let body = value
        .trim()
        .strip_prefix("ByteString ")?
        .strip_prefix('[')?
        .strip_suffix(']')?;
    let bytes = if body.trim().is_empty() {
        Vec::new()
    } else {
        body.split(',')
            .map(|item| item.trim().parse())
            .collect::<Result<Vec<u8>, _>>()
            .ok()?
    };
    Some(ByteSlice::new(bytes))
}
