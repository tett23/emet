use super::name::Name;
use super::names;
use super::std_ho;
use super::{
    Control, EvalRes, Fields, LazySpec, Machine, MemoCell, MemoCellInner, ResolvedThunk,
    RuntimeVal, StdHoState, StepResult, ThunkState, list_cell_to_vec, make_just, make_nothing,
    pack_non_empty, runtime_val_type_name, vec_to_list_val,
};
use super::{applicative_pure_for_head, extract_foldable_elems, list_uncons, type_expr_head_name};
use std::rc::Rc;
use std::sync::Arc;

fn closure(name: &str, args: Vec<RuntimeVal>, remaining: usize) -> RuntimeVal {
    RuntimeVal::BuiltinFn {
        name: Name::from(name),
        arity: args.len() + remaining,
        args: args.into(),
    }
}

pub(super) fn wrapper(type_name: &str, constructor: &str, value: RuntimeVal) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::from(type_name),
        ctor_name: Name::from(constructor),
        type_module: None,
        fields: crate::eval::fields![value],
        field_names: None,
        test_registration: None,
    }
}

fn unary_field(value: &RuntimeVal) -> Option<RuntimeVal> {
    let RuntimeVal::Data { fields, .. } = value else {
        return None;
    };
    let [value] = fields.as_slice() else {
        return None;
    };
    Some(value.clone())
}

fn identity() -> RuntimeVal {
    closure("Function.id", vec![], 1)
}

fn compose(outer: RuntimeVal, inner: RuntimeVal) -> RuntimeVal {
    closure("Function.compose", vec![outer, inner], 1)
}

/// The feedback cell of a fixpoint. Only the typeclass continuation writes it,
/// so it has no guard and no expression, and requesting it before it is
/// written is `E04102` (Emet ADR 0081).
fn cycled_thunk() -> (MemoCell<LazySpec>, RuntimeVal) {
    let cell = MemoCellInner::new_cell(ThunkState::Busy {
        spec: LazySpec::Knot,
        owner: std::thread::current().id(),
        guard: std::sync::Weak::new(),
    });
    (
        Arc::clone(&cell),
        RuntimeVal::Thunk(ResolvedThunk::Lazy(cell)),
    )
}

fn return_value(val: RuntimeVal, tail: bool) -> EvalRes<Control> {
    Ok(Control::ApplyVal { val, tail })
}

fn kleisli_fun(value: &RuntimeVal) -> Option<RuntimeVal> {
    (runtime_val_type_name(value) == Some("Kleisli"))
        .then(|| unary_field(value))
        .flatten()
}

fn monad_head(fun: &RuntimeVal) -> Option<String> {
    match fun {
        RuntimeVal::PartialFn { fn_def, .. } => {
            fn_def.return_type.as_ref().and_then(type_expr_head_name)
        }
        RuntimeVal::PartialCtor { type_name, .. } => Some(type_name.to_string()),
        RuntimeVal::BuiltinFn { args, .. } => args.first().and_then(|arg| match arg {
            RuntimeVal::String(tag) => Some(tag.clone()),
            _ => None,
        }),
        _ => None,
    }
}

fn arrow_closure(operation: &str, args: &[RuntimeVal]) -> RuntimeVal {
    if let Some(first) = args.first().and_then(kleisli_fun) {
        let monad = monad_head(&first).unwrap_or_else(|| "Maybe".to_owned());
        let mut captured = vec![RuntimeVal::String(monad), first];
        captured.extend(
            args.iter()
                .skip(1)
                .map(|arg| kleisli_fun(arg).unwrap_or_else(|| arg.clone())),
        );
        wrapper("Kleisli", "Kleisli", closure(operation, captured, 1))
    } else {
        let mut captured = vec![RuntimeVal::Unit];
        captured.extend_from_slice(args);
        closure(operation, captured, 1)
    }
}

#[derive(Clone, Debug)]
pub(super) enum Continuation {
    Pair {
        other: RuntimeVal,
        second: bool,
    },
    MapSecond {
        mapper: RuntimeVal,
        value: RuntimeVal,
    },
    Wrap {
        type_name: &'static str,
        constructor: &'static str,
    },
    Fix {
        cell: MemoCell<LazySpec>,
        function: RuntimeVal,
        results: Vec<RuntimeVal>,
    },
    Phantom {
        contramap: RuntimeVal,
        discard: RuntimeVal,
    },
    Loop {
        cell: MemoCell<LazySpec>,
    },
    LoopPair {
        cell: MemoCell<LazySpec>,
    },
    ReaderBind {
        callback: RuntimeVal,
        environment: RuntimeVal,
    },
    KleisliLoop {
        cell: MemoCell<LazySpec>,
        function: RuntimeVal,
        input: RuntimeVal,
        results: Vec<RuntimeVal>,
    },
    MapWith {
        mapper: RuntimeVal,
    },
    BindWith {
        callback: RuntimeVal,
    },
    MapPure {
        monad: String,
    },
    AppendAlternative {
        left: RuntimeVal,
    },
    AlternativeFirst {
        right: RuntimeVal,
        input: RuntimeVal,
    },
}

impl Machine<'_> {
    fn push_typeclass(&mut self, next: Continuation, tail: bool) {
        self.kont.push(std_ho(StdHoState::Typeclassopedia {
            next: Box::new(next),
            tail,
        }));
    }

    pub(super) fn push_identity_wrapper(&mut self, tail: bool) {
        self.push_typeclass(
            Continuation::Wrap {
                type_name: "Identity",
                constructor: "Identity",
            },
            tail,
        );
    }

    pub(super) fn compose_reader(
        &self,
        f: RuntimeVal,
        reader: RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        return_value(compose(f, reader), tail)
    }

    pub(super) fn bind_reader(
        &self,
        reader: RuntimeVal,
        next: RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        return_value(
            closure("__typeclass.bindReader", vec![reader, next], 1),
            tail,
        )
    }

    fn alternative_kind(&self) -> bool {
        self.target_type_hints
            .last()
            .is_some_and(|hint| hint.head == "List")
    }

    fn choice(&self, left: &RuntimeVal, right: &RuntimeVal) -> EvalRes<RuntimeVal> {
        match (left, right) {
            (RuntimeVal::List(l), RuntimeVal::List(r)) => {
                let mut left = list_cell_to_vec(l);
                left.extend(list_cell_to_vec(r));
                Ok(vec_to_list_val(left))
            }
            (
                RuntimeVal::Data {
                    type_name: ltype,
                    ctor_name: lctor,
                    ..
                },
                RuntimeVal::Data {
                    type_name: rtype, ..
                },
            ) if ltype == "Maybe" && rtype == "Maybe" => {
                Ok(if lctor == "Nothing" { right } else { left }.clone())
            }
            _ => Err(Self::err(
                "E02114",
                "no Alternative instance for runtime arguments",
            )),
        }
    }

    fn comonad_extract(&self, value: &RuntimeVal) -> EvalRes<RuntimeVal> {
        match value {
            RuntimeVal::Tuple(items) if items.len() == 2 => Ok(items[1].clone()),
            RuntimeVal::Data {
                type_name, fields, ..
            } if matches!(type_name.as_str(), "NonEmpty" | "Identity") && !fields.is_empty() => {
                Ok(fields[0].clone())
            }
            _ => Err(Self::err(
                "E02114",
                "no Comonad instance for runtime argument",
            )),
        }
    }

    fn comonad_duplicate(&self, value: &RuntimeVal) -> EvalRes<RuntimeVal> {
        match value {
            RuntimeVal::Tuple(items) if items.len() == 2 => {
                Ok(RuntimeVal::Tuple(crate::eval::fields![
                    items[0].clone(),
                    value.clone()
                ]))
            }
            RuntimeVal::Data { type_name, .. } if type_name == "Identity" => {
                Ok(wrapper("Identity", "Identity", value.clone()))
            }
            RuntimeVal::Data {
                type_name, fields, ..
            } if type_name == "NonEmpty" => {
                let [_, RuntimeVal::List(rest)] = fields.as_slice() else {
                    return Err(Self::err("E02101", "corrupt NonEmpty tail"));
                };
                let mut suffixes = vec![value.clone()];
                let mut remaining = Rc::clone(rest);
                while let Some((head, tail)) = list_uncons(&remaining) {
                    suffixes.push(RuntimeVal::Data {
                        type_name: Name::of(&"NonEmpty"),
                        ctor_name: Name::of(&"NonEmpty"),
                        type_module: None,
                        fields: crate::eval::fields![head, RuntimeVal::List(Rc::clone(&tail))],
                        field_names: None,
                        test_registration: None,
                    });
                    remaining = tail;
                }
                pack_non_empty(suffixes)
            }
            _ => Err(Self::err(
                "E02114",
                "no Comonad instance for runtime argument",
            )),
        }
    }

    pub(super) fn eval_typeclassopedia(
        &mut self,
        name: &str,
        args: &[RuntimeVal],
        tail: bool,
    ) -> Option<EvalRes<Control>> {
        let result = match (names::id(name), args) {
            (names::ALTERNATIVE_EMPTY | names::MONAD_PLUS_MZERO, []) => {
                return_value(self.alternative_empty(), tail)
            }
            (names::ALTERNATIVE_ALT | names::MONAD_PLUS_MPLUS, [left, right]) => self
                .choice(left, right)
                .and_then(|val| return_value(val, tail)),
            (names::__TYPECLASS_GUARD_LIST, [RuntimeVal::Bool(condition)]) => {
                let unit = condition.then_some(RuntimeVal::Unit);
                return_value(vec_to_list_val(unit.into_iter().collect()), tail)
            }
            (names::__TYPECLASS_GUARD_MAYBE, [RuntimeVal::Bool(condition)]) => {
                let value = if *condition {
                    make_just(RuntimeVal::Unit)
                } else {
                    make_nothing()
                };
                return_value(value, tail)
            }
            (names::ALTERNATIVE_GUARD, [RuntimeVal::Bool(true)]) => return_value(
                if self.alternative_kind() {
                    vec_to_list_val(vec![RuntimeVal::Unit])
                } else {
                    make_just(RuntimeVal::Unit)
                },
                tail,
            ),
            (names::ALTERNATIVE_GUARD, [RuntimeVal::Bool(false)]) => {
                return_value(self.alternative_empty(), tail)
            }
            (names::__TYPECLASS_ALTERNATIVE_EMPTY_MAYBE, []) => return_value(make_nothing(), tail),
            (names::__TYPECLASS_ALTERNATIVE_EMPTY_LIST, []) => {
                return_value(vec_to_list_val(Vec::new()), tail)
            }
            (names::__TYPECLASS_ALTERNATIVE_FOLD_MAYBE, [value]) => {
                self.asum(value, Some(false), tail)
            }
            (names::__TYPECLASS_ALTERNATIVE_FOLD_LIST, [value]) => {
                self.asum(value, Some(true), tail)
            }
            (names::ALTERNATIVE_OPTIONAL, [value]) => self.optional(value, tail),
            (names::ALTERNATIVE_ASUM | names::MONAD_PLUS_MSUM, [value]) => {
                self.asum(value, None, tail)
            }
            (
                names::CONTRAVARIANT_GET_PREDICATE
                | names::CONTRAVARIANT_GET_COMPARISON
                | names::CONTRAVARIANT_GET_EQUIVALENCE
                | names::CONTRAVARIANT_GET_OP
                | names::IDENTITY_RUN_IDENTITY
                | names::ARROW_RUN_KLEISLI,
                [value],
            ) => unary_field(value)
                .ok_or_else(|| Self::err("E02101", "expected a unary constructor"))
                .and_then(|val| return_value(val, tail)),
            (names::CONTRAVARIANT_CONTRAMAP, [mapper, wrapped]) => {
                self.contramap(mapper, wrapped, tail)
            }
            (names::CONTRAVARIANT_PHANTOM, [value]) => self.phantom(value, tail),
            (names::PROFUNCTOR_DIMAP, [before, after, fun]) => return_value(
                compose(after.clone(), compose(fun.clone(), before.clone())),
                tail,
            ),
            (names::PROFUNCTOR_LMAP, [before, fun]) => {
                return_value(compose(fun.clone(), before.clone()), tail)
            }
            (names::PROFUNCTOR_RMAP, [after, fun]) => {
                return_value(compose(after.clone(), fun.clone()), tail)
            }
            (names::BIFUNCTOR_BIMAP, [first, second, value]) => {
                self.bimap(Some(first), Some(second), value, tail)
            }
            (names::BIFUNCTOR_FIRST, [first, value]) => self.bimap(Some(first), None, value, tail),
            (names::BIFUNCTOR_SECOND, [second, value]) => {
                self.bimap(None, Some(second), value, tail)
            }
            (names::COMONAD_EXTRACT, [value]) => self
                .comonad_extract(value)
                .and_then(|val| return_value(val, tail)),
            (names::COMONAD_DUPLICATE, [value]) => self
                .comonad_duplicate(value)
                .and_then(|val| return_value(val, tail)),
            (names::COMONAD_EXTEND, [mapper, value]) => {
                self.comonad_duplicate(value).and_then(|val| {
                    self.eval_builtin_fn_control("Functor.fmap", vec![mapper.clone(), val], tail)
                })
            }
            (names::MONAD_FIX_MFIX, [fun]) => self.mfix(fun.clone(), tail),
            (names::__TYPECLASS_MFIX_READER, [fun, environment]) => {
                self.mfix_reader(fun, environment, tail)
            }
            (names::SEMIGROUPOID_COMP, [outer, inner]) => self.compose_arrows(outer, inner, tail),
            (names::CATEGORY_CID, []) => return_value(self.category_identity(), tail),
            (names::__TYPECLASS_CID_OP, []) => return_value(wrapper("Op", "Op", identity()), tail),
            (_, []) if let Some(monad) = crate::stdlib::category_cid_monad(name) => {
                return_value(Self::arr_kleisli(identity(), monad.to_owned()), tail)
            }
            (names::ARROW_ARR, [fun]) => return_value(self.arr(fun.clone()), tail),
            (names::__TYPECLASS_ARR_FUNCTION, [fun]) => return_value(fun.clone(), tail),
            (_, [fun]) if let Some(monad) = crate::stdlib::arrow_arr_monad(name) => {
                return_value(Self::arr_kleisli(fun.clone(), monad.to_owned()), tail)
            }
            (names::ARROW_FIRST_A, [_]) => {
                return_value(arrow_closure("__typeclass.first", args), tail)
            }
            (names::ARROW_SECOND_A, [_]) => {
                return_value(arrow_closure("__typeclass.second", args), tail)
            }
            (names::ARROW_SPLIT_A, [_, _]) => {
                return_value(arrow_closure("__typeclass.split", args), tail)
            }
            (names::ARROW_FANOUT, [_, _]) => {
                return_value(arrow_closure("__typeclass.fanout", args), tail)
            }
            (names::ARROW_CHOICE_LEFT_A, [_]) => {
                return_value(arrow_closure("__typeclass.left", args), tail)
            }
            (names::ARROW_CHOICE_RIGHT_A, [_]) => {
                return_value(arrow_closure("__typeclass.right", args), tail)
            }
            (names::ARROW_CHOICE_SPLIT_CHOICE, [_, _]) => {
                return_value(arrow_closure("__typeclass.splitChoice", args), tail)
            }
            (names::ARROW_CHOICE_FANIN, [_, _]) => {
                return_value(arrow_closure("__typeclass.fanin", args), tail)
            }
            (names::ARROW_APPLY_APP_A, []) => return_value(self.arrow_apply(), tail),
            (names::__TYPECLASS_APP_FUNCTION, [RuntimeVal::Tuple(items)]) => {
                self.apply_arrow(items, tail)
            }
            (_, []) if let Some(monad) = crate::stdlib::arrow_apply_monad(name) => {
                return_value(Self::kleisli_apply(monad.to_owned()), tail)
            }
            (names::__TYPECLASS_ARROW_ZERO_LIST, []) => {
                return_value(Self::arrow_zero("List".into()), tail)
            }
            (names::__TYPECLASS_ARROW_ZERO_MAYBE, []) => {
                return_value(Self::arrow_zero("Maybe".into()), tail)
            }
            (names::ARROW_LOOP_LOOP_A, [_]) => {
                return_value(arrow_closure("__typeclass.loop", args), tail)
            }
            (names::ARROW_ZERO_ZERO_ARROW, []) => {
                let tag = self
                    .kleisli_monad_hint()
                    .unwrap_or_else(|| "Maybe".to_owned());
                return_value(Self::arrow_zero(tag), tail)
            }
            (names::ARROW_PLUS_PLUS_ARROW, [_, _]) => {
                return_value(arrow_closure("__typeclass.plus", args), tail)
            }
            (names::__TYPECLASS_ARR, [RuntimeVal::String(monad), fun, input]) => {
                self.push_typeclass(
                    Continuation::MapPure {
                        monad: monad.clone(),
                    },
                    tail,
                );
                self.apply_saturated_ctrl(fun.clone(), vec![input.clone()], false)
            }
            (names::__TYPECLASS_BIND_READER, [reader, callback, environment]) => {
                self.push_typeclass(
                    Continuation::ReaderBind {
                        callback: callback.clone(),
                        environment: environment.clone(),
                    },
                    tail,
                );
                self.apply_saturated_ctrl(reader.clone(), vec![environment.clone()], false)
            }
            (names::__TYPECLASS_COMP_KLEISLI, [_, inner, outer, input]) => {
                self.push_typeclass(
                    Continuation::BindWith {
                        callback: outer.clone(),
                    },
                    tail,
                );
                self.apply_saturated_ctrl(inner.clone(), vec![input.clone()], false)
            }
            (
                names::__TYPECLASS_FIRST | names::__TYPECLASS_SECOND,
                [mode, fun, RuntimeVal::Tuple(items)],
            ) => self.arrow_pair(name, mode, fun, items, tail),
            (
                names::__TYPECLASS_SPLIT | names::__TYPECLASS_FANOUT,
                [mode, first, second, input],
            ) => self.arrow_product(name, mode, first, second, input, tail),
            (
                names::__TYPECLASS_LEFT
                | names::__TYPECLASS_RIGHT
                | names::__TYPECLASS_SPLIT_CHOICE
                | names::__TYPECLASS_FANIN,
                [mode, arrows @ .., input],
            ) => self.arrow_choice(name, mode, arrows, input, tail),
            (names::__TYPECLASS_APP, [_, RuntimeVal::Tuple(items)]) => {
                self.apply_arrow(items, tail)
            }
            (names::__TYPECLASS_LOOP, [mode, fun, input]) => {
                self.arrow_loop(mode, fun, input, tail)
            }
            (names::__TYPECLASS_LOOP_READER, [fun, input, environment]) => {
                let (cell, feedback) = cycled_thunk();
                self.push_typeclass(Continuation::LoopPair { cell }, tail);
                self.apply_saturated_ctrl(
                    fun.clone(),
                    vec![
                        RuntimeVal::Tuple(crate::eval::fields![input.clone(), feedback]),
                        environment.clone(),
                    ],
                    false,
                )
            }

            (names::__TYPECLASS_ZERO, [RuntimeVal::String(tag), _]) => return_value(
                if tag == "List" {
                    vec_to_list_val(Vec::new())
                } else {
                    make_nothing()
                },
                tail,
            ),
            (names::__TYPECLASS_PLUS, [_, first, second, input]) => {
                self.push_typeclass(
                    Continuation::AlternativeFirst {
                        right: second.clone(),
                        input: input.clone(),
                    },
                    tail,
                );
                self.apply_saturated_ctrl(first.clone(), vec![input.clone()], false)
            }
            (names::__TYPECLASS_PAIR_LEFT | names::__TYPECLASS_PAIR_RIGHT, [other, val]) => {
                let args = if name == "__typeclass.pairLeft" {
                    vec![val.clone(), other.clone()]
                } else {
                    vec![other.clone(), val.clone()]
                };
                return_value(RuntimeVal::Tuple(args.into()), tail)
            }
            (names::__TYPECLASS_LEFT_TAG | names::__TYPECLASS_RIGHT_TAG, [val]) => return_value(
                wrapper(
                    "Either",
                    if name == "__typeclass.leftTag" {
                        "Left"
                    } else {
                        "Right"
                    },
                    val.clone(),
                ),
                tail,
            ),
            (names::__TYPECLASS_PRODUCT_SECOND, [fun, input, first]) => {
                self.push_typeclass(
                    Continuation::MapWith {
                        mapper: closure("__typeclass.pairRight", vec![first.clone()], 1),
                    },
                    tail,
                );
                self.apply_saturated_ctrl(fun.clone(), vec![input.clone()], false)
            }
            _ => return None,
        };
        Some(result)
    }

    fn alternative_empty(&self) -> RuntimeVal {
        if self.alternative_kind() {
            vec_to_list_val(Vec::new())
        } else {
            make_nothing()
        }
    }

    fn optional(&self, value: &RuntimeVal, tail: bool) -> EvalRes<Control> {
        match value {
            RuntimeVal::List(cell) => {
                let mut values: Vec<_> =
                    list_cell_to_vec(cell).into_iter().map(make_just).collect();
                values.push(make_nothing());
                return_value(vec_to_list_val(values), tail)
            }
            RuntimeVal::Data { type_name, .. } if type_name == "Maybe" => {
                return_value(make_just(value.clone()), tail)
            }
            _ => Err(Self::err("E02114", "no Alternative instance for optional")),
        }
    }

    fn asum(&self, value: &RuntimeVal, list: Option<bool>, tail: bool) -> EvalRes<Control> {
        let members = extract_foldable_elems(value)?;
        let mut members = members.into_iter();
        let Some(first) = members.next() else {
            let empty = match list {
                Some(true) => vec_to_list_val(Vec::new()),
                Some(false) => make_nothing(),
                None => self.alternative_empty(),
            };
            return return_value(empty, tail);
        };
        let value = members.try_fold(first, |left, right| self.choice(&left, &right))?;
        return_value(value, tail)
    }

    fn phantom(&mut self, value: &RuntimeVal, tail: bool) -> EvalRes<Control> {
        let method = |name: &str| RuntimeVal::PartialClassMethod {
            name: Name::from(name),
            arity: 2,
            args: Fields::default(),
        };
        let discard = closure("Function.const", vec![RuntimeVal::Unit], 1);
        self.push_typeclass(
            Continuation::Phantom {
                contramap: method("contramap"),
                discard: discard.clone(),
            },
            tail,
        );
        self.apply_saturated_ctrl(method("fmap"), vec![discard, value.clone()], false)
    }

    fn contramap(&self, mapper: &RuntimeVal, wrapped: &RuntimeVal, tail: bool) -> EvalRes<Control> {
        let RuntimeVal::Data {
            type_name,
            ctor_name,
            fields,
            ..
        } = wrapped
        else {
            return Err(Self::err(
                "E02114",
                "no Contravariant instance for runtime argument",
            ));
        };
        let [function] = fields.as_slice() else {
            return Err(Self::err(
                "E02101",
                "expected a unary contravariant wrapper",
            ));
        };
        let mapped = match type_name.as_str() {
            "Predicate" | "Op" => compose(function.clone(), mapper.clone()),
            "Comparison" | "Equivalence" => {
                closure("Function.on", vec![function.clone(), mapper.clone()], 2)
            }
            _ => {
                return Err(Self::err(
                    "E02114",
                    "no Contravariant instance for runtime argument",
                ));
            }
        };
        return_value(wrapper(type_name, ctor_name, mapped), tail)
    }

    fn bimap(
        &mut self,
        first: Option<&RuntimeVal>,
        second: Option<&RuntimeVal>,
        value: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        match value {
            RuntimeVal::Tuple(items) => {
                let [left, right] = items.as_slice() else {
                    return Err(Self::err("E02101", "Bifunctor expects a pair"));
                };
                if let Some(fun) = first {
                    let next = if let Some(mapper) = second {
                        Continuation::MapSecond {
                            mapper: mapper.clone(),
                            value: right.clone(),
                        }
                    } else {
                        Continuation::Pair {
                            other: right.clone(),
                            second: false,
                        }
                    };
                    self.push_typeclass(next, tail);
                    self.apply_saturated_ctrl(fun.clone(), vec![left.clone()], false)
                } else if let Some(fun) = second {
                    self.push_typeclass(
                        Continuation::Pair {
                            other: left.clone(),
                            second: true,
                        },
                        tail,
                    );
                    self.apply_saturated_ctrl(fun.clone(), vec![right.clone()], false)
                } else {
                    return_value(value.clone(), tail)
                }
            }
            RuntimeVal::Data {
                type_name,
                ctor_name,
                fields,
                ..
            } if type_name == "Either" => {
                let (mapper, constructor) = if ctor_name == "Left" {
                    (first, "Left")
                } else {
                    (second, "Right")
                };
                if let Some(mapper) = mapper {
                    self.push_typeclass(
                        Continuation::Wrap {
                            type_name: "Either",
                            constructor,
                        },
                        tail,
                    );
                    self.apply_saturated_ctrl(mapper.clone(), fields.clone().into_vec(), false)
                } else {
                    return_value(value.clone(), tail)
                }
            }
            _ => Err(Self::err(
                "E02114",
                "no Bifunctor instance for runtime argument",
            )),
        }
    }

    fn mfix(&mut self, fun: RuntimeVal, tail: bool) -> EvalRes<Control> {
        if self
            .target_type_hints
            .last()
            .is_some_and(|hint| hint.head == "__Fun")
        {
            return return_value(closure("__typeclass.mfixReader", vec![fun], 1), tail);
        }
        self.mfix_step(fun, Vec::new(), tail)
    }

    fn mfix_step(
        &mut self,
        function: RuntimeVal,
        results: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let (cell, thunk) = cycled_thunk();
        self.push_typeclass(
            Continuation::Fix {
                cell,
                function: function.clone(),
                results,
            },
            tail,
        );
        self.apply_saturated_ctrl(function, vec![thunk], false)
    }

    fn mfix_reader(
        &mut self,
        fun: &RuntimeVal,
        environment: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        let (cell, thunk) = cycled_thunk();
        self.push_typeclass(Continuation::Loop { cell }, tail);
        self.apply_saturated_ctrl(fun.clone(), vec![thunk, environment.clone()], false)
    }

    fn compose_arrows(
        &mut self,
        outer: &RuntimeVal,
        inner: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        match (runtime_val_type_name(outer), runtime_val_type_name(inner)) {
            (Some("__Fun"), Some("__Fun")) => {
                return_value(compose(outer.clone(), inner.clone()), tail)
            }
            (Some("Kleisli"), Some("Kleisli")) => return_value(
                arrow_closure("__typeclass.compKleisli", &[inner.clone(), outer.clone()]),
                tail,
            ),
            (Some("Op"), Some("Op")) => {
                let outer = unary_field(outer).ok_or_else(|| Self::err("E02101", "invalid Op"))?;
                let inner = unary_field(inner).ok_or_else(|| Self::err("E02101", "invalid Op"))?;
                return_value(wrapper("Op", "Op", compose(inner, outer)), tail)
            }
            _ => Err(Self::err(
                "E02114",
                "no Semigroupoid instance for runtime arguments",
            )),
        }
    }

    fn kleisli_monad_hint(&self) -> Option<String> {
        use crate::syntax::TypeExpr;
        let hint = self.target_type_hints.last()?;
        let TypeExpr::App(applied, _) = &hint.ty else {
            return None;
        };
        let TypeExpr::App(applied, _) = &applied.node else {
            return None;
        };
        let TypeExpr::App(ctor, monad) = &applied.node else {
            return None;
        };
        if matches!(&ctor.node, TypeExpr::Con(ctor) if ctor == "Kleisli") {
            type_expr_head_name(&monad.node)
        } else {
            None
        }
    }

    fn category_identity(&self) -> RuntimeVal {
        if self
            .target_type_hints
            .last()
            .is_some_and(|hint| hint.head == "Op")
        {
            wrapper("Op", "Op", identity())
        } else {
            self.arr(identity())
        }
    }

    fn arr(&self, function: RuntimeVal) -> RuntimeVal {
        if let Some(monad) = self.kleisli_monad_hint() {
            Self::arr_kleisli(function, monad)
        } else {
            function
        }
    }

    fn arr_kleisli(function: RuntimeVal, monad: String) -> RuntimeVal {
        wrapper(
            "Kleisli",
            "Kleisli",
            closure(
                "__typeclass.arr",
                vec![RuntimeVal::String(monad), function],
                1,
            ),
        )
    }

    fn arrow_apply(&self) -> RuntimeVal {
        if let Some(monad) = self.kleisli_monad_hint() {
            Self::kleisli_apply(monad)
        } else {
            closure("__typeclass.app", vec![RuntimeVal::Unit], 1)
        }
    }

    fn kleisli_apply(monad: String) -> RuntimeVal {
        wrapper(
            "Kleisli",
            "Kleisli",
            closure("__typeclass.app", vec![RuntimeVal::String(monad)], 1),
        )
    }

    fn arrow_zero(monad: String) -> RuntimeVal {
        wrapper(
            "Kleisli",
            "Kleisli",
            closure("__typeclass.zero", vec![RuntimeVal::String(monad)], 1),
        )
    }

    fn apply_arrow(&mut self, items: &[RuntimeVal], tail: bool) -> EvalRes<Control> {
        let [function, input] = items else {
            return Err(Self::err("E02101", "appA expects a pair"));
        };
        let function = kleisli_fun(function).unwrap_or_else(|| function.clone());
        self.apply_saturated_ctrl(function, vec![input.clone()], tail)
    }

    fn arrow_pair(
        &mut self,
        name: &str,
        mode: &RuntimeVal,
        fun: &RuntimeVal,
        items: &[RuntimeVal],
        tail: bool,
    ) -> EvalRes<Control> {
        let [first, second] = items else {
            return Err(Self::err("E02101", "firstA and secondA expect a pair"));
        };
        let (input, other, second) = if name == "__typeclass.first" {
            (first, second, false)
        } else {
            (second, first, true)
        };
        let next = if matches!(mode, RuntimeVal::String(_)) {
            let builder = if second {
                "__typeclass.pairRight"
            } else {
                "__typeclass.pairLeft"
            };
            Continuation::MapWith {
                mapper: closure(builder, vec![other.clone()], 1),
            }
        } else {
            Continuation::Pair {
                other: other.clone(),
                second,
            }
        };
        self.push_typeclass(next, tail);
        self.apply_saturated_ctrl(fun.clone(), vec![input.clone()], false)
    }

    fn arrow_product(
        &mut self,
        name: &str,
        mode: &RuntimeVal,
        first: &RuntimeVal,
        second: &RuntimeVal,
        input: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        let (x, y) = if name == "__typeclass.split" {
            let RuntimeVal::Tuple(items) = input else {
                return Err(Self::err("E02101", "splitA expects a pair"));
            };
            let [x, y] = items.as_slice() else {
                return Err(Self::err("E02101", "splitA expects a pair"));
            };
            (x, y)
        } else {
            (input, input)
        };
        let next = if matches!(mode, RuntimeVal::String(_)) {
            Continuation::BindWith {
                callback: closure(
                    "__typeclass.productSecond",
                    vec![second.clone(), y.clone()],
                    1,
                ),
            }
        } else {
            Continuation::MapSecond {
                mapper: second.clone(),
                value: y.clone(),
            }
        };
        self.push_typeclass(next, tail);
        self.apply_saturated_ctrl(first.clone(), vec![x.clone()], false)
    }

    fn arrow_choice(
        &mut self,
        name: &str,
        mode: &RuntimeVal,
        arrows: &[RuntimeVal],
        input: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        let RuntimeVal::Data {
            type_name,
            ctor_name,
            fields,
            ..
        } = input
        else {
            return Err(Self::err("E02101", "choice arrows expect Either"));
        };
        if type_name != "Either" {
            return Err(Self::err("E02101", "choice arrows expect Either"));
        }
        let is_left = ctor_name == "Left";
        let constructor = if is_left { "Left" } else { "Right" };
        let fun = match (name, arrows, is_left) {
            ("__typeclass.left", [a], true) | ("__typeclass.right", [a], false) => Some(a),
            ("__typeclass.splitChoice" | "__typeclass.fanin", [a, _], true) => Some(a),
            ("__typeclass.splitChoice" | "__typeclass.fanin", [_, b], false) => Some(b),
            _ => None,
        };
        let Some(fun) = fun else {
            return return_value(
                match mode {
                    RuntimeVal::String(monad) => self.pure_monad(input.clone(), monad),
                    _ => input.clone(),
                },
                tail,
            );
        };
        if name == "__typeclass.fanin" {
            return self.apply_saturated_ctrl(fun.clone(), fields.clone().into_vec(), tail);
        }
        let next = if matches!(mode, RuntimeVal::String(_)) {
            let tag = if is_left {
                "__typeclass.leftTag"
            } else {
                "__typeclass.rightTag"
            };
            Continuation::MapWith {
                mapper: closure(tag, vec![], 1),
            }
        } else {
            Continuation::Wrap {
                type_name: "Either",
                constructor,
            }
        };
        self.push_typeclass(next, tail);
        self.apply_saturated_ctrl(fun.clone(), fields.clone().into_vec(), false)
    }

    fn pure_monad(&self, value: RuntimeVal, monad: &str) -> RuntimeVal {
        match monad {
            "Identity" => wrapper("Identity", "Identity", value),
            "__Fun" => closure("Function.const", vec![value], 1),
            _ => applicative_pure_for_head(value, Some(monad)),
        }
    }

    fn arrow_loop(
        &mut self,
        mode: &RuntimeVal,
        function: &RuntimeVal,
        input: &RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        if matches!(mode, RuntimeVal::String(_)) {
            return self.kleisli_loop_step(function.clone(), input.clone(), Vec::new(), tail);
        }
        let (cell, feedback) = cycled_thunk();
        self.push_typeclass(Continuation::LoopPair { cell }, tail);
        self.apply_saturated_ctrl(
            function.clone(),
            vec![RuntimeVal::Tuple(crate::eval::fields![
                input.clone(),
                feedback
            ])],
            false,
        )
    }

    fn kleisli_loop_step(
        &mut self,
        function: RuntimeVal,
        input: RuntimeVal,
        results: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let (cell, feedback) = cycled_thunk();
        self.push_typeclass(
            Continuation::KleisliLoop {
                cell,
                function: function.clone(),
                input: input.clone(),
                results,
            },
            tail,
        );
        self.apply_saturated_ctrl(
            function,
            vec![RuntimeVal::Tuple(crate::eval::fields![input, feedback])],
            false,
        )
    }

    fn finish_kleisli_loop(
        &mut self,
        cell: &MemoCell<LazySpec>,
        val: RuntimeVal,
        function: RuntimeVal,
        input: RuntimeVal,
        mut results: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        match val {
            RuntimeVal::Data {
                type_name,
                ctor_name,
                fields,
                ..
            } if matches!(ctor_name.as_str(), "Just" | "Right" | "Identity") => {
                let [pair] = fields.as_slice() else {
                    return Err(Self::err("E02101", "loopA expects a pair in the monad"));
                };
                return_value(
                    wrapper(&type_name, &ctor_name, complete_feedback(cell, pair)?),
                    tail,
                )
            }
            RuntimeVal::List(list) => {
                let values = list_cell_to_vec(&list);
                if let Some(pair) = values.get(results.len()) {
                    results.push(complete_feedback(cell, pair)?);
                    self.kleisli_loop_step(function, input, results, tail)
                } else {
                    return_value(vec_to_list_val(results), tail)
                }
            }
            reader if runtime_val_type_name(&reader) == Some("__Fun") => return_value(
                closure("__typeclass.loopReader", vec![function, input], 1),
                tail,
            ),
            _ => return_value(val, tail),
        }
    }

    pub(super) fn step_typeclassopedia(
        &mut self,
        next: Continuation,
        val: RuntimeVal,
        tail: bool,
    ) -> EvalRes<StepResult> {
        let ctrl = match next {
            Continuation::Pair { other, second } => return_value(
                RuntimeVal::Tuple(if second {
                    crate::eval::fields![other, val]
                } else {
                    crate::eval::fields![val, other]
                }),
                tail,
            ),
            Continuation::MapSecond { mapper, value } => {
                self.push_typeclass(
                    Continuation::Pair {
                        other: val,
                        second: true,
                    },
                    tail,
                );
                self.apply_saturated_ctrl(mapper, vec![value], false)
            }
            Continuation::Wrap {
                type_name,
                constructor,
            } => return_value(wrapper(type_name, constructor, val), tail),
            Continuation::Fix {
                cell,
                function,
                mut results,
            } => match &val {
                RuntimeVal::List(list) => {
                    let items = list_cell_to_vec(list);
                    if let Some(value) = items.get(results.len()) {
                        cell.complete(value.clone());
                        results.push(value.clone());
                        self.mfix_step(function, results, tail)
                    } else {
                        return_value(vec_to_list_val(results), tail)
                    }
                }
                RuntimeVal::Data { ctor_name, .. }
                    if matches!(ctor_name.as_str(), "Just" | "Right" | "Identity") =>
                {
                    let fixed = unary_field(&val)
                        .ok_or_else(|| Self::err("E02101", "mfix expects a monadic result"))?;
                    cell.complete(fixed);
                    return_value(val, tail)
                }
                reader if runtime_val_type_name(reader) == Some("__Fun") => {
                    return_value(closure("__typeclass.mfixReader", vec![function], 1), tail)
                }
                _ => return_value(val, tail),
            },
            Continuation::Phantom { contramap, discard } => {
                self.apply_saturated_ctrl(contramap, vec![discard, val], tail)
            }
            Continuation::Loop { cell } => {
                cell.complete(val.clone());
                return_value(val, tail)
            }
            Continuation::LoopPair { cell } => return_value(complete_feedback(&cell, &val)?, tail),
            Continuation::KleisliLoop {
                cell,
                function,
                input,
                results,
            } => self.finish_kleisli_loop(&cell, val, function, input, results, tail),
            Continuation::MapWith { mapper } => {
                self.eval_builtin_fn_control("Functor.fmap", vec![mapper, val], tail)
            }
            Continuation::ReaderBind {
                callback,
                environment,
            } => self.apply_saturated_ctrl(callback, vec![val, environment], tail),
            Continuation::BindWith { callback } => {
                self.eval_builtin_fn_control("Monad.bind", vec![val, callback], tail)
            }
            Continuation::MapPure { monad } => return_value(self.pure_monad(val, &monad), tail),
            Continuation::AlternativeFirst { right, input } => {
                self.push_typeclass(Continuation::AppendAlternative { left: val }, tail);
                self.apply_saturated_ctrl(right, vec![input], false)
            }
            Continuation::AppendAlternative { left } => {
                return_value(self.choice(&left, &val)?, tail)
            }
        }?;
        Ok(StepResult::Next(ctrl))
    }
}

fn complete_feedback(cell: &MemoCell<LazySpec>, value: &RuntimeVal) -> EvalRes<RuntimeVal> {
    if let RuntimeVal::Tuple(items) = value
        && let [result, feedback] = items.as_slice()
    {
        let self_reference = matches!(feedback, RuntimeVal::Thunk(ResolvedThunk::Lazy(original)) if Arc::ptr_eq(cell, original));
        if !self_reference {
            cell.complete(feedback.clone());
        }
        return Ok(result.clone());
    }
    Err(Machine::err("E02101", "loopA feedback is not a pair"))
}
