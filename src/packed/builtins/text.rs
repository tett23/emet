use std::cmp::Ordering;
use std::fmt::Write as _;

use super::{
    ByteSlice, PackedAtom, PackedRef, PackedResult, PackedValue, TextSlice, expect_bool,
    expect_byte_string, expect_char, expect_list, expect_string, expect_text, index, offset,
    packed_error, size_value,
};
use crate::diagnostic::DiagnosticBag;
use crate::syntax::{Decl, EqBody, Expr, parse_module};

pub(super) fn text<V: PackedValue>(
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    match (op, args) {
        ("__compare" | "__ordering" | "__min" | "__max", [a, b]) => {
            let order = expect_text(a)?.as_str().cmp(expect_text(b)?.as_str());
            Ok(super::packed_order(op, a, b, order))
        }
        ("empty", []) => Ok(packed("")),
        ("singleton", [value]) => Ok(packed(expect_char(value)?.to_string())),
        ("pack", [value]) => Ok(packed(expect_string(value)?)),
        ("unpack", [value]) => Ok(strings(expect_text(value)?.as_str().to_owned())),
        ("__show", [value]) => Ok(strings(show_text(expect_text(value)?))),
        ("__read", [value]) => Ok(V::from_packed(PackedAtom::Maybe(
            read_text(expect_string(value)?).map(|view| V::from_packed(PackedAtom::Text(view))),
        ))),
        ("null" | "length" | "head" | "last" | "tail" | "init" | "uncons" | "unsnoc", [value]) => {
            measure(op, expect_text(value)?)
        }
        ("compareLength", [value, count]) => {
            let text = expect_text(value)?.as_str();
            let order = if matches!(count.packed_ref(), PackedRef::Int(n) if n.is_neg()) {
                Ordering::Greater
            } else {
                let n = offset(count);
                text.chars().take(n.saturating_add(1)).count().cmp(&n)
            };
            Ok(V::from_packed(PackedAtom::Ordering(order)))
        }
        ("index", [value, at]) => {
            let input = expect_text(value)?.as_str();
            Ok(V::from_packed(PackedAtom::Maybe(
                index(at).and_then(|i| input.chars().nth(i)).map(char_value),
            )))
        }
        ("cons", [c, value]) => {
            let mut out = expect_char(c)?.to_string();
            out.push_str(expect_text(value)?.as_str());
            Ok(packed(out))
        }
        ("snoc", [value, c]) => {
            let mut out = expect_text(value)?.as_str().to_owned();
            out.push(expect_char(c)?);
            Ok(packed(out))
        }
        ("append", [a, b]) => Ok(V::from_packed(PackedAtom::Text(append(
            expect_text(a)?,
            expect_text(b)?,
        )))),
        ("concat", [items]) => concat(items, "", false),
        ("intercalate", [sep, items]) => concat(items, expect_text(sep)?.as_str(), false),
        ("reverse", [value]) => Ok(packed(
            expect_text(value)?
                .as_str()
                .chars()
                .rev()
                .collect::<String>(),
        )),
        (
            "map" | "filter" | "any" | "all" | "find" | "takeWhile" | "dropWhile" | "takeWhileEnd"
            | "dropWhileEnd" | "span" | "break",
            [callback, value],
        ) => scan(op, callback, expect_text(value)?, invoke),
        ("foldl'" | "foldr", [callback, initial, value]) => {
            let mut chars = expect_text(value)?.as_str().chars();
            if op == "foldr" {
                chars.rev().try_fold(initial.clone(), |acc, ch| {
                    invoke(callback, vec![char_value(ch), acc])
                })
            } else {
                chars.try_fold(initial.clone(), |acc, ch| {
                    invoke(callback, vec![acc, char_value(ch)])
                })
            }
        }
        ("take" | "drop" | "splitAt" | "takeEnd" | "dropEnd" | "chunksOf", [n, value]) => {
            let size = offset(n);
            let view = expect_text(value)?;
            let text = view.as_str();
            if op == "chunksOf" {
                return Ok(chunks(view, size));
            }
            let idx = if matches!(op, "takeEnd" | "dropEnd") {
                size.checked_sub(1).map_or(text.len(), |n| {
                    text.char_indices().rev().nth(n).map_or(0, |(i, _)| i)
                })
            } else {
                text.char_indices().nth(size).map_or(text.len(), |(i, _)| i)
            };
            Ok(split_at(op, view, idx))
        }
        (
            "strip" | "stripStart" | "stripEnd" | "lines" | "words" | "toLower" | "toUpper"
            | "toCaseFold",
            [value],
        ) => {
            let view = expect_text(value)?;
            let text = view.as_str();
            Ok(match op {
                "strip" => shared(view, text.trim()),
                "stripStart" => shared(view, text.trim_start()),
                "stripEnd" => shared(view, text.trim_end()),
                "lines" => views(view, text.split_terminator('\n')),
                "words" => views(view, text.split_whitespace()),
                "toLower" => packed(text.to_lowercase()),
                "toUpper" => packed(text.to_uppercase()),
                "toCaseFold" => packed(case_fold(text)),
                _ => unreachable!("text transform"),
            })
        }
        ("unlines", [items]) => concat(items, "\n", true),
        ("unwords", [items]) => concat(items, " ", false),
        (
            "splitOn" | "breakOn" | "breakOnEnd" | "count" | "isPrefixOf" | "isSuffixOf"
            | "isInfixOf" | "stripPrefix" | "stripSuffix",
            [needle, value],
        ) => search(op, expect_text(needle)?.as_str(), expect_text(value)?),
        ("replace", [needle, replacement, value]) => {
            let needle = nonempty_needle(expect_text(needle)?.as_str())?;
            let replacement = expect_text(replacement)?.as_str();
            let input = expect_text(value)?.as_str();
            Ok(packed(input.replace(needle, replacement)))
        }
        ("justifyLeft" | "justifyRight" | "center", [size, ch, value]) => {
            justify(op, offset(size), expect_char(ch)?, expect_text(value)?)
        }
        _ => Err(packed_error("invalid Text builtin arguments")),
    }
}

pub(super) fn encoding<V: PackedValue>(op: &str, args: &[V]) -> PackedResult<V> {
    match (op, args) {
        ("encodeUtf8", [value]) => Ok(V::from_packed(PackedAtom::ByteString(ByteSlice::new(
            expect_text(value)?.as_str().as_bytes(),
        )))),
        ("decodeUtf8", [value]) => Ok(V::from_packed(PackedAtom::Maybe(
            std::str::from_utf8(expect_byte_string(value)?.as_slice())
                .ok()
                .map(packed),
        ))),
        ("decodeUtf8Lenient", [value]) => Ok(packed(
            String::from_utf8_lossy(expect_byte_string(value)?.as_slice()).as_ref(),
        )),
        _ => Err(packed_error("invalid Text.Encoding builtin arguments")),
    }
}

fn packed<V: PackedValue>(s: impl Into<std::sync::Arc<str>>) -> V {
    V::from_packed(PackedAtom::Text(TextSlice::new(s)))
}

fn strings<V: PackedValue>(s: String) -> V {
    V::from_packed(PackedAtom::String(s))
}

fn char_value<V: PackedValue>(ch: char) -> V {
    V::from_packed(PackedAtom::Char(ch))
}

fn view_at<V: PackedValue>(view: &TextSlice, start: usize, end: usize) -> V {
    V::from_packed(PackedAtom::Text(view.slice_bytes(start, end)))
}

fn shared<V: PackedValue>(view: &TextSlice, part: &str) -> V {
    // All callers take substrings from the current view.
    let start = part.as_ptr() as usize - view.as_str().as_ptr() as usize;
    view_at(view, start, start + part.len())
}

fn views<'a, V: PackedValue>(view: &TextSlice, parts: impl Iterator<Item = &'a str>) -> V {
    V::from_packed(PackedAtom::List(
        parts.map(|part| shared(view, part)).collect(),
    ))
}

fn measure<V: PackedValue>(op: &str, view: &TextSlice) -> PackedResult<V> {
    let input = view.as_str();
    let head = || input.chars().next();
    let last = || input.char_indices().next_back();
    let result = match op {
        "null" => V::from_packed(PackedAtom::Bool(input.is_empty())),
        "length" => size_value(input.chars().count()),
        "head" => V::from_packed(PackedAtom::Maybe(head().map(char_value))),
        "last" => V::from_packed(PackedAtom::Maybe(last().map(|(_, ch)| char_value(ch)))),
        "tail" => V::from_packed(PackedAtom::Maybe(
            head().map(|ch| view_at(view, ch.len_utf8(), input.len())),
        )),
        "init" => V::from_packed(PackedAtom::Maybe(last().map(|(i, _)| view_at(view, 0, i)))),
        "uncons" => V::from_packed(PackedAtom::Maybe(head().map(|ch| {
            V::from_packed(PackedAtom::Tuple(vec![
                char_value(ch),
                view_at(view, ch.len_utf8(), input.len()),
            ]))
        }))),
        "unsnoc" => V::from_packed(PackedAtom::Maybe(last().map(|(i, ch)| {
            V::from_packed(PackedAtom::Tuple(vec![view_at(view, 0, i), char_value(ch)]))
        }))),
        _ => return Err(packed_error("unknown Text measurement")),
    };
    Ok(result)
}

fn split_at<V: PackedValue>(op: &str, view: &TextSlice, idx: usize) -> V {
    let left = || view_at(view, 0, idx);
    let right = || view_at(view, idx, view.as_str().len());
    match op {
        "take" | "takeWhile" | "dropEnd" | "dropWhileEnd" => left(),
        "drop" | "dropWhile" | "takeEnd" | "takeWhileEnd" => right(),
        _ => V::from_packed(PackedAtom::Tuple(vec![left(), right()])),
    }
}

fn scan<V: PackedValue>(
    op: &str,
    predicate: &V,
    view: &TextSlice,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let input = view.as_str();
    if op == "map" {
        let chars = input
            .chars()
            .map(|ch| expect_char(&invoke(predicate, vec![char_value(ch)])?));
        return Ok(packed(chars.collect::<Result<String, _>>()?));
    }
    let mut applies = |ch| expect_bool(&invoke(predicate, vec![char_value(ch)])?);
    if matches!(op, "takeWhileEnd" | "dropWhileEnd") {
        for (i, ch) in input.char_indices().rev() {
            if !applies(ch)? {
                return Ok(split_at(op, view, i + ch.len_utf8()));
            }
        }
        return Ok(split_at(op, view, 0));
    }
    let mut filtered = String::new();
    for (i, ch) in input.char_indices() {
        let matches = applies(ch)?;
        match op {
            "any" if matches => return Ok(V::from_packed(PackedAtom::Bool(true))),
            "all" if !matches => return Ok(V::from_packed(PackedAtom::Bool(false))),
            "find" if matches => {
                return Ok(V::from_packed(PackedAtom::Maybe(Some(char_value(ch)))));
            }
            "filter" if matches => filtered.push(ch),
            "takeWhile" | "dropWhile" | "span" | "break" if matches == (op == "break") => {
                return Ok(split_at(op, view, i));
            }
            _ => {}
        }
    }
    Ok(match op {
        "any" | "all" => V::from_packed(PackedAtom::Bool(op == "all")),
        "find" => V::from_packed(PackedAtom::Maybe(None)),
        "filter" => packed(filtered),
        _ => split_at(op, view, input.len()),
    })
}

fn chunks<V: PackedValue>(view: &TextSlice, size: usize) -> V {
    let input = view.as_str();
    let mut output = Vec::new();
    if size != 0 && !input.is_empty() {
        let mut start = 0;
        for (count, (end, _)) in input.char_indices().enumerate().skip(1) {
            if count % size == 0 {
                output.push(view_at(view, start, end));
                start = end;
            }
        }
        output.push(view_at(view, start, input.len()));
    }
    V::from_packed(PackedAtom::List(output))
}

fn nonempty_needle(needle: &str) -> PackedResult<&str> {
    if needle.is_empty() {
        Err(packed_error("Text search pattern must not be empty"))
    } else {
        Ok(needle)
    }
}

fn search<V: PackedValue>(op: &str, needle: &str, view: &TextSlice) -> PackedResult<V> {
    let input = view.as_str();
    let result = match op {
        "isPrefixOf" => V::from_packed(PackedAtom::Bool(input.starts_with(needle))),
        "isSuffixOf" => V::from_packed(PackedAtom::Bool(input.ends_with(needle))),
        "isInfixOf" => V::from_packed(PackedAtom::Bool(input.contains(needle))),
        "stripPrefix" => V::from_packed(PackedAtom::Maybe(
            input.strip_prefix(needle).map(|part| shared(view, part)),
        )),
        "stripSuffix" => V::from_packed(PackedAtom::Maybe(
            input.strip_suffix(needle).map(|part| shared(view, part)),
        )),
        "splitOn" => views(view, input.split(nonempty_needle(needle)?)),
        "breakOn" => split_at(
            op,
            view,
            input.find(nonempty_needle(needle)?).unwrap_or(input.len()),
        ),
        "breakOnEnd" => {
            let needle = nonempty_needle(needle)?;
            split_at(
                op,
                view,
                input.rfind(needle).map_or(0, |i| i + needle.len()),
            )
        }
        "count" => size_value(input.matches(nonempty_needle(needle)?).count()),
        _ => unreachable!("text substring operation"),
    };
    Ok(result)
}

fn justify<V: PackedValue>(
    op: &str,
    width: usize,
    fill: char,
    view: &TextSlice,
) -> PackedResult<V> {
    let text = view.as_str();
    let extra = width.saturating_sub(text.chars().count());
    if extra == 0 {
        return Ok(V::from_packed(PackedAtom::Text(view.clone())));
    }
    let left = match op {
        "justifyLeft" => 0,
        "justifyRight" => extra,
        _ => extra / 2,
    };
    let bytes = extra
        .checked_mul(fill.len_utf8())
        .and_then(|n| n.checked_add(text.len()))
        .ok_or_else(|| packed_error("Text justification width is too large"))?;
    let mut out = String::new();
    out.try_reserve_exact(bytes)
        .map_err(|_| packed_error("Text justification width is too large"))?;
    out.extend(std::iter::repeat_n(fill, left));
    out.push_str(text);
    out.extend(std::iter::repeat_n(fill, extra - left));
    Ok(packed(out))
}

pub(crate) fn append(a: &TextSlice, b: &TextSlice) -> TextSlice {
    if a.as_str().is_empty() {
        return b.clone();
    }
    if b.as_str().is_empty() {
        return a.clone();
    }
    let mut out = String::with_capacity(a.as_str().len() + b.as_str().len());
    out.push_str(a.as_str());
    out.push_str(b.as_str());
    TextSlice::new(out)
}

fn concat<V: PackedValue>(values: &V, sep: &str, trailing: bool) -> PackedResult<V> {
    let parts = expect_list(values)?;
    let mut out = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx != 0 && !trailing {
            out.push_str(sep);
        }
        out.push_str(expect_text(part)?.as_str());
        if trailing {
            out.push_str(sep);
        }
    }
    Ok(packed(out))
}

fn case_fold(input: &str) -> String {
    use super::case_folding::FOLDS;
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match FOLDS.binary_search_by_key(&ch, |(key, _)| *key) {
            Ok(idx) => out.push_str(FOLDS[idx].1),
            Err(_) => out.push(ch),
        }
    }
    out
}

pub(crate) fn show_text(value: &TextSlice) -> String {
    let mut out = String::with_capacity(value.as_str().len() + 2);
    out.push('"');
    for ch in value.as_str().chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

pub(crate) fn read_text(raw: &str) -> Option<TextSlice> {
    let source = format!("text = {}\n", raw.trim());
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("<Text read>", &source, &mut diagnostics)?;
    let [decl] = module.decls.as_slice() else {
        return None;
    };
    let Decl::FunEq(eq) = &decl.node else {
        return None;
    };
    let EqBody::Simple(body) = &eq.body else {
        return None;
    };
    if let Expr::String(text) = &body.node
        && eq.where_clauses.is_empty()
        && !diagnostics.has_errors(false)
    {
        Some(TextSlice::new(text.clone()))
    } else {
        None
    }
}
