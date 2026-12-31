//! `String`, `Char`, `Symbol`, and the containers (Emet ADR 0157). The evaluator and the
//! mSSA VM share the functions that take no function; the VM also uses the others, which the
//! evaluator runs in steps so that a callback can perform an effect.

use std::cmp::Ordering;
use std::rc::Rc;

use super::{PackedAtom, PackedRef, PackedResult, PackedValue, offset, packed_error};
use crate::containers::AvlSeqNode;
use crate::numeric::{BigInt, BigNat};

/// Whether the evaluator runs the function `name` here.
pub(crate) fn is_evaluator_builtin(name: &str) -> bool {
    name.starts_with("Sequence.")
        || (["String.", "Char.", "Symbol."]
            .iter()
            .any(|module| name.starts_with(module))
            && !matches!(name, "String.all" | "String.any" | "String.map")
            && vm_builtin(name).is_some())
}

/// The modules whose functions the VM runs here before it looks for a compiled body, which
/// would copy a list for each element.
pub(crate) fn vm_builtin(name: &str) -> Option<(&'static str, usize)> {
    let spec = crate::stdlib::lookup_by_canonical(name)?;
    let (module, op) = spec.canonical.rsplit_once('.')?;
    let here = match module {
        "String" => !matches!(
            op,
            "toUpper" | "toLower" | "fromInt" | "fromNat" | "fromRat" | "toInt" | "toNat"
        ),
        "Char" => matches!(
            op,
            "ord" | "chr" | "isDigit" | "isHexDigit" | "isOctDigit" | "digitToInt" | "intToDigit"
        ),
        "Symbol" | "Sequence" | "Tree" | "Vec" | "Fin" => true,
        "Either" => op == "partitionEithers",
        "NonEmpty" => matches!(
            op,
            "last"
                | "init"
                | "length"
                | "reverse"
                | "map"
                | "foldl1"
                | "foldr1"
                | "cons"
                | "uncons"
                | "append"
        ),
        "List" => matches!(
            op,
            "append"
                | "sortBy"
                | "at"
                | "scanl"
                | "scanl1"
                | "scanr"
                | "scanr1"
                | "splitAt"
                | "span"
                | "break"
                | "zip3"
                | "zipWith3"
                | "unzip3"
                | "partition"
                | "groupBy"
                | "inits"
                | "tails"
                | "nubBy"
                | "deleteBy"
                | "unionBy"
                | "intersectBy"
                | "insertBy"
                | "findIndex"
                | "findIndices"
                | "minimumBy"
                | "maximumBy"
                | "unfoldr"
                | "iterateN"
                | "mapMaybe"
        ),
        _ => false,
    };
    here.then_some((spec.canonical, spec.arity))
}

fn list<V: PackedValue>(items: Vec<V>) -> V {
    V::from_packed(PackedAtom::List(items))
}

fn tuple<V: PackedValue>(items: Vec<V>) -> V {
    V::from_packed(PackedAtom::Tuple(items))
}

fn maybe<V: PackedValue>(value: Option<V>) -> V {
    V::from_packed(PackedAtom::Maybe(value))
}

fn string<V: PackedValue>(value: impl Into<String>) -> V {
    V::from_packed(PackedAtom::String(value.into()))
}

fn character<V: PackedValue>(value: char) -> V {
    V::from_packed(PackedAtom::Char(value))
}

fn boolean<V: PackedValue>(value: bool) -> V {
    V::from_packed(PackedAtom::Bool(value))
}

fn integer<V: PackedValue>(value: usize) -> V {
    V::from_packed(PackedAtom::Int(BigInt::from_i64(
        i64::try_from(value).unwrap_or(i64::MAX),
    )))
}

fn natural<V: PackedValue>(value: usize) -> V {
    V::from_packed(PackedAtom::Nat(BigNat::from_u64(value as u64)))
}

fn wrong<T>(name: &str) -> PackedResult<T> {
    Err(packed_error(format!(
        "`{name}` received a value of another type"
    )))
}

/// The arguments of one call, read with the name of the function for errors.
struct Args<'a, V> {
    name: &'a str,
    args: &'a [V],
}

impl<V: PackedValue> Args<'_, V> {
    fn string(&self, i: usize) -> PackedResult<&str> {
        match self.args[i].packed_ref() {
            PackedRef::String(s) => Ok(s),
            _ => wrong(self.name),
        }
    }

    fn char(&self, i: usize) -> PackedResult<char> {
        match self.args[i].packed_ref() {
            PackedRef::Char(c) => Ok(c),
            _ => wrong(self.name),
        }
    }

    fn list(&self, i: usize) -> PackedResult<Vec<V>> {
        self.args[i]
            .list_items()
            .map_or_else(|| wrong(self.name), Ok)
    }

    fn strings(&self, i: usize) -> PackedResult<Vec<String>> {
        self.list(i)?
            .iter()
            .map(|item| match item.packed_ref() {
                PackedRef::String(s) => Ok(s.to_owned()),
                _ => wrong(self.name),
            })
            .collect()
    }

    /// The integer at `i`, or `None` when it does not fit in 64 bits.
    fn int(&self, i: usize) -> PackedResult<Option<i64>> {
        match self.args[i].packed_ref() {
            PackedRef::Nat(n) => Ok(n.to_u64().and_then(|v| i64::try_from(v).ok())),
            PackedRef::Int(n) => Ok(crate::fixed_int::to_i64(n)),
            _ => wrong(self.name),
        }
    }

    fn index(&self, i: usize) -> PackedResult<Option<usize>> {
        Ok(self.int(i)?.and_then(|v| usize::try_from(v).ok()))
    }

    /// The number of elements to take or to skip. A number outside of 64 bits becomes the
    /// nearest end of the range.
    fn count(&self, i: usize) -> PackedResult<usize> {
        self.int(i)?;
        Ok(offset(&self.args[i]))
    }

    fn seq(&self, i: usize) -> PackedResult<&Rc<AvlSeqNode<V>>> {
        self.args[i].seq().map_or_else(|| wrong(self.name), Ok)
    }
}

fn bool_of<V: PackedValue>(name: &str, value: &V) -> PackedResult<bool> {
    match value.packed_ref() {
        PackedRef::Bool(b) => Ok(b),
        _ => wrong(name),
    }
}

fn ordering_of<V: PackedValue>(name: &str, value: &V) -> PackedResult<Ordering> {
    match value.data() {
        Some(("LT", _)) => Ok(Ordering::Less),
        Some(("EQ", _)) => Ok(Ordering::Equal),
        Some(("GT", _)) => Ok(Ordering::Greater),
        _ => wrong(name),
    }
}

pub(super) fn string_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let a = Args { name, args };
    let strings = |parts: Vec<&str>| list(parts.into_iter().map(string).collect());
    Ok(match op {
        "length" => natural(a.string(0)?.chars().count()),
        "null" => boolean(a.string(0)?.is_empty()),
        "concat" => string(a.strings(0)?.concat()),
        "intercalate" | "join" => string(a.strings(1)?.join(a.string(0)?)),
        "split" => {
            let (sep, s) = (a.string(0)?, a.string(1)?);
            if sep.is_empty() {
                list(s.chars().map(|c| string(c.to_string())).collect())
            } else {
                strings(s.split(sep).collect())
            }
        }
        "lines" => strings(a.string(0)?.lines().collect()),
        "unlines" => {
            let mut out = String::new();
            for line in a.strings(0)? {
                out.push_str(&line);
                out.push('\n');
            }
            string(out)
        }
        "words" => strings(a.string(0)?.split_whitespace().collect()),
        "unwords" => string(a.strings(0)?.join(" ")),
        "trim" => string(a.string(0)?.trim()),
        "startsWith" => boolean(a.string(1)?.starts_with(a.string(0)?)),
        "endsWith" => boolean(a.string(1)?.ends_with(a.string(0)?)),
        "contains" => boolean(a.string(1)?.contains(a.string(0)?)),
        "replace" => string(a.string(2)?.replace(a.string(0)?, a.string(1)?)),
        "chars" => list(a.string(0)?.chars().map(character).collect()),
        "fromChars" => {
            let mut out = String::new();
            for item in a.list(0)? {
                match item.packed_ref() {
                    PackedRef::Char(c) => out.push(c),
                    _ => return wrong(name),
                }
            }
            string(out)
        }
        "take" => string(a.string(1)?.chars().take(a.count(0)?).collect::<String>()),
        "drop" => string(a.string(1)?.chars().skip(a.count(0)?).collect::<String>()),
        "reverse" => string(a.string(0)?.chars().rev().collect::<String>()),
        "append" => string(format!("{}{}", a.string(0)?, a.string(1)?)),
        "fromChar" => string(a.char(0)?.to_string()),
        "map" => {
            let mut out = String::new();
            for c in a.string(1)?.chars() {
                match invoke(&args[0], vec![character(c)])?.packed_ref() {
                    PackedRef::Char(mapped) => out.push(mapped),
                    _ => return wrong(name),
                }
            }
            string(out)
        }
        "all" | "any" => {
            let decides = op == "any";
            for c in a.string(1)?.chars() {
                if bool_of(name, &invoke(&args[0], vec![character(c)])?)? == decides {
                    return Ok(boolean(decides));
                }
            }
            boolean(!decides)
        }
        _ => return unknown(name),
    })
}

pub(super) fn symbol_fn<V: PackedValue>(name: &str, op: &str, args: &[V]) -> PackedResult<V> {
    match (op, args[0].packed_ref()) {
        ("name", PackedRef::Symbol(s)) => Ok(string(s)),
        ("fromString", PackedRef::String(s)) => {
            Ok(V::from_packed(PackedAtom::Symbol(s.to_owned())))
        }
        _ => wrong(name),
    }
}

pub(super) fn char_fn<V: PackedValue>(name: &str, op: &str, args: &[V]) -> PackedResult<V> {
    let a = Args { name, args };
    Ok(match op {
        "ord" => integer(u32::from(a.char(0)?) as usize),
        "chr" => maybe(
            a.int(0)?
                .and_then(|v| u32::try_from(v).ok())
                .and_then(char::from_u32)
                .map(character),
        ),
        "isDigit" => boolean(a.char(0)?.is_ascii_digit()),
        "isHexDigit" => boolean(a.char(0)?.is_ascii_hexdigit()),
        "isOctDigit" => boolean(a.char(0)?.is_digit(8)),
        "digitToInt" => maybe(a.char(0)?.to_digit(16).map(|d| integer(d as usize))),
        "intToDigit" => maybe(
            a.int(0)?
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&d| d < 16)
                .and_then(|d| char::from_digit(d, 16))
                .map(character),
        ),
        _ => return unknown(name),
    })
}

fn unknown<T>(name: &str) -> PackedResult<T> {
    Err(packed_error(format!("`{name}` has no shared definition")))
}

/// `scanl` from `start`, with the accumulated value as the first argument of `f` when
/// `acc_first`.
fn scan<V: PackedValue>(
    f: &V,
    start: V,
    items: impl Iterator<Item = V>,
    acc_first: bool,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<Vec<V>> {
    let mut out = vec![start.clone()];
    let mut acc = start;
    for x in items {
        let args = if acc_first {
            vec![acc, x]
        } else {
            vec![x, acc]
        };
        acc = invoke(f, args)?;
        out.push(acc.clone());
    }
    Ok(out)
}

/// Whether `same` relates one of `items` to `x`; `item_first` gives the order of arguments.
fn any_same<V: PackedValue>(
    name: &str,
    same: &V,
    items: &[V],
    x: &V,
    item_first: bool,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<bool> {
    for item in items {
        let args = if item_first {
            vec![item.clone(), x.clone()]
        } else {
            vec![x.clone(), item.clone()]
        };
        if bool_of(name, &invoke(same, args)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn nub_by<V: PackedValue>(
    name: &str,
    same: &V,
    items: Vec<V>,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<Vec<V>> {
    let mut kept = Vec::new();
    for x in items {
        if !any_same(name, same, &kept, &x, true, invoke)? {
            kept.push(x);
        }
    }
    Ok(kept)
}

/// The merge sort of Emet ADR 0146: the first `n / 2` elements and the rest are sorted, and
/// the merge takes the right element only when the comparison is positive.
fn sort_by<V: PackedValue>(
    name: &str,
    compare: &V,
    mut items: Vec<V>,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<Vec<V>> {
    if items.len() < 2 {
        return Ok(items);
    }
    let right = items.split_off(items.len() / 2);
    let left = sort_by(name, compare, items, invoke)?;
    let right = sort_by(name, compare, right, invoke)?;
    let mut out = Vec::with_capacity(left.len() + right.len());
    let mut left = left.into_iter().peekable();
    let mut right = right.into_iter().peekable();
    while let (Some(l), Some(r)) = (left.peek(), right.peek()) {
        let order = invoke(compare, vec![l.clone(), r.clone()])?;
        let take_right = match order.packed_ref() {
            PackedRef::Int(n) => !n.is_neg() && *n != BigInt::from_i64(0),
            PackedRef::Nat(n) => n.to_u64() != Some(0),
            _ => return wrong(name),
        };
        out.extend(if take_right {
            right.next()
        } else {
            left.next()
        });
    }
    out.extend(left);
    out.extend(right);
    Ok(out)
}

pub(super) fn list_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let a = Args { name, args };
    let pair = |l: Vec<V>, r: Vec<V>| tuple(vec![list(l), list(r)]);
    let f = &args[0];
    Ok(match op {
        "append" => {
            let mut out = a.list(0)?;
            out.extend(a.list(1)?);
            list(out)
        }
        "sortBy" => list(sort_by(name, f, a.list(1)?, invoke)?),
        "at" => maybe(match a.index(0)? {
            Some(i) => a.list(1)?.get(i).cloned(),
            None => None,
        }),
        "scanl" => list(scan(
            f,
            args[1].clone(),
            a.list(2)?.into_iter(),
            true,
            invoke,
        )?),
        "scanl1" => {
            let mut items = a.list(1)?.into_iter();
            match items.next() {
                Some(first) => list(scan(f, first, items, true, invoke)?),
                None => list(Vec::new()),
            }
        }
        "scanr" => {
            let items = a.list(2)?.into_iter().rev();
            let mut out = scan(f, args[1].clone(), items, false, invoke)?;
            out.reverse();
            list(out)
        }
        "scanr1" => {
            let mut items = a.list(1)?.into_iter().rev();
            match items.next() {
                Some(last) => {
                    let mut out = scan(f, last, items, false, invoke)?;
                    out.reverse();
                    list(out)
                }
                None => list(Vec::new()),
            }
        }
        "splitAt" => {
            let mut items = a.list(1)?;
            let rest = items.split_off(a.count(0)?.min(items.len()));
            pair(items, rest)
        }
        "span" | "break" => {
            let mut items = a.list(1)?;
            let mut end = items.len();
            for (i, x) in items.iter().enumerate() {
                if bool_of(name, &invoke(f, vec![x.clone()])?)? == (op == "break") {
                    end = i;
                    break;
                }
            }
            let rest = items.split_off(end);
            pair(items, rest)
        }
        "zip3" => list(
            a.list(0)?
                .into_iter()
                .zip(a.list(1)?)
                .zip(a.list(2)?)
                .map(|((x, y), z)| tuple(vec![x, y, z]))
                .collect(),
        ),
        "zipWith3" => {
            let mut out = Vec::new();
            for ((x, y), z) in a.list(1)?.into_iter().zip(a.list(2)?).zip(a.list(3)?) {
                out.push(invoke(f, vec![x, y, z])?);
            }
            list(out)
        }
        "unzip3" => {
            let (mut xs, mut ys, mut zs) = (Vec::new(), Vec::new(), Vec::new());
            for item in a.list(0)? {
                let Some([x, y, z]) = item.tuple_items() else {
                    return wrong(name);
                };
                xs.push(x.clone());
                ys.push(y.clone());
                zs.push(z.clone());
            }
            tuple(vec![list(xs), list(ys), list(zs)])
        }
        "partition" => {
            let (mut yes, mut no) = (Vec::new(), Vec::new());
            for x in a.list(1)? {
                if bool_of(name, &invoke(f, vec![x.clone()])?)? {
                    yes.push(x);
                } else {
                    no.push(x);
                }
            }
            pair(yes, no)
        }
        "groupBy" => {
            let mut groups: Vec<Vec<V>> = Vec::new();
            for x in a.list(1)? {
                if let Some(group) = groups.last_mut()
                    && bool_of(name, &invoke(f, vec![group[0].clone(), x.clone()])?)?
                {
                    group.push(x);
                } else {
                    groups.push(vec![x]);
                }
            }
            list(groups.into_iter().map(list).collect())
        }
        "inits" => {
            let items = a.list(0)?;
            list(
                (0..=items.len())
                    .map(|n| list(items[..n].to_vec()))
                    .collect(),
            )
        }
        "tails" => {
            let items = a.list(0)?;
            list(
                (0..=items.len())
                    .map(|n| list(items[n..].to_vec()))
                    .collect(),
            )
        }
        "nubBy" => list(nub_by(name, f, a.list(1)?, invoke)?),
        "deleteBy" => {
            let mut items = a.list(2)?;
            for i in 0..items.len() {
                let args = vec![args[1].clone(), items[i].clone()];
                if bool_of(name, &invoke(f, args)?)? {
                    items.remove(i);
                    break;
                }
            }
            list(items)
        }
        "unionBy" => {
            let mut out = a.list(1)?;
            let xs = out.clone();
            for y in nub_by(name, f, a.list(2)?, invoke)? {
                if !any_same(name, f, &xs, &y, true, invoke)? {
                    out.push(y);
                }
            }
            list(out)
        }
        "intersectBy" => {
            let ys = a.list(2)?;
            let mut out = Vec::new();
            for x in a.list(1)? {
                if any_same(name, f, &ys, &x, false, invoke)? {
                    out.push(x);
                }
            }
            list(out)
        }
        "insertBy" => {
            let mut items = a.list(2)?;
            let mut at = items.len();
            for (i, y) in items.iter().enumerate() {
                let order = invoke(f, vec![args[1].clone(), y.clone()])?;
                if ordering_of(name, &order)? != Ordering::Greater {
                    at = i;
                    break;
                }
            }
            items.insert(at, args[1].clone());
            list(items)
        }
        "findIndex" => {
            let mut found = None;
            for (i, x) in a.list(1)?.into_iter().enumerate() {
                if bool_of(name, &invoke(f, vec![x])?)? {
                    found = Some(integer(i));
                    break;
                }
            }
            maybe(found)
        }
        "findIndices" => {
            let mut out = Vec::new();
            for (i, x) in a.list(1)?.into_iter().enumerate() {
                if bool_of(name, &invoke(f, vec![x])?)? {
                    out.push(integer(i));
                }
            }
            list(out)
        }
        "minimumBy" | "maximumBy" => {
            let replaced_when = if op == "minimumBy" {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            let mut items = a.list(1)?.into_iter();
            let mut best = items.next();
            for x in items {
                if let Some(cur) = &best
                    && ordering_of(name, &invoke(f, vec![cur.clone(), x.clone()])?)?
                        == replaced_when
                {
                    best = Some(x);
                }
            }
            maybe(best)
        }
        "unfoldr" => {
            let mut out = Vec::new();
            let mut seed = args[1].clone();
            loop {
                let step = invoke(f, vec![seed])?;
                match step.data() {
                    Some(("Nothing", _)) => break list(out),
                    Some(("Just", [next])) => {
                        let Some([x, rest]) = next.tuple_items() else {
                            return wrong(name);
                        };
                        out.push(x.clone());
                        seed = rest.clone();
                    }
                    _ => return wrong(name),
                }
            }
        }
        "iterateN" => {
            if a.int(0)?.is_none() {
                return Err(packed_error("the length does not fit in 64 bits"));
            }
            let count = a.count(0)?;
            let f = &args[1];
            let mut out = Vec::new();
            while out.len() < count {
                let next = match out.last() {
                    None => args[2].clone(),
                    Some(last) => invoke(f, vec![V::clone(last)])?,
                };
                out.push(next);
            }
            list(out)
        }
        "mapMaybe" => {
            let mut out = Vec::new();
            for x in a.list(1)? {
                let mapped = invoke(f, vec![x])?;
                match mapped.data() {
                    Some(("Nothing", _)) => {}
                    Some(("Just", [value])) => out.push(value.clone()),
                    _ => return wrong(name),
                }
            }
            list(out)
        }
        _ => return unknown(name),
    })
}

fn non_empty_items<V: PackedValue>(name: &str, value: &V) -> PackedResult<Vec<V>> {
    let Some(("NonEmpty", [head, tail])) = value.data() else {
        return wrong(name);
    };
    let mut items = vec![head.clone()];
    items.extend(tail.list_items().map_or_else(|| wrong(name), Ok)?);
    Ok(items)
}

fn non_empty<V: PackedValue>(mut items: Vec<V>) -> V {
    let tail = items.split_off(1);
    items.push(list(tail));
    V::from_data("NonEmpty", "NonEmpty", 0, items)
}

pub(super) fn non_empty_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let items = |i: usize| non_empty_items(name, &args[i]);
    Ok(match op {
        "last" => items(0)?.pop().map_or_else(|| wrong(name), Ok)?,
        "init" => {
            let mut xs = items(0)?;
            xs.pop();
            list(xs)
        }
        "length" => integer(items(0)?.len()),
        "reverse" => {
            let mut xs = items(0)?;
            xs.reverse();
            non_empty(xs)
        }
        "map" => {
            let mut out = Vec::new();
            for x in items(1)? {
                out.push(invoke(&args[0], vec![x])?);
            }
            non_empty(out)
        }
        "foldl1" => {
            let mut xs = items(1)?.into_iter();
            let mut acc = xs.next().map_or_else(|| wrong(name), Ok)?;
            for x in xs {
                acc = invoke(&args[0], vec![acc, x])?;
            }
            acc
        }
        "foldr1" => {
            let mut xs = items(1)?.into_iter().rev();
            let mut acc = xs.next().map_or_else(|| wrong(name), Ok)?;
            for x in xs {
                acc = invoke(&args[0], vec![x, acc])?;
            }
            acc
        }
        "cons" => {
            let mut xs = vec![args[0].clone()];
            xs.extend(items(1)?);
            non_empty(xs)
        }
        "uncons" => {
            let mut xs = items(0)?;
            let tail = xs.split_off(1);
            xs.push(maybe((!tail.is_empty()).then(|| non_empty(tail))));
            tuple(xs)
        }
        "append" => {
            let mut xs = items(0)?;
            xs.extend(items(1)?);
            non_empty(xs)
        }
        _ => return unknown(name),
    })
}

pub(super) fn partition_eithers<V: PackedValue>(name: &str, args: &[V]) -> PackedResult<V> {
    let (mut lefts, mut rights) = (Vec::new(), Vec::new());
    for item in (Args { name, args }).list(0)? {
        match item.data() {
            Some(("Left", [x])) => lefts.push(x.clone()),
            Some(("Right", [y])) => rights.push(y.clone()),
            _ => return wrong(name),
        }
    }
    Ok(tuple(vec![list(lefts), list(rights)]))
}

fn tree_parts<V: PackedValue>(name: &str, tree: &V) -> PackedResult<(V, Vec<V>)> {
    let Some(("Node", [label, forest])) = tree.data() else {
        return wrong(name);
    };
    let children = forest.list_items().map_or_else(|| wrong(name), Ok)?;
    Ok((label.clone(), children))
}

fn unfold_tree<V: PackedValue>(
    name: &str,
    f: &V,
    seed: V,
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let step = invoke(f, vec![seed])?;
    let Some([label, seeds]) = step.tuple_items() else {
        return wrong(name);
    };
    let seeds = seeds.list_items().map_or_else(|| wrong(name), Ok)?;
    let mut children = Vec::with_capacity(seeds.len());
    for seed in seeds {
        children.push(unfold_tree(name, f, seed, invoke)?);
    }
    Ok(V::from_data(
        "Tree",
        "Node",
        0,
        vec![label.clone(), list(children)],
    ))
}

pub(super) fn tree_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    Ok(match op {
        "rootLabel" => tree_parts(name, &args[0])?.0,
        "subForest" => list(tree_parts(name, &args[0])?.1),
        "flatten" => {
            let mut out = Vec::new();
            let mut pending = vec![args[0].clone()];
            while let Some(tree) = pending.pop() {
                let (label, children) = tree_parts(name, &tree)?;
                out.push(label);
                pending.extend(children.into_iter().rev());
            }
            list(out)
        }
        "levels" => {
            let mut out = Vec::new();
            let mut level = vec![args[0].clone()];
            while !level.is_empty() {
                let (mut labels, mut next) = (Vec::new(), Vec::new());
                for tree in &level {
                    let (label, children) = tree_parts(name, tree)?;
                    labels.push(label);
                    next.extend(children);
                }
                out.push(list(labels));
                level = next;
            }
            list(out)
        }
        "unfoldTree" => unfold_tree(name, &args[0], args[1].clone(), invoke)?,
        "unfoldForest" => {
            let mut out = Vec::new();
            for seed in (Args { name, args }).list(1)? {
                out.push(unfold_tree(name, &args[0], seed, invoke)?);
            }
            list(out)
        }
        _ => return unknown(name),
    })
}

fn vec_items<V: PackedValue>(name: &str, value: &V) -> PackedResult<Vec<V>> {
    let mut out = Vec::new();
    let mut cur = value.clone();
    loop {
        let next = match cur.data() {
            Some(("Nil", [])) => return Ok(out),
            Some(("Cons", [x, rest])) => {
                out.push(x.clone());
                rest.clone()
            }
            _ => return wrong(name),
        };
        cur = next;
    }
}

fn vec_of<V: PackedValue>(items: Vec<V>) -> V {
    items
        .into_iter()
        .rev()
        .fold(V::from_data("Vec", "Nil", 0, Vec::new()), |rest, x| {
            V::from_data("Vec", "Cons", 1, vec![x, rest])
        })
}

/// The number of `next` constructors around `zero` in a `Fin` or an `SNat`.
fn unary<V: PackedValue>(name: &str, value: &V, zero: &str, next: &str) -> PackedResult<usize> {
    let mut n = 0;
    let mut cur = value.clone();
    loop {
        let inner = match cur.data() {
            Some((ctor, [])) if ctor == zero => return Ok(n),
            Some((ctor, [inner])) if ctor == next => inner.clone(),
            _ => return wrong(name),
        };
        n += 1;
        cur = inner;
    }
}

pub(super) fn vec_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let a = Args { name, args };
    let items = |i: usize| vec_items(name, &args[i]);
    let some = |v: Option<V>| v.map_or_else(|| wrong(name), Ok);
    Ok(match op {
        "head" => some(items(0)?.into_iter().next())?,
        "last" => some(items(0)?.pop())?,
        "tail" => match args[0].data() {
            Some(("Cons", [_, rest])) => rest.clone(),
            _ => return wrong(name),
        },
        "init" => {
            let mut xs = items(0)?;
            some(xs.pop())?;
            vec_of(xs)
        }
        "append" => {
            let mut xs = items(0)?;
            xs.extend(items(1)?);
            vec_of(xs)
        }
        "zipWith" => {
            let mut out = Vec::new();
            for (x, y) in items(1)?.into_iter().zip(items(2)?) {
                out.push(invoke(&args[0], vec![x, y])?);
            }
            vec_of(out)
        }
        "zip" => vec_of(
            items(0)?
                .into_iter()
                .zip(items(1)?)
                .map(|(x, y)| tuple(vec![x, y]))
                .collect(),
        ),
        "index" => some(
            items(0)?
                .into_iter()
                .nth(unary(name, &args[1], "FZ", "FS")?),
        )?,
        "safeIndex" => maybe(match a.index(1)? {
            Some(i) => items(0)?.into_iter().nth(i),
            None => None,
        }),
        "toList" => list(items(0)?),
        "length" => integer(items(0)?.len()),
        "map" => {
            let mut out = Vec::new();
            for x in items(1)? {
                out.push(invoke(&args[0], vec![x])?);
            }
            vec_of(out)
        }
        "reverse" => {
            let mut xs = items(0)?;
            xs.reverse();
            vec_of(xs)
        }
        "foldl" => {
            let mut acc = args[1].clone();
            for x in items(2)? {
                acc = invoke(&args[0], vec![acc, x])?;
            }
            acc
        }
        "foldr" => {
            let mut acc = args[1].clone();
            for x in items(2)?.into_iter().rev() {
                acc = invoke(&args[0], vec![x, acc])?;
            }
            acc
        }
        "snoc" => {
            let mut xs = items(0)?;
            xs.push(args[1].clone());
            vec_of(xs)
        }
        "replicate" => vec_of(vec![args[1].clone(); unary(name, &args[0], "SZ", "SS")?]),
        "withReplicate" => maybe(match a.index(0)? {
            Some(n) => Some(invoke(&args[2], vec![vec_of(vec![args[1].clone(); n])])?),
            None => None,
        }),
        _ => return unknown(name),
    })
}

fn fin_below<V: PackedValue>(bound: Option<usize>, value: Option<usize>) -> V {
    maybe(match (bound, value) {
        (Some(bound), Some(value)) if value < bound => Some(
            (0..value).fold(V::from_data("Fin", "FZ", 0, Vec::new()), |inner, _| {
                V::from_data("Fin", "FS", 1, vec![inner])
            }),
        ),
        _ => None,
    })
}

pub(super) fn fin_fn<V: PackedValue>(name: &str, op: &str, args: &[V]) -> PackedResult<V> {
    let a = Args { name, args };
    Ok(match op {
        "toInt" => integer(unary(name, &args[0], "FZ", "FS")?),
        "fromInt" => fin_below(a.index(0)?, a.index(1)?),
        "fromIntBounded" => fin_below(Some(unary(name, &args[0], "SZ", "SS")?), a.index(1)?),
        "weaken" => args[0].clone(),
        _ => return wrong(name),
    })
}

pub(super) fn sequence_fn<V: PackedValue>(
    name: &str,
    op: &str,
    args: &[V],
    invoke: &mut impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> PackedResult<V> {
    let a = Args { name, args };
    let split = |count: usize, tree: &Rc<AvlSeqNode<V>>| {
        let (l, r) = AvlSeqNode::split_at(tree, count);
        (V::from_seq(l), V::from_seq(r))
    };
    Ok(match op {
        "empty" => V::from_seq(AvlSeqNode::empty()),
        "singleton" => V::from_seq(AvlSeqNode::singleton(args[0].clone())),
        "cons" => V::from_seq(AvlSeqNode::cons(args[0].clone(), a.seq(1)?)),
        "snoc" => V::from_seq(AvlSeqNode::snoc(a.seq(0)?, args[1].clone())),
        "append" => V::from_seq(AvlSeqNode::append(a.seq(0)?, a.seq(1)?)),
        "length" => integer(a.seq(0)?.len()),
        "null" => boolean(a.seq(0)?.is_empty()),
        "viewl" => match AvlSeqNode::view_l(a.seq(0)?) {
            Some((x, rest)) => V::from_data("ViewL", "ConsL", 1, vec![x, V::from_seq(rest)]),
            None => V::from_data("ViewL", "EmptyL", 0, Vec::new()),
        },
        "viewr" => match AvlSeqNode::view_r(a.seq(0)?) {
            Some((rest, x)) => V::from_data("ViewR", "SnocR", 1, vec![V::from_seq(rest), x]),
            None => V::from_data("ViewR", "EmptyR", 0, Vec::new()),
        },
        "index" => maybe(a.index(1)?.and_then(|i| args[0].seq()?.get(i))),
        "update" | "adjust" => {
            let (at, tree) = if op == "update" { (0, 2) } else { (1, 2) };
            let tree = a.seq(tree)?;
            match a.index(at)?.and_then(|i| Some((i, tree.get(i)?))) {
                None => V::from_seq(Rc::clone(tree)),
                Some((i, cur)) => {
                    let new = if op == "update" {
                        args[1].clone()
                    } else {
                        invoke(&args[0], vec![cur])?
                    };
                    V::from_seq(AvlSeqNode::update(tree, i, new))
                }
            }
        }
        "take" => split(a.count(0)?, a.seq(1)?).0,
        "drop" => split(a.count(0)?, a.seq(1)?).1,
        "splitAt" => {
            let (l, r) = split(a.count(0)?, a.seq(1)?);
            tuple(vec![l, r])
        }
        "reverse" => V::from_seq(AvlSeqNode::reverse(a.seq(0)?)),
        "fromList" => V::from_seq(AvlSeqNode::from_slice(&a.list(0)?)),
        "toList" => list(a.seq(0)?.to_vec()),
        _ => return unknown(name),
    })
}
