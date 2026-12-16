use super::*;

fn int(n: i64) -> RuntimeVal {
    RuntimeVal::Int(BigInt::from_i64(n))
}

fn public_bytes(bytes: &[u8]) -> Value {
    Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        type_module: None,
        fields: vec![Value::List(
            bytes
                .iter()
                .map(|&b| Value::Nat(BigNat::from_u64(u64::from(b))))
                .collect(),
        )],
        field_names: None,
    }
}

#[test]
fn adr0051_i2_freeze_and_slice() {
    let program = Program::from_module(&Module::default());
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    let input: Vec<u8> = (0..(1 << 20)).map(|i| i as u8).collect();
    let base = pack_bytes(input.as_slice());
    let selected = machine
        .eval_builtin_fn("Bytes.slice", &[int(9), int(14), base.clone()])
        .unwrap();
    assert_eq!(runtime_to_value(&selected), public_bytes(&input[9..14]));

    let frozen = freeze_runtime_val(&selected, &mut BTreeSet::new());
    let (RuntimeVal::Bytes(base), RuntimeVal::Bytes(selected), FrozenVal::Bytes(frozen_slice)) =
        (base, selected, &frozen)
    else {
        panic!("runtime and frozen Bytes must have packed storage");
    };
    for slice in [&selected, frozen_slice] {
        assert!(base.shares_buffer(slice));
        assert_eq!(slice.byte_range(), 9..14);
    }
    std::thread::spawn(move || {
        let program = Program::from_module(&Module::default());
        let RuntimeVal::Bytes(thawed) = thaw_frozen_val(&frozen, &program) else {
            panic!("restored Bytes must have packed storage");
        };
        assert!(base.shares_buffer(&thawed));
        assert_eq!(thawed.byte_range(), 9..14);
        assert_eq!(thawed.as_slice(), &input[9..14]);
        assert_eq!(show_frozen_val(&frozen), "Bytes [9, 10, 11, 12, 13]");
    })
    .join()
    .unwrap();
}

#[test]
fn adr0051_i3_a2_public_round_trip() {
    let program = Program::from_module(&Module::default());
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    for raw in [vec![], vec![255], vec![0, 1, 2, 3]] {
        let public = public_bytes(&raw);
        let packed = value_to_runtime(public.clone());
        assert!(matches!(packed, RuntimeVal::Bytes(_)));
        assert_eq!(runtime_to_value(&packed), public);
        assert_eq!(
            runtime_to_value(
                &machine
                    .eval_builtin_fn("Bytes.length", std::slice::from_ref(&packed))
                    .unwrap()
            ),
            Value::Int(BigInt::from_i64(raw.len() as i64)),
        );
        assert_eq!(
            runtime_to_value(
                &machine
                    .eval_builtin_fn("Bytes.null", std::slice::from_ref(&packed))
                    .unwrap()
            ),
            Value::Bool(raw.is_empty()),
        );
        let range = machine
            .eval_builtin_fn("Bytes.slice", &[int(-1), int(2), packed.clone()])
            .unwrap();
        let read = &raw[..raw.len().min(2)];
        assert_eq!(runtime_to_value(&range), public_bytes(read));
        let inverted = machine
            .eval_builtin_fn("Bytes.slice", &[int(2), int(1), packed])
            .unwrap();
        assert_eq!(runtime_to_value(&inverted), public_bytes(&[]));
    }
    let imported = Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        type_module: Some("package::Other".to_owned()),
        fields: vec![Value::List(vec![Value::Nat(BigNat::from_u64(42))])],
        field_names: None,
    };
    let other_type = value_to_runtime(imported.clone());
    assert!(matches!(other_type, RuntimeVal::Data { .. }));
    assert_eq!(runtime_to_value(&other_type), imported);

    let malformed = Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        type_module: None,
        fields: vec![Value::List(vec![Value::Nat(BigNat::from_u64(256))])],
        field_names: None,
    };
    let legacy = value_to_runtime(malformed.clone());
    assert_eq!(runtime_to_value(&legacy), malformed);
    let error = machine
        .eval_builtin_fn("Bytes.length", &[legacy])
        .unwrap_err();
    assert_eq!(error.code().as_str(), "E02101");
}

#[test]
fn adr0051_a2_bytes_return_spread_is_charged_as_list() {
    let source = r#"
import std::Bytes
pub main :: Bytes
main = Bytes.slice 1 3 (Bytes.fromString "abcd")
"#;
    let evaluate = |max_return_spread| {
        compile_and_eval(
            "packed.emet",
            source,
            "main",
            vec![],
            &EvalConfig {
                max_return_spread: Some(max_return_spread),
                ..EvalConfig::default()
            },
        )
    };
    assert_eq!(evaluate(6).unwrap().value, public_bytes(b"bc"));
    assert_eq!(
        evaluate(5).unwrap_err().resolve()[0].code().as_str(),
        "E04107"
    );
}
