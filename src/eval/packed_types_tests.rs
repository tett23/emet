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
        let frozen = freeze_runtime_val(&converted);
        let RuntimeVal::ByteString(thawed) =
            thaw_frozen_val(&frozen, &program, &mut Restored::default())
        else {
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
            public_value(&RuntimeVal::ByteString(thawed)),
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
    let frozen = freeze_runtime_val(&stripped);
    std::thread::spawn(move || {
        let program = Program::from_module(&Module::default());
        let RuntimeVal::Text(thawed) = thaw_frozen_val(&frozen, &program, &mut Restored::default())
        else {
            panic!("expected a packed Text")
        };
        assert!(base.shares_buffer(&thawed));
        assert_eq!(thawed.byte_range(), 2..8);
        assert_eq!(thawed.as_str(), "é𐐀");
    })
    .join()
    .unwrap();
}

fn packed_views(value: RuntimeVal) -> Vec<RuntimeVal> {
    match value {
        RuntimeVal::Data { fields, .. } => fields.into_iter().flat_map(packed_views).collect(),
        RuntimeVal::Tuple(items) => items.into_iter().flat_map(packed_views).collect(),
        view @ (RuntimeVal::ByteString(_) | RuntimeVal::Text(_)) => vec![view],
        _ => vec![],
    }
}

#[test]
fn adr0045_i2_slices_share_buffer() {
    let program = Program::from_module(&Module::default());
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    let int = |n: i64| RuntimeVal::Int(BigInt::from_i64(n));
    let raw: Vec<u8> = (0..(1 << 20)).map(|i| i as u8).collect();
    let bytes = ByteSlice::new(raw.clone());
    let len = raw.len();
    for (name, args, expected) in [
        ("ByteString.take", vec![int(3)], vec![(0, 3)]),
        ("ByteString.drop", vec![int(3)], vec![(3, len)]),
        ("ByteString.splitAt", vec![int(3)], vec![(0, 3), (3, len)]),
        ("ByteString.tail", vec![], vec![(1, len)]),
        ("ByteString.init", vec![], vec![(0, len - 1)]),
        ("ByteString.uncons", vec![], vec![(1, len)]),
    ] {
        let args = args
            .into_iter()
            .chain([RuntimeVal::ByteString(bytes.clone())])
            .collect();
        let ranges: Vec<_> = packed_views(packed_builtin(&mut machine, name, args))
            .into_iter()
            .map(|view| {
                let RuntimeVal::ByteString(view) = view else {
                    panic!("{name} must return ByteString views")
                };
                assert!(bytes.shares_buffer(&view), "{name}");
                assert_eq!(view.as_slice(), &raw[view.byte_range()], "{name}");
                (view.byte_range().start, view.byte_range().end)
            })
            .collect();
        assert_eq!(ranges, expected, "{name}");
    }
    let text = TextSlice::new(" 日本語のテキスト ");
    for (name, args, expected) in [
        ("Text.take", vec![int(2)], vec!["日本"]),
        ("Text.drop", vec![int(2)], vec!["語のテキスト "]),
        ("Text.splitAt", vec![int(2)], vec![" 日", "本語のテキスト "]),
        ("Text.tail", vec![], vec!["日本語のテキスト "]),
        ("Text.init", vec![], vec![" 日本語のテキスト"]),
        ("Text.strip", vec![], vec!["日本語のテキスト"]),
        ("Text.uncons", vec![], vec!["日本語のテキスト "]),
    ] {
        let input = match name {
            "Text.take" | "Text.drop" => text.slice_bytes(1, text.as_str().len()),
            _ => text.clone(),
        };
        let args = args.into_iter().chain([RuntimeVal::Text(input)]).collect();
        let views: Vec<_> = packed_views(packed_builtin(&mut machine, name, args))
            .into_iter()
            .map(|view| {
                let RuntimeVal::Text(view) = view else {
                    panic!("{name} must return Text views")
                };
                assert!(text.shares_buffer(&view), "{name}");
                let range = view.byte_range();
                assert!(
                    text.as_str().is_char_boundary(range.start)
                        && text.as_str().is_char_boundary(range.end),
                    "{name}"
                );
                view.as_str().to_owned()
            })
            .collect();
        assert_eq!(views, expected, "{name}");
    }
}
