use std::cmp::Ordering;
use std::rc::Rc;

use super::{VmRc, VmVal, bytes};
use crate::containers::AvlSeqNode;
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
            Self::Symbol(value) => PackedRef::Symbol(value),
            Self::Nat(value) => PackedRef::Nat(value),
            Self::Int(value) => PackedRef::Int(value),
            Self::Char(value) => PackedRef::Char(*value),
            Self::Bool(value) => PackedRef::Bool(*value),
            _ => PackedRef::Other,
        }
    }

    fn list_items(&self) -> Option<Vec<Self>> {
        match self {
            Self::List(items) => Some(items.to_vec()),
            _ => None,
        }
    }

    fn from_packed(atom: PackedAtom<Self>) -> Self {
        match atom {
            PackedAtom::Bytes(bytes) => Self::Bytes(bytes),
            PackedAtom::ByteString(bytes) => Self::ByteString(bytes),
            PackedAtom::Text(text) => Self::Text(text),
            PackedAtom::String(string) => Self::String(string),
            PackedAtom::Symbol(name) => Self::Symbol(name),
            PackedAtom::Nat(nat) => Self::Nat(nat),
            PackedAtom::Int(int) => Self::Int(int),
            PackedAtom::Char(ch) => Self::Char(ch),
            PackedAtom::Bool(boolean) => Self::Bool(boolean),
            PackedAtom::List(items) => Self::List(items.into()),
            PackedAtom::Tuple(items) => Self::Tuple(items.into()),
            PackedAtom::Maybe(value) => bytes::maybe(value),
            PackedAtom::Ordering(order) => {
                let (ctor_name, tag) = match order {
                    Ordering::Less => ("LT", 0),
                    Ordering::Equal => ("EQ", 1),
                    Ordering::Greater => ("GT", 2),
                };
                Self::from_data("Ordering", ctor_name, tag, Vec::new())
            }
        }
    }

    fn tuple_items(&self) -> Option<&[Self]> {
        match self {
            Self::Tuple(items) => Some(items),
            _ => None,
        }
    }

    fn data(&self) -> Option<(&str, &[Self])> {
        match self {
            Self::Data {
                ctor_name, fields, ..
            } => Some((ctor_name, fields)),
            _ => None,
        }
    }

    fn from_data(type_name: &str, ctor_name: &str, tag: u32, fields: Vec<Self>) -> Self {
        Self::Data {
            type_name: type_name.to_owned(),
            type_module: None,
            tag,
            ctor_name: ctor_name.to_owned(),
            field_names: None,
            fields: fields.into(),
            rc: VmRc::none(),
        }
    }

    fn seq(&self) -> Option<&Rc<AvlSeqNode<Self>>> {
        match self {
            Self::Seq(tree) => Some(tree),
            _ => None,
        }
    }

    fn from_seq(tree: Rc<AvlSeqNode<Self>>) -> Self {
        Self::Seq(tree)
    }
}
