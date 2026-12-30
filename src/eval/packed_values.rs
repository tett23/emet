use std::rc::Rc;

use super::name::Name;
use super::{
    RuntimeVal, list_cell_to_vec, make_just, make_nothing, make_ordering, vec_to_list_val,
};
use crate::containers::AvlSeqNode;
use crate::packed::builtins::{PackedAtom, PackedRef, PackedValue};

impl PackedValue for RuntimeVal {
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
            Self::List(items) => Some(list_cell_to_vec(items)),
            _ => None,
        }
    }

    fn from_packed(atom: PackedAtom<Self>) -> Self {
        match atom {
            PackedAtom::Bytes(value) => Self::Bytes(value),
            PackedAtom::ByteString(value) => Self::ByteString(value),
            PackedAtom::Text(value) => Self::Text(value),
            PackedAtom::String(value) => Self::String(value),
            PackedAtom::Symbol(value) => Self::Symbol(value),
            PackedAtom::Nat(value) => Self::Nat(value),
            PackedAtom::Int(value) => Self::Int(value),
            PackedAtom::Char(value) => Self::Char(value),
            PackedAtom::Bool(value) => Self::Bool(value),
            PackedAtom::List(items) => vec_to_list_val(items),
            PackedAtom::Tuple(items) => Self::Tuple(items.into()),
            PackedAtom::Maybe(value) => value.map_or_else(make_nothing, make_just),
            PackedAtom::Ordering(value) => make_ordering(match value {
                std::cmp::Ordering::Less => "LT",
                std::cmp::Ordering::Equal => "EQ",
                std::cmp::Ordering::Greater => "GT",
            }),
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

    fn from_data(type_name: &str, ctor_name: &str, _tag: u32, fields: Vec<Self>) -> Self {
        Self::Data {
            type_name: Name::from(type_name),
            ctor_name: Name::from(ctor_name),
            type_module: None,
            fields: fields.into(),
            field_names: None,
            test_registration: None,
        }
    }

    fn seq(&self) -> Option<&Rc<AvlSeqNode<Self>>> {
        match self {
            Self::SeqTree(tree) => Some(tree),
            _ => None,
        }
    }

    fn from_seq(tree: Rc<AvlSeqNode<Self>>) -> Self {
        Self::SeqTree(tree)
    }
}
