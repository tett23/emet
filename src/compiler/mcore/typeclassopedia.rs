use super::{CoreAlt, CoreAltTag, CoreExpr, CoreFunc, LowerCtx, Purity};

impl LowerCtx {
    pub(super) fn ensure_typeclass_builtin(&mut self, name: &str) {
        if matches!(
            name,
            "Comonad.extract" | "Contravariant.contramap" | "Semigroupoid.comp"
        ) {
            if self.generated_typeclass_funcs.insert(name.to_owned()) {
                match name {
                    "Comonad.extract" => self.lower_extract(),
                    "Contravariant.contramap" => self.lower_contramap(),
                    "Semigroupoid.comp" => self.lower_semigroupoid_comp(),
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
        self.typeclass_function(
            "Semigroupoid.comp",
            &["outer", "inner"],
            CoreExpr::Case {
                scrutinee: Box::new(var("outer")),
                alts: vec![constructor_pattern("Op", &["outer_op"], op)],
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
    CoreExpr::App {
        func: "Profunctor.lmap".to_owned(),
        args: vec![var(inner), var(outer)],
        is_tail: false,
    }
}

fn constructor_pattern(wrapper: &str, parameters: &[&str], body: CoreExpr) -> CoreAlt {
    CoreAlt {
        pat: CoreAltTag::Ctor {
            ctor_name: wrapper.to_owned(),
            tag: 0,
        },
        bindings: parameters.iter().map(|name| (*name).to_owned()).collect(),
        body,
    }
}

fn wrap(wrapper: &str, value: CoreExpr) -> CoreExpr {
    CoreExpr::MakeCon {
        type_name: wrapper.to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: wrapper.to_owned(),
        field_names: None,
        fields: vec![value],
    }
}
