//! Shared operations for the evaluator and mSSA VM packed values.

use std::cmp::Ordering;
use std::rc::Rc;

use crate::containers::AvlSeqNode;
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::numeric::{BigInt, BigNat, NumericError, WorkMeter};

use super::{ByteSlice, TextSlice};

mod bytes;
mod case_folding;
mod standard;
mod text;

pub(crate) use bytes::{append as append_bytes, read_bytes, show_bytes};
pub(crate) use standard::{is_evaluator_builtin, vm_builtin};
pub(crate) use text::{append as append_text, read_text, show_text};

pub(crate) enum PackedRef<'a> {
    Bytes(&'a ByteSlice),
    ByteString(&'a ByteSlice),
    Text(&'a TextSlice),
    String(&'a str),
    Symbol(&'a str),
    Nat(&'a BigNat),
    Int(&'a BigInt),
    Char(char),
    Bool(bool),
    Other,
}

pub(crate) enum PackedAtom<V> {
    Bytes(ByteSlice),
    ByteString(ByteSlice),
    Text(TextSlice),
    String(String),
    Symbol(String),
    Nat(BigNat),
    Int(BigInt),
    Char(char),
    Bool(bool),
    List(Vec<V>),
    Tuple(Vec<V>),
    Maybe(Option<V>),
    Ordering(Ordering),
}

pub(crate) trait PackedValue: Clone {
    fn packed_ref(&self) -> PackedRef<'_>;
    fn list_items(&self) -> Option<Vec<Self>>;
    fn from_packed(atom: PackedAtom<Self>) -> Self;
    fn tuple_items(&self) -> Option<&[Self]>;
    /// The constructor and the fields of a value of a data type.
    fn data(&self) -> Option<(&str, &[Self])>;
    /// A value of the standard data type `type_name`.
    fn from_data(type_name: &str, ctor_name: &str, tag: u32, fields: Vec<Self>) -> Self;
    fn seq(&self) -> Option<&Rc<AvlSeqNode<Self>>>;
    fn from_seq(tree: Rc<AvlSeqNode<Self>>) -> Self;
}

type PackedResult<V> = Result<V, Box<Diagnostic>>;

pub(crate) fn dispatch_packed_builtin<V: PackedValue>(
    name: &str,
    args: &[V],
    meter: &mut impl WorkMeter,
    mut invoke: impl FnMut(&V, Vec<V>) -> PackedResult<V>,
) -> Option<PackedResult<V>> {
    let (module, op) = name.rsplit_once('.')?;
    Some(match module {
        "ByteString" => bytes::byte_string(op, args, &mut invoke),
        "ByteString.Char8" => bytes::char8(op, args, meter),
        "Text" => text::text(op, args, &mut invoke),
        "Text.Encoding" => text::encoding(op, args),
        "String" => standard::string_fn(name, op, args, &mut invoke),
        "Char" => standard::char_fn(name, op, args),
        "Symbol" => standard::symbol_fn(name, op, args),
        "List" => standard::list_fn(name, op, args, &mut invoke),
        "NonEmpty" => standard::non_empty_fn(name, op, args, &mut invoke),
        "Either" => standard::partition_eithers(name, args),
        "Tree" => standard::tree_fn(name, op, args, &mut invoke),
        "Vec" => standard::vec_fn(name, op, args, &mut invoke),
        "Fin" => standard::fin_fn(name, op, args),
        "Sequence" => standard::sequence_fn(name, op, args, &mut invoke),
        _ => return None,
    })
}

fn packed_order<V: PackedValue>(op: &str, a: &V, b: &V, ordering: Ordering) -> V {
    match op {
        "__compare" => V::from_packed(PackedAtom::Int(BigInt::from_i64(ordering as i64))),
        "__ordering" => V::from_packed(PackedAtom::Ordering(ordering)),
        "__min" if ordering != Ordering::Greater => a.clone(),
        "__max" if ordering != Ordering::Less => a.clone(),
        _ => b.clone(),
    }
}

fn packed_error(message: impl Into<String>) -> Box<Diagnostic> {
    packed_diagnostic("E02101", message)
}

fn packed_number_error(err: &NumericError) -> Box<Diagnostic> {
    packed_diagnostic(err.code(), err.to_string())
}

fn packed_diagnostic(code: &'static str, message: impl Into<String>) -> Box<Diagnostic> {
    Box::new(Diagnostic::error(
        DiagnosticCode::from_static(code),
        Span::new("<packed>", 1, 1, ByteRange::new(0, 0)),
        message,
    ))
}

fn expect_byte_string<V: PackedValue>(value: &V) -> PackedResult<&ByteSlice> {
    match value.packed_ref() {
        PackedRef::ByteString(bytes) => Ok(bytes),
        _ => Err(packed_error("expected ByteString")),
    }
}

fn expect_text<V: PackedValue>(value: &V) -> PackedResult<&TextSlice> {
    match value.packed_ref() {
        PackedRef::Text(text) => Ok(text),
        _ => Err(packed_error("expected Text")),
    }
}

fn expect_string<V: PackedValue>(value: &V) -> PackedResult<&str> {
    match value.packed_ref() {
        PackedRef::String(text) => Ok(text),
        _ => Err(packed_error("expected String")),
    }
}

fn expect_char<V: PackedValue>(value: &V) -> PackedResult<char> {
    match value.packed_ref() {
        PackedRef::Char(ch) => Ok(ch),
        _ => Err(packed_error("expected Char")),
    }
}

fn expect_bool<V: PackedValue>(value: &V) -> PackedResult<bool> {
    match value.packed_ref() {
        PackedRef::Bool(value) => Ok(value),
        _ => Err(packed_error("packed predicate must return Bool")),
    }
}

fn expect_list<V: PackedValue>(value: &V) -> PackedResult<Vec<V>> {
    value
        .list_items()
        .ok_or_else(|| packed_error("expected List"))
}

fn byte<V: PackedValue>(value: &V) -> PackedResult<u8> {
    index(value)
        .and_then(|n| u8::try_from(n).ok())
        .ok_or_else(|| packed_error("byte value out of range 0..255"))
}

fn index<V: PackedValue>(value: &V) -> Option<usize> {
    match value.packed_ref() {
        PackedRef::Nat(n) => n.to_u64(),
        PackedRef::Int(i) if !i.is_neg() => i.magnitude().to_u64(),
        _ => None,
    }
    .and_then(|n| usize::try_from(n).ok())
}

fn offset<V: PackedValue>(value: &V) -> usize {
    if matches!(value.packed_ref(), PackedRef::Int(i) if i.is_neg()) {
        0
    } else {
        index(value).unwrap_or(usize::MAX)
    }
}

fn byte_value<V: PackedValue>(byte: u8) -> V {
    V::from_packed(PackedAtom::Nat(BigNat::from_u64(u64::from(byte))))
}

fn size_value<V: PackedValue>(size: usize) -> V {
    V::from_packed(PackedAtom::Int(BigInt::from_nat(BigNat::from_u64(
        size as u64,
    ))))
}
