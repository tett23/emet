//! Emet ADR 0165: the elements of values are shared and dropped in a loop.

use super::*;

const DEPTH: usize = 100_000;

type Wrap = fn(RuntimeVal) -> RuntimeVal;

fn data(fields: Fields) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: "T".to_owned(),
        ctor_name: "C".to_owned(),
        type_module: None,
        fields,
        field_names: None,
        test_registration: None,
    }
}

fn nested(depth: usize, wrap: impl Fn(RuntimeVal) -> RuntimeVal) -> RuntimeVal {
    (0..depth).fold(RuntimeVal::Unit, |val, _| wrap(val))
}

#[test]
fn adr0165_i4_drops_deep_values_on_a_small_stack() {
    let wraps: [(&str, Wrap); 5] = [
        ("tuple", |v| RuntimeVal::Tuple(fields![RuntimeVal::Unit, v])),
        ("constructor", |v| data(fields![v])),
        ("partial application", |v| RuntimeVal::BuiltinFn {
            name: "f".to_owned(),
            arity: 2,
            args: fields![v],
        }),
        ("tuple in a list", |v| {
            RuntimeVal::Tuple(fields![vec_to_list_val(vec![v])])
        }),
        ("tuple in a thunk", |v| {
            RuntimeVal::Tuple(fields![RuntimeVal::Thunk(ResolvedThunk::Lazy(
                MemoCellInner::new_cell(ThunkState::Done(v)),
            ))])
        }),
    ];
    for (name, wrap) in wraps {
        thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || drop(nested(DEPTH, wrap)))
            .unwrap()
            .join()
            .unwrap_or_else(|_| panic!("{name}"));
    }
}

#[test]
fn adr0165_i3_shared_fields_are_copied_before_a_change() {
    let mut a = fields![RuntimeVal::Bool(true)];
    let b = a.clone();
    a[0] = RuntimeVal::Bool(false);
    assert!(matches!(a[0], RuntimeVal::Bool(false)));
    assert!(matches!(b.clone().into_vec()[..], [RuntimeVal::Bool(true)]));
    assert!(matches!(b[0], RuntimeVal::Bool(true)));
}

#[test]
fn adr0165_i1_empty_fields_do_not_allocate() {
    assert!(fields![].0.is_none());
    assert!(Vec::new().into_iter().collect::<Fields>().0.is_none());
    assert!(matches!(
        public_value(&data(fields![])),
        Value::Data { fields, .. } if fields.is_empty()
    ));
}

#[test]
fn adr0165_i1_threads_share_the_elements() {
    let program = Program::from_module(&Module::default());
    let tree = nested(60, |v| data(fields![v.clone(), v]));
    let frozen = freeze_runtime_val(&tree);
    let FrozenVal::Data { fields, .. } = &frozen else {
        panic!("a tree")
    };
    let [
        FrozenVal::Data { fields: a, .. },
        FrozenVal::Data { fields: b, .. },
    ] = &fields[..]
    else {
        panic!("two trees")
    };
    assert!(Arc::ptr_eq(a, b));
    let RuntimeVal::Data { fields, .. } =
        thaw_frozen_val(&frozen, &program, &mut Restored::default())
    else {
        panic!("a tree")
    };
    let [
        RuntimeVal::Data { fields: a, .. },
        RuntimeVal::Data { fields: b, .. },
    ] = &fields[..]
    else {
        panic!("two trees")
    };
    assert!(Rc::ptr_eq(a.0.as_ref().unwrap(), b.0.as_ref().unwrap()));
}

/// A comparison that starts again counts only the pairs behind the ones that it
/// counted before, also through a builtin that runs another one.
#[test]
fn adr0165_i2_counts_each_pair_once() {
    let meter = StepMeter::new(100, None);
    let pairs = |n: u64| (0..n).try_for_each(|_| meter.tick_pair()).unwrap();
    let ((), counted) = meter.count_pairs_from(0, || pairs(3));
    assert_eq!((counted, meter.steps()), (3, 3));
    let ((), counted) = meter.count_pairs_from(counted, || {
        pairs(1);
        let ((), inner) = meter.count_pairs_from(0, || pairs(4));
        assert_eq!(inner, 4);
        pairs(1);
    });
    assert_eq!((counted, meter.steps()), (6, 6));
    pairs(2);
    assert_eq!(meter.steps(), 8);
    assert!((0..93).try_for_each(|_| meter.tick()).is_err());
}
