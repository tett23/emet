use super::*;

#[test]
fn adr0045_i4_vm_packed_round_trip() {
    let program = SsaProgram {
        funcs: vec![SsaFunc {
            name: "main".to_owned(),
            is_pub: true,
            params: vec![0],
            return_type: None,
            blocks: vec![SsaBlock {
                id: 0,
                params: vec![],
                insts: vec![],
                term: SsaTerm::TailCall {
                    func: "Text.pack".to_owned(),
                    args: vec![0],
                },
            }],
            num_vregs: 1,
        }],
        ctors: BTreeMap::new(),
        perceus_stats: PerceusStats::default(),
    };
    let result = exec_ssa_program(
        &program,
        "main",
        vec![Value::String("aé界".to_owned())],
        &EvalConfig::default(),
    )
    .unwrap();
    assert_eq!(result.value, Value::Text("aé界".to_owned()));
}

#[test]
fn adr0051_i1_a1_shared_buffer() {
    let program = SsaProgram {
        funcs: vec![],
        ctors: BTreeMap::new(),
        perceus_stats: PerceusStats::default(),
    };
    let config = EvalConfig::default();
    let mut vm = Vm::new(&program, &config);
    for len in [0_usize, 1, 1 << 20] {
        let input: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let start = 1.min(len);
        let end = len.saturating_sub(1).max(start);
        let base = ByteSlice::new(input.as_slice());
        let range = base.slice(start, end);
        let packed = vm
            .call_packed_builtin("ByteString.fromBytes", &[VmVal::Bytes(range)], 0)
            .unwrap();
        let VmVal::ByteString(selected) = &packed else {
            panic!("ByteString.fromBytes must return ByteString");
        };
        assert!(base.shares_buffer(selected));
        assert_eq!(selected.byte_range(), start..end);
        let restored = vm
            .call_packed_builtin("ByteString.toBytes", &[packed], 0)
            .unwrap();
        let VmVal::Bytes(ref restored_slice) = restored else {
            panic!("ByteString.toBytes must return Bytes");
        };
        assert!(base.shares_buffer(restored_slice));
        assert_eq!(restored_slice.byte_range(), start..end);
        assert_eq!(
            vm_to_value(restored),
            crate::runtime::bytes_to_value(&input[start..end])
        );
    }
}

fn compiled(source: &str, args: Vec<Value>) -> Value {
    crate::compiler::compile_and_run_compiled(
        "packed-vm.emet",
        source,
        "main",
        args,
        &EvalConfig::default(),
        &crate::compiler::BuildConfig::default(),
    )
    .unwrap()
    .value
}

#[test]
fn adr0045_i4_vm_callbacks_and_comparisons() {
    let source = r#"
import std::ByteString
import std::Text
pub main :: ByteString -> Text -> (ByteString, Text, Bool, Bool)
main bytes text = (ByteString.map (addByte 1) bytes, Text.map change text, bytes < ByteString.singleton 255, text == Text.pack "aé界")
addByte :: Nat -> Nat -> Nat
addByte x y = x + y
change :: Char -> Char
change 'a' = 'z'
change c = c
"#;
    let values = vec![
        Value::ByteString(vec![1, 128]),
        Value::Text("aé界".to_owned()),
    ];
    assert_eq!(
        compiled(source, values),
        Value::Tuple(vec![
            Value::ByteString(vec![2, 129]),
            Value::Text("zé界".to_owned()),
            Value::Bool(true),
            Value::Bool(true),
        ])
    );
    assert!(
        compare_vm_vals(
            VmVal::Text(TextSlice::new("x")),
            VmVal::String("x".to_owned()),
            &mut StepLimit::new(1),
            &mut Ok,
        )
        .is_err()
    );
}

#[test]
fn adr0045_i4_vm_fold_applies_curried_callbacks() {
    let source = r#"
import std::ByteString
pub main :: ByteString -> (Nat, Nat)
main bytes = (ByteString.foldl' bump 0 bytes, applyClosure (ByteString.foldr step identity bytes))
bump :: Nat -> Nat -> Nat
bump n = add n
add :: Nat -> Nat -> Nat
add x y = x + y
applyClosure :: (Nat -> Nat) -> Nat
applyClosure f = f 0
step :: Nat -> (Nat -> Nat) -> Nat -> Nat
step n next acc = next (n + acc)
identity :: Nat -> Nat
identity n = n
"#;
    let total = Value::Nat(BigNat::from_u64(6));
    assert_eq!(
        compiled(source, vec![Value::ByteString(vec![1, 2, 3])]),
        Value::Tuple(vec![total.clone(), total]),
    );
}

#[test]
fn adr0045_i3_i4_vm_utf8_boundaries_and_decode() {
    let source = r#"
import std::ByteString
import std::Text
import std::Text::Encoding
pub main :: Text -> ByteString -> (Text, Text, Maybe Text)
main text bytes = (Text.take 2 text, Text.Encoding.decodeUtf8Lenient bytes, Text.Encoding.decodeUtf8 bytes)
"#;
    let input = vec![
        Value::Text("aé界".to_owned()),
        Value::ByteString(vec![255, b'a']),
    ];
    assert_eq!(
        compiled(source, input),
        Value::Tuple(vec![
            Value::Text("aé".to_owned()),
            Value::Text("�a".to_owned()),
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Nothing".to_owned(),
                type_module: None,
                fields: vec![],
                field_names: None,
            },
        ]),
    );
}
