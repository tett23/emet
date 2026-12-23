use super::{
    CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreLit, LowerCtx, OperandRepr, PrimOp, Purity,
};

impl LowerCtx {
    pub(super) fn ensure_typeclass_builtin(&mut self, name: &str) {
        if let Some(monad) = crate::stdlib::arrow_apply_monad(name) {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                self.lower_kleisli_apply(name, monad);
            }
            return;
        }
        if matches!(
            name,
            "__typeclass_alternative_empty_maybe" | "__typeclass_alternative_empty_list"
        ) {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                let body = if name == "__typeclass_alternative_empty_maybe" {
                    construct("Nothing", "Maybe", 0, Vec::new())
                } else {
                    CoreExpr::MakeList(Vec::new())
                };
                self.typeclass_function(name, &[], body);
            }
            return;
        }
        if name == "__typeclass_arr_function" {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                self.typeclass_function(name, &["function"], var("function"));
            }
            return;
        }
        if matches!(name, "__typeclass_guard_maybe" | "__typeclass_guard_list") {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                self.lower_guard(name);
            }
            return;
        }
        if matches!(
            name,
            "Alternative.alt"
                | "MonadPlus.mplus"
                | "Bifunctor.bimap"
                | "Bifunctor.first"
                | "Bifunctor.second"
                | "Comonad.extract"
                | "Comonad.duplicate"
                | "Comonad.extend"
                | "__typeclass_lift_a2_identity"
                | "__typeclass_fmap_identity"
                | "not"
                | "Contravariant.contramap"
                | "Semigroupoid.comp"
                | "__typeclass_app_function"
                | "__typeclass_arrow_zero_maybe"
                | "__typeclass_arrow_zero_list"
                | "ArrowPlus.plusArrow"
        ) {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                match name {
                    "Alternative.alt" | "MonadPlus.mplus" => self.lower_alternative_choice(name),
                    "Bifunctor.bimap" => self.lower_bifunctor(name, true, true),
                    "Bifunctor.first" => self.lower_bifunctor(name, true, false),
                    "Bifunctor.second" => self.lower_bifunctor(name, false, true),
                    "Comonad.extract" => self.lower_extract(),
                    "Comonad.duplicate" => self.lower_duplicate(),
                    "__typeclass_lift_a2_identity" => self.lower_identity_lift_a2(),
                    "__typeclass_fmap_identity" => self.lower_identity_fmap(),
                    "not" => self.typeclass_function(
                        "not",
                        &["value"],
                        CoreExpr::If {
                            cond: Box::new(var("value")),
                            then_br: Box::new(CoreExpr::Lit(CoreLit::Bool(false))),
                            else_br: Box::new(CoreExpr::Lit(CoreLit::Bool(true))),
                        },
                    ),
                    "Comonad.extend" => self.lower_extend(),
                    "Contravariant.contramap" => self.lower_contramap(),
                    "Semigroupoid.comp" => self.lower_semigroupoid_comp(),
                    "__typeclass_app_function" => self.lower_pure_apply(),
                    "__typeclass_arrow_zero_maybe" => self.lower_arrow_zero(name, false),
                    "__typeclass_arrow_zero_list" => self.lower_arrow_zero(name, true),
                    "ArrowPlus.plusArrow" => self.lower_arrow_plus(),
                    _ => unreachable!(),
                }
            }
            return;
        }
        let wrapper = match name {
            "Arrow.runKleisli" => Some("Kleisli"),
            "Identity.runIdentity" => Some("Identity"),
            "Contravariant.getPredicate" => Some("Predicate"),
            "Contravariant.getComparison" => Some("Comparison"),
            "Contravariant.getEquivalence" => Some("Equivalence"),
            "Contravariant.getOp" => Some("Op"),
            _ => None,
        };
        if let Some(wrapper) = wrapper {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                self.extra_funcs.push(CoreFunc {
                    name: name.to_owned(),
                    is_pub: false,
                    params: vec!["wrapper".to_owned()],
                    return_type: None,
                    purity: Purity::PartialPure,
                    body: CoreExpr::Case {
                        scrutinee: Box::new(CoreExpr::Var("wrapper".to_owned())),
                        alts: vec![CoreAlt {
                            pat: CoreAltTag::Ctor {
                                ctor_name: wrapper.to_owned(),
                                tag: 0,
                            },
                            bindings: vec!["field".to_owned()],
                            body: CoreExpr::Var("field".to_owned()),
                        }],
                        default: Some(Box::new(CoreExpr::MatchFail)),
                    },
                });
            }
            return;
        }
        let (parameters, application_order): (&[&str], &[&str]) = match name {
            "Profunctor.dimap" => (
                &["before", "after", "function"],
                &["before", "function", "after"],
            ),
            "Profunctor.lmap" => (&["before", "function"], &["before", "function"]),
            "Profunctor.rmap" => (&["after", "function"], &["function", "after"]),
            _ => return,
        };
        if !self.generated_typeclass_funcs.insert(name.to_owned()) {
            return;
        }

        let params: Vec<String> = parameters.iter().map(|p| (*p).to_owned()).collect();
        let adapter_name = self.fresh("profunctor_adapter");
        let mut adapter_params = params.clone();
        adapter_params.push("value".to_owned());
        let body = application_order.iter().enumerate().fold(
            CoreExpr::Var("value".to_owned()),
            |arg, (index, callee)| CoreExpr::CallClosure {
                callee: Box::new(CoreExpr::Var((*callee).to_owned())),
                args: vec![arg],
                is_tail: index + 1 == application_order.len(),
            },
        );
        self.extra_funcs.push(CoreFunc {
            name: adapter_name.clone(),
            is_pub: false,
            params: adapter_params,
            return_type: None,
            purity: Purity::PartialPure,
            body,
        });
        self.extra_funcs.push(CoreFunc {
            name: name.to_owned(),
            is_pub: false,
            body: CoreExpr::Closure {
                func: adapter_name,
                captures: params.iter().cloned().map(CoreExpr::Var).collect(),
            },
            params,
            return_type: None,
            purity: Purity::TotalPure,
        });
    }

    fn lower_guard(&mut self, name: &str) {
        let unit = CoreExpr::Lit(CoreLit::Unit);
        let (success, failure) = if name == "__typeclass_guard_list" {
            (
                CoreExpr::MakeList(vec![unit]),
                CoreExpr::MakeList(Vec::new()),
            )
        } else {
            (
                construct("Just", "Maybe", 1, vec![unit]),
                construct("Nothing", "Maybe", 0, Vec::new()),
            )
        };
        self.typeclass_function(
            name,
            &["condition"],
            CoreExpr::If {
                cond: Box::new(var("condition")),
                then_br: Box::new(success),
                else_br: Box::new(failure),
            },
        );
    }

    fn lower_identity_fmap(&mut self) {
        self.typeclass_function(
            "__typeclass_fmap_identity",
            &["function", "input"],
            CoreExpr::Case {
                scrutinee: Box::new(var("input")),
                alts: vec![constructor_pattern(
                    "Identity",
                    &["item"],
                    wrap("Identity", core_call("function", vec![var("item")], false)),
                )],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_identity_lift_a2(&mut self) {
        let mapped = wrap(
            "Identity",
            core_call(
                "function",
                vec![var("left_value"), var("right_value")],
                false,
            ),
        );
        let right = CoreExpr::Case {
            scrutinee: Box::new(var("right")),
            alts: vec![constructor_pattern("Identity", &["right_value"], mapped)],
            default: Some(Box::new(CoreExpr::MatchFail)),
        };
        self.typeclass_function(
            "__typeclass_lift_a2_identity",
            &["function", "left", "right"],
            CoreExpr::Case {
                scrutinee: Box::new(var("left")),
                alts: vec![constructor_pattern("Identity", &["left_value"], right)],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_alternative_choice(&mut self, name: &str) {
        self.typeclass_function(
            name,
            &["left", "right"],
            CoreExpr::Case {
                scrutinee: Box::new(var("left")),
                alts: vec![
                    constructor_pattern("Nothing", &[], var("right")),
                    tagged_pattern("Just", 1, &["value"], var("left")),
                ],
                default: Some(Box::new(CoreExpr::Prim {
                    op: PrimOp::ListAppend,
                    repr: OperandRepr::Other,
                    args: vec![var("left"), var("right")],
                })),
            },
        );
    }

    fn lower_bifunctor(&mut self, name: &str, first: bool, second: bool) {
        let mut params = Vec::new();
        if first {
            params.push("first");
        }
        if second {
            params.push("second");
        }
        params.push("context");
        let transform = |mapper: &str, field: &str, enabled: bool| {
            if enabled {
                core_call(mapper, vec![var(field)], false)
            } else {
                var(field)
            }
        };
        let choose = |wrapper, tag, mapper, enabled| {
            let body = if enabled {
                construct(
                    wrapper,
                    "Either",
                    tag,
                    vec![core_call(mapper, vec![var("field")], false)],
                )
            } else {
                var("context")
            };
            tagged_pattern(wrapper, tag, &["field"], body)
        };
        self.typeclass_function(
            name,
            &params,
            CoreExpr::Case {
                scrutinee: Box::new(var("context")),
                alts: vec![
                    tuple_pattern(CoreExpr::MakeTuple(vec![
                        transform("first", "environment", first),
                        transform("second", "value", second),
                    ])),
                    choose("Left", 0, "first", first),
                    choose("Right", 1, "second", second),
                ],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_duplicate(&mut self) {
        let suffixes = self.fresh("non_empty_suffixes");
        let non_empty = |head, rest| construct("NonEmpty", "NonEmpty", 0, vec![head, rest]);
        let suffix_head = non_empty(var("head"), var("tail"));
        self.typeclass_function(
            &suffixes,
            &["xs"],
            lower_list_map(cons(suffix_head, core_app(&suffixes, vec![var("tail")]))),
        );
        self.typeclass_function(
            "Comonad.duplicate",
            &["context"],
            CoreExpr::Case {
                scrutinee: Box::new(var("context")),
                alts: vec![
                    tuple_pattern(CoreExpr::MakeTuple(vec![
                        var("environment"),
                        var("context"),
                    ])),
                    constructor_pattern("Identity", &["value"], wrap("Identity", var("context"))),
                    constructor_pattern(
                        "NonEmpty",
                        &["value", "rest"],
                        non_empty(var("context"), core_app(&suffixes, vec![var("rest")])),
                    ),
                ],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_extend(&mut self) {
        self.ensure_typeclass_builtin("Comonad.duplicate");
        let fmap = self.fresh("comonad_map_list");
        self.typeclass_function(
            &fmap,
            &["function", "xs"],
            lower_list_map(cons(
                core_call("function", vec![var("head")], false),
                core_app(&fmap, vec![var("function"), var("tail")]),
            )),
        );
        let map = |param: &str| core_call("function", vec![var(param)], false);
        self.typeclass_function(
            "Comonad.extend",
            &["function", "context"],
            CoreExpr::Case {
                scrutinee: Box::new(core_app("Comonad.duplicate", vec![var("context")])),
                alts: vec![
                    tuple_pattern(CoreExpr::MakeTuple(vec![var("environment"), map("value")])),
                    constructor_pattern("Identity", &["value"], wrap("Identity", map("value"))),
                    constructor_pattern(
                        "NonEmpty",
                        &["value", "rest"],
                        construct(
                            "NonEmpty",
                            "NonEmpty",
                            0,
                            vec![
                                map("value"),
                                core_app(&fmap, vec![var("function"), var("rest")]),
                            ],
                        ),
                    ),
                ],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_extract(&mut self) {
        self.typeclass_function(
            "Comonad.extract",
            &["context"],
            CoreExpr::Case {
                scrutinee: Box::new(var("context")),
                alts: vec![
                    constructor_pattern("Identity", &["value"], var("value")),
                    constructor_pattern("NonEmpty", &["value", "rest"], var("value")),
                    CoreAlt {
                        pat: CoreAltTag::Tuple { arity: 2 },
                        bindings: vec!["environment".to_owned(), "value".to_owned()],
                        body: var("value"),
                    },
                ],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_contramap(&mut self) {
        self.ensure_typeclass_builtin("Profunctor.lmap");
        let binary_adapter = self.fresh("contramap_binary");
        self.typeclass_function(
            &binary_adapter,
            &["mapper", "function", "left", "right"],
            core_call(
                "function",
                vec![
                    core_call("mapper", vec![var("left")], false),
                    core_call("mapper", vec![var("right")], false),
                ],
                true,
            ),
        );
        let alts = ["Predicate", "Op", "Comparison", "Equivalence"]
            .into_iter()
            .map(|wrapper| {
                let mapped = if matches!(wrapper, "Predicate" | "Op") {
                    core_compose("function", "mapper")
                } else {
                    CoreExpr::Closure {
                        func: binary_adapter.clone(),
                        captures: vec![var("mapper"), var("function")],
                    }
                };
                constructor_pattern(wrapper, &["function"], wrap(wrapper, mapped))
            })
            .collect();
        self.typeclass_function(
            "Contravariant.contramap",
            &["mapper", "context"],
            CoreExpr::Case {
                scrutinee: Box::new(var("context")),
                alts,
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_pure_apply(&mut self) {
        self.typeclass_function(
            "__typeclass_app_function",
            &["pair"],
            CoreExpr::Case {
                scrutinee: Box::new(var("pair")),
                alts: vec![tuple_pattern(core_call(
                    "environment",
                    vec![var("value")],
                    true,
                ))],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_kleisli_apply(&mut self, name: &str, monad: &str) {
        let callback = "__typeclass_app_kleisli_payload";
        if self.generated_typeclass_funcs.insert(callback.to_owned()) {
            let apply = CoreExpr::Case {
                scrutinee: Box::new(var("environment")),
                alts: vec![constructor_pattern(
                    "Kleisli",
                    &["action"],
                    core_call("action", vec![var("value")], true),
                )],
                default: Some(Box::new(CoreExpr::MatchFail)),
            };
            self.typeclass_function(
                callback,
                &["monad", "pair"],
                CoreExpr::Case {
                    scrutinee: Box::new(var("pair")),
                    alts: vec![tuple_pattern(apply)],
                    default: Some(Box::new(CoreExpr::MatchFail)),
                },
            );
        }
        self.typeclass_function(
            name,
            &[],
            wrap(
                "Kleisli",
                CoreExpr::Closure {
                    func: callback.to_owned(),
                    captures: vec![CoreExpr::Lit(CoreLit::String(monad.to_owned()))],
                },
            ),
        );
    }

    fn lower_arrow_zero(&mut self, name: &str, list: bool) {
        let (callback, empty) = if list {
            (
                "__typeclass_arrow_zero_list_apply",
                CoreExpr::MakeList(Vec::new()),
            )
        } else {
            (
                "__typeclass_arrow_zero_maybe_apply",
                construct("Nothing", "Maybe", 0, Vec::new()),
            )
        };
        self.typeclass_function(callback, &["input"], empty);
        self.typeclass_function(
            name,
            &[],
            wrap(
                "Kleisli",
                CoreExpr::Closure {
                    func: callback.to_owned(),
                    captures: Vec::new(),
                },
            ),
        );
    }

    fn lower_arrow_plus(&mut self) {
        self.ensure_typeclass_builtin("MonadPlus.mplus");
        let callback = "__typeclass_arrow_plus_apply";
        self.typeclass_function(
            callback,
            &["left", "right", "input"],
            core_app(
                "MonadPlus.mplus",
                vec![
                    core_call("left", vec![var("input")], false),
                    core_call("right", vec![var("input")], false),
                ],
            ),
        );
        let wrap_combined = wrap(
            "Kleisli",
            CoreExpr::Closure {
                func: callback.to_owned(),
                captures: vec![var("left"), var("right")],
            },
        );
        let unwrap_right = CoreExpr::Case {
            scrutinee: Box::new(var("second")),
            alts: vec![constructor_pattern("Kleisli", &["right"], wrap_combined)],
            default: Some(Box::new(CoreExpr::MatchFail)),
        };
        self.typeclass_function(
            "ArrowPlus.plusArrow",
            &["first", "second"],
            CoreExpr::Case {
                scrutinee: Box::new(var("first")),
                alts: vec![constructor_pattern("Kleisli", &["left"], unwrap_right)],
                default: Some(Box::new(CoreExpr::MatchFail)),
            },
        );
    }

    fn lower_semigroupoid_comp(&mut self) {
        self.ensure_typeclass_builtin("Profunctor.lmap");
        let op = CoreExpr::Case {
            scrutinee: Box::new(var("inner")),
            alts: vec![constructor_pattern(
                "Op",
                &["inner_op"],
                wrap("Op", core_compose("inner_op", "outer_op")),
            )],
            default: Some(Box::new(CoreExpr::MatchFail)),
        };
        let kleisli = CoreExpr::Case {
            scrutinee: Box::new(var("inner")),
            alts: vec![constructor_pattern(
                "Kleisli",
                &["inner_kleisli"],
                wrap(
                    "Kleisli",
                    CoreExpr::Closure {
                        func: "__typeclass_compose_kleisli_apply".to_owned(),
                        captures: vec![var("outer_kleisli"), var("inner_kleisli")],
                    },
                ),
            )],
            default: Some(Box::new(CoreExpr::MatchFail)),
        };
        self.typeclass_function(
            "Semigroupoid.comp",
            &["outer", "inner"],
            CoreExpr::Case {
                scrutinee: Box::new(var("outer")),
                alts: vec![
                    constructor_pattern("Op", &["outer_op"], op),
                    constructor_pattern("Kleisli", &["outer_kleisli"], kleisli),
                ],
                default: Some(Box::new(core_compose("outer", "inner"))),
            },
        );
    }

    fn typeclass_function(&mut self, name: &str, params: &[&str], body: CoreExpr) {
        self.extra_funcs.push(CoreFunc {
            name: name.to_owned(),
            is_pub: false,
            params: params.iter().map(|name| (*name).to_owned()).collect(),
            return_type: None,
            purity: body.purity(),
            body,
        });
    }
}

fn var(name: &str) -> CoreExpr {
    CoreExpr::Var(name.to_owned())
}

fn core_call(name: &str, args: Vec<CoreExpr>, is_tail: bool) -> CoreExpr {
    CoreExpr::CallClosure {
        callee: Box::new(var(name)),
        args,
        is_tail,
    }
}

fn core_compose(outer: &str, inner: &str) -> CoreExpr {
    core_app("Profunctor.lmap", vec![var(inner), var(outer)])
}

fn core_app(function: &str, args: Vec<CoreExpr>) -> CoreExpr {
    CoreExpr::App {
        func: function.to_owned(),
        args,
        is_tail: false,
    }
}

fn tuple_pattern(body: CoreExpr) -> CoreAlt {
    CoreAlt {
        pat: CoreAltTag::Tuple { arity: 2 },
        bindings: vec!["environment".to_owned(), "value".to_owned()],
        body,
    }
}

fn lower_list_map(on_cons: CoreExpr) -> CoreExpr {
    CoreExpr::Case {
        scrutinee: Box::new(var("xs")),
        alts: vec![
            CoreAlt {
                pat: CoreAltTag::ListNil,
                bindings: Vec::new(),
                body: CoreExpr::MakeList(Vec::new()),
            },
            CoreAlt {
                pat: CoreAltTag::ListCons,
                bindings: vec!["head".to_owned(), "tail".to_owned()],
                body: on_cons,
            },
        ],
        default: Some(Box::new(CoreExpr::MatchFail)),
    }
}

fn cons(head: CoreExpr, tail: CoreExpr) -> CoreExpr {
    CoreExpr::Prim {
        op: PrimOp::Cons,
        repr: OperandRepr::Other,
        args: vec![head, tail],
    }
}

fn constructor_pattern(wrapper: &str, parameters: &[&str], body: CoreExpr) -> CoreAlt {
    tagged_pattern(wrapper, 0, parameters, body)
}

fn tagged_pattern(wrapper: &str, tag: u32, parameters: &[&str], body: CoreExpr) -> CoreAlt {
    CoreAlt {
        pat: CoreAltTag::Ctor {
            ctor_name: wrapper.to_owned(),
            tag,
        },
        bindings: parameters.iter().map(|name| (*name).to_owned()).collect(),
        body,
    }
}

fn wrap(wrapper: &str, value: CoreExpr) -> CoreExpr {
    construct(wrapper, wrapper, 0, vec![value])
}

fn construct(ctor: &str, ty: &str, tag: u32, fields: Vec<CoreExpr>) -> CoreExpr {
    CoreExpr::MakeCon {
        type_name: ty.to_owned(),
        type_module: None,
        tag,
        ctor_name: ctor.to_owned(),
        field_names: None,
        fields,
    }
}
