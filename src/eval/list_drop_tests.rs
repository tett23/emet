use super::*;

#[test]
fn drop_deep_cons_list_on_small_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut list = Rc::new(ListCell::nil());
            for _ in 0..200_000 {
                list = Rc::new(ListCell::cons(RuntimeVal::Unit, list));
            }
            drop(list);
        })
        .expect("spawn test thread");
    handle.join().expect("thread should not stack overflow");
}

#[test]
fn drop_deep_append_tree_on_small_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let leaf = Rc::new(ListCell::cons(RuntimeVal::Unit, Rc::new(ListCell::nil())));
            let mut left_skewed = Rc::clone(&leaf);
            for _ in 0..100_000 {
                left_skewed = Rc::new(ListCell::append(left_skewed, Rc::clone(&leaf)));
            }
            drop(left_skewed);

            let mut right_skewed = Rc::clone(&leaf);
            for _ in 0..100_000 {
                right_skewed = Rc::new(ListCell::append(Rc::clone(&leaf), right_skewed));
            }
            drop(right_skewed);
        })
        .expect("spawn test thread");
    handle.join().expect("thread should not stack overflow");
}

#[test]
fn drop_shared_tail_preserves_surviving_list() {
    let mut shared = Rc::new(ListCell::nil());
    for i in 0..10_000 {
        shared = Rc::new(ListCell::cons(RuntimeVal::Int(BigInt::from_i64(i)), shared));
    }
    let branch_a = Rc::new(ListCell::cons(
        RuntimeVal::Int(BigInt::from_i64(-1)),
        Rc::clone(&shared),
    ));
    let branch_b = Rc::new(ListCell::cons(
        RuntimeVal::Int(BigInt::from_i64(-2)),
        shared,
    ));
    drop(branch_a);

    let vals = list_cell_to_vec(&branch_b);
    assert_eq!(vals.len(), 10_001);
}

#[test]
fn adr0134_drop_long_lazy_stream_on_small_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut list = Rc::new(ListCell::nil());
            for _ in 0..200_000 {
                let rest = ResolvedThunk::Lazy(MemoCellInner::new_cell(ThunkState::Done(
                    RuntimeVal::List(list),
                )));
                list = Rc::new(ListCell::cons(
                    RuntimeVal::Unit,
                    Rc::new(ListCell::lazy(rest)),
                ));
            }
            drop(list);
        })
        .expect("spawn test thread");
    handle.join().expect("thread should not stack overflow");
}
