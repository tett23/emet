use std::borrow::Cow;

use super::{VmRc, VmVal, to_numeric, vm_err};
use crate::diagnostic::Diagnostic;
use crate::numeric::{BigInt, BigNat};
use crate::packed::ByteSlice;

type VmResult = Result<VmVal, Box<Diagnostic>>;

pub(super) fn builtin_name(name: &str) -> Option<&'static str> {
    let spec = crate::stdlib::lookup_by_canonical(name)?;
    (spec.module == "Bytes").then_some(spec.canonical)
}

pub(super) fn eval_builtin(name: &str, args: &[VmVal]) -> VmResult {
    match (name, args) {
        ("Bytes.empty", []) => Ok(VmVal::Bytes(ByteSlice::new(&[][..]))),
        ("Bytes.singleton", [val]) => Ok(VmVal::Bytes(ByteSlice::new(&[byte(val)?][..]))),
        ("Bytes.fromList", [VmVal::List(items)]) => {
            let bytes = items.iter().map(byte).collect::<Result<Vec<_>, _>>()?;
            Ok(VmVal::Bytes(ByteSlice::new(bytes)))
        }
        ("Bytes.toList", [value]) => Ok(as_vm_list(&unpack(value)?)),
        ("Bytes.fromString", [VmVal::String(s)]) => Ok(VmVal::Bytes(ByteSlice::new(s.as_bytes()))),
        ("Bytes.toString", [value]) => {
            let bytes = unpack(value)?;
            Ok(maybe(
                std::str::from_utf8(&bytes)
                    .ok()
                    .map(|s| VmVal::String(s.to_owned())),
            ))
        }
        ("Bytes.length", [value]) => Ok(VmVal::Int(BigInt::from_i64(unpack(value)?.len() as i64))),
        ("Bytes.null", [value]) => Ok(VmVal::Bool(unpack(value)?.is_empty())),
        ("Bytes.concat", [a, b]) => concat([a, b]),
        ("Bytes.concatList", [VmVal::List(items)]) => concat(items.iter()),
        ("Bytes.slice", [start, end, value]) => {
            let start = offset(start);
            let end = offset(end);
            let bytes = match value {
                VmVal::Bytes(bytes) => bytes.slice(start, end),
                _ => ByteSlice::new(unpack(value)?.into_owned()).slice(start, end),
            };
            Ok(VmVal::Bytes(bytes))
        }
        ("Bytes.index", [value, index]) => {
            let bytes = unpack(value)?;
            let found = int(index)
                .filter(|&i| i >= 0)
                .and_then(|i| bytes.get(i as usize))
                .map(|&b| as_vm_nat(b));
            Ok(maybe(found))
        }
        ("Bytes.sha256", [value]) => {
            let bytes = unpack(value)?;
            let digest = crate::runtime::crypto::Sha256::digest(&bytes);
            Ok(VmVal::Bytes(ByteSlice::new(digest.as_slice())))
        }
        _ => Err(vm_err("E02101", format!("invalid arguments for `{name}`"))),
    }
}

fn concat<'a>(values: impl IntoIterator<Item = &'a VmVal>) -> VmResult {
    let mut out = Vec::new();
    for value in values {
        out.extend_from_slice(&unpack(value)?);
    }
    Ok(VmVal::Bytes(ByteSlice::new(out)))
}

fn int(value: &VmVal) -> Option<i64> {
    let value = to_numeric(value)?.widen_to_int()?;
    let magnitude = i64::try_from(value.magnitude().to_u64()?).ok()?;
    Some(if value.is_neg() {
        -magnitude
    } else {
        magnitude
    })
}

fn offset(value: &VmVal) -> usize {
    int(value).filter(|&i| i > 0).map_or(0, |i| i as usize)
}

fn byte(value: &VmVal) -> Result<u8, Box<Diagnostic>> {
    let n = int(value).ok_or_else(|| vm_err("E02101", "byte value must be an integer 0..255"))?;
    u8::try_from(n).map_err(|_| vm_err("E02101", "byte value out of range 0..255"))
}

fn as_vm_nat(byte: u8) -> VmVal {
    VmVal::Nat(BigNat::from_u64(u64::from(byte)))
}

pub(super) fn maybe(value: Option<VmVal>) -> VmVal {
    let (name, tag, fields) = match value {
        Some(value) => ("Just", 1, vec![value]),
        None => ("Nothing", 0, Vec::new()),
    };
    VmVal::Data {
        type_name: "Maybe".to_owned(),
        type_module: None,
        tag,
        ctor_name: name.to_owned(),
        field_names: None,
        fields: fields.into(),
        rc: VmRc::none(),
    }
}

pub(super) fn as_vm_list(bytes: &[u8]) -> VmVal {
    VmVal::List(bytes.iter().copied().map(as_vm_nat).collect())
}

pub(super) fn as_vm_data(bytes: &ByteSlice) -> VmVal {
    VmVal::Data {
        type_name: "Bytes".to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: "Bytes".to_owned(),
        field_names: None,
        fields: vec![as_vm_list(bytes.as_slice())].into(),
        rc: VmRc::none(),
    }
}

fn unpack(value: &VmVal) -> Result<Cow<'_, [u8]>, Box<Diagnostic>> {
    match value {
        VmVal::Bytes(bytes) => Ok(Cow::Borrowed(bytes.as_slice())),
        VmVal::Data {
            type_name, fields, ..
        } if type_name == "Bytes" => match fields.as_slice() {
            [VmVal::List(items)] => items
                .iter()
                .map(byte)
                .collect::<Result<Vec<_>, _>>()
                .map(Cow::Owned),
            [_] => Err(vm_err("E02101", "corrupt Bytes payload")),
            _ => Err(vm_err("E02101", "expected Bytes")),
        },
        _ => Err(vm_err("E02101", "expected Bytes")),
    }
}
