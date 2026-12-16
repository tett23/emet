use std::cmp::Ordering;

use super::{VmRc, VmVal, bytes};
use crate::packed::builtins::{PackedAtom, PackedRef, PackedValue};

pub(super) fn builtin_name(name: &str) -> Option<(&'static str, usize)> {
    match name {
        "Text.__read" => return Some(("Text.__read", 1)),
        "Text.__show" => return Some(("Text.__show", 1)),
        "ByteString.__read" => return Some(("ByteString.__read", 1)),
        "ByteString.__show" => return Some(("ByteString.__show", 1)),
        "ByteString.__compare" => return Some(("ByteString.__compare", 2)),
        "ByteString.__ordering" => return Some(("ByteString.__ordering", 2)),
        "ByteString.__min" => return Some(("ByteString.__min", 2)),
        "ByteString.__max" => return Some(("ByteString.__max", 2)),
        "Text.__compare" => return Some(("Text.__compare", 2)),
        "Text.__ordering" => return Some(("Text.__ordering", 2)),
        "Text.__min" => return Some(("Text.__min", 2)),
        "Text.__max" => return Some(("Text.__max", 2)),
        _ => {}
    }
    let spec = crate::stdlib::lookup_by_canonical(name)?;
    matches!(
        spec.module,
        "ByteString" | "ByteString.Char8" | "Text" | "Text.Encoding"
    )
    .then_some((spec.canonical, spec.arity))
}

impl PackedValue for VmVal {
    fn packed_ref(&self) -> PackedRef<'_> {
        match self {
            Self::Bytes(value) => PackedRef::Bytes(value),
            Self::ByteString(value) => PackedRef::ByteString(value),
            Self::Text(value) => PackedRef::Text(value),
            Self::String(value) => PackedRef::String(value),
            Self::Nat(value) => PackedRef::Nat(value),
            Self::Int(value) => PackedRef::Int(value),
            Self::Char(value) => PackedRef::Char(*value),
            Self::Bool(value) => PackedRef::Bool(*value),
            _ => PackedRef::Other,
        }
    }

    fn list_items(&self) -> Option<Vec<Self>> {
        match self {
            Self::List(items) => Some(items.clone()),
            _ => None,
        }
    }

    fn from_packed(atom: PackedAtom<Self>) -> Self {
        match atom {
            PackedAtom::Bytes(bytes) => Self::Bytes(bytes),
            PackedAtom::ByteString(bytes) => Self::ByteString(bytes),
            PackedAtom::Text(text) => Self::Text(text),
            PackedAtom::String(string) => Self::String(string),
            PackedAtom::Nat(nat) => Self::Nat(nat),
            PackedAtom::Int(int) => Self::Int(int),
            PackedAtom::Char(ch) => Self::Char(ch),
            PackedAtom::Bool(boolean) => Self::Bool(boolean),
            PackedAtom::List(items) => Self::List(items),
            PackedAtom::Tuple(items) => Self::Tuple(items),
            PackedAtom::Maybe(value) => bytes::maybe(value),
            PackedAtom::Ordering(order) => {
                let (ctor_name, tag) = match order {
                    Ordering::Less => ("LT", 0),
                    Ordering::Equal => ("EQ", 1),
                    Ordering::Greater => ("GT", 2),
                };
                Self::Data {
                    type_name: "Ordering".to_owned(),
                    type_module: None,
                    tag,
                    ctor_name: ctor_name.to_owned(),
                    field_names: None,
                    fields: Vec::new(),
                    rc: VmRc::none(),
                }
            }
        }
    }
}
