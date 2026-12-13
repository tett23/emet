use super::*;

fn packed_builtin(machine: &mut Machine<'_>, name: &str, args: Vec<RuntimeVal>) -> RuntimeVal {
    let Control::ApplyVal { val, .. } = machine
        .eval_builtin_fn_control_inner(name, args, false)
        .unwrap()
    else {
        panic!("expected a packed value from {name}");
    };
    val
}

#[test]
fn adr0051_i1_a1_shared_buffer() {
    let program = Program::from_module(&Module::default());
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    for raw in [vec![], vec![255], (0..(1 << 20)).map(|i| i as u8).collect()] {
        let base = ByteSlice::new(raw);
        let range = match base.as_slice().len() {
            n if n >= 16 => 9..14,
            n => 0..n,
        };
        let selected = base.slice(range.start, range.end);
        let converted = packed_builtin(
            &mut machine,
            "ByteString.fromBytes",
            vec![RuntimeVal::Bytes(selected.clone())],
        );
        let result = packed_builtin(&mut machine, "ByteString.toBytes", vec![converted.clone()]);
        let frozen = freeze_runtime_val(&converted, &mut BTreeSet::new());
        let RuntimeVal::ByteString(thawed) = thaw_frozen_val(&frozen, &program) else {
            panic!("ByteString must preserve its tag")
        };
        let RuntimeVal::Bytes(round_trip) = result else {
            panic!("fromBytes/toBytes must preserve their own tags")
        };
        for view in [&round_trip, &thawed] {
            assert!(base.shares_buffer(view));
            assert_eq!(view.byte_range(), range.clone());
            assert_eq!(view.as_slice(), selected.as_slice());
        }
        assert_eq!(
            runtime_to_value(&RuntimeVal::ByteString(thawed)),
            Value::ByteString(selected.as_slice().to_vec())
        );
    }
}

#[test]
fn adr0051_i2_freeze_and_slice_text_at_utf8_boundaries() {
    let program = Program::from_module(&Module::default());
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    let base = TextSlice::new("  é𐐀あ  ");
    let mut stripped = packed_builtin(
        &mut machine,
        "Text.strip",
        vec![RuntimeVal::Text(base.clone())],
    );
    let RuntimeVal::Text(view) = &stripped else {
        panic!("expected Text")
    };
    assert!(base.shares_buffer(view));
    assert_eq!(view.byte_range(), 2..11);
    let unsnoc = packed_builtin(&mut machine, "Text.unsnoc", vec![stripped]);
    let RuntimeVal::Data { mut fields, .. } = unsnoc else {
        panic!("expected Just")
    };
    let RuntimeVal::Tuple(mut tuple) = fields.pop().unwrap() else {
        panic!("expected pair")
    };
    stripped = tuple.remove(0);
    let frozen = freeze_runtime_val(&stripped, &mut BTreeSet::new());
    std::thread::spawn(move || {
        let program = Program::from_module(&Module::default());
        let RuntimeVal::Text(thawed) = thaw_frozen_val(&frozen, &program) else {
            panic!("expected a packed Text")
        };
        assert!(base.shares_buffer(&thawed));
        assert_eq!(thawed.byte_range(), 2..8);
        assert_eq!(thawed.as_str(), "é𐐀");
    })
    .join()
    .unwrap();
}
