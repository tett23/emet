use super::{
    Vm, VmFields, VmIntrinsic, VmRc, VmVal, resolve_closure_target, vm_closure, vm_err, vm_wrapper,
};
use crate::diagnostic::Diagnostic;
use crate::syntax::TypeExpr;

impl Vm<'_> {
    pub(super) fn call_choice_intrinsic(
        &mut self,
        intrinsic: VmIntrinsic,
        args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        match (intrinsic, args.as_slice()) {
            (VmIntrinsic::AlternativeFold { list }, [value]) => fold_alternative(value, list),
            (VmIntrinsic::Optional, [VmVal::List(values)]) => {
                let items = values.iter().cloned().map(|value| maybe_value(Some(value)));
                Ok(VmVal::List(
                    items.chain(std::iter::once(maybe_value(None))).collect(),
                ))
            }
            (VmIntrinsic::Optional, [value @ VmVal::Data { type_name, .. }])
                if type_name == "Maybe" =>
            {
                Ok(maybe_value(Some(value.clone())))
            }
            (VmIntrinsic::Optional, [_]) => {
                Err(vm_err("E02114", "no Alternative instance for optional"))
            }
            (VmIntrinsic::ArrowChoice { left }, [function]) => self.make_choice(left, function),
            (
                VmIntrinsic::ChoiceApply {
                    left,
                    kleisli: false,
                },
                [function, input],
            ) => self.apply_choice(function, input, left, None, depth),
            (
                VmIntrinsic::ChoiceApply {
                    left,
                    kleisli: true,
                },
                [VmVal::String(monad), function, input],
            ) => self.apply_choice(function, input, left, Some(monad), depth),
            (VmIntrinsic::MapReaderChoice { left }, [function, environment]) => {
                let value = self.apply_intrinsic_callback(
                    function.clone(),
                    vec![environment.clone()],
                    depth,
                )?;
                Ok(either(left, value))
            }
            (VmIntrinsic::ReaderPure, [value, _]) => Ok(value.clone()),
            (VmIntrinsic::ArrowPair { second }, [function]) => {
                Ok(make_pair_arrow(second, function))
            }
            (VmIntrinsic::PairApply { second, kleisli }, [function, input]) => {
                let (first, last) = pair_inputs(input, "firstA and secondA expect a pair")?;
                let (arg, other) = if second { (last, first) } else { (first, last) };
                let result =
                    self.apply_intrinsic_callback(function.clone(), vec![arg.clone()], depth)?;
                if !kleisli {
                    return Ok(arrow_pair_result(second, other, result));
                }
                if resolve_closure_target(result.clone()).is_ok() {
                    let symbol = if second {
                        "__typeclass_second_reader"
                    } else {
                        "__typeclass_first_reader"
                    };
                    return Ok(vm_closure(symbol, vec![result, other.clone()]));
                }
                map_monadic_value(result, |value| arrow_pair_result(second, other, value))
            }
            (VmIntrinsic::PairReader { second }, [function, other, environment]) => {
                let value = self.apply_intrinsic_callback(
                    function.clone(),
                    vec![environment.clone()],
                    depth,
                )?;
                Ok(arrow_pair_result(second, other, value))
            }
            (VmIntrinsic::ArrowSplit { fanout }, [first, second]) => {
                let (pure, kleisli) = if fanout {
                    ("__typeclass_fanout_pure", "__typeclass_fanout_kleisli")
                } else {
                    ("__typeclass_split_pure", "__typeclass_split_kleisli")
                };
                make_binary_arrow(first, second, pure, kleisli)
            }
            (VmIntrinsic::ArrowSplitChoice, [first, second]) => make_binary_arrow(
                first,
                second,
                "__typeclass_split_choice_pure",
                "__typeclass_split_choice_kleisli",
            ),
            (VmIntrinsic::SplitChoiceApply { kleisli }, [first, second, input]) => {
                let (left, item) = either_payload(input)?;
                let action = if left { first } else { second };
                let result =
                    self.apply_intrinsic_callback(action.clone(), vec![item.clone()], depth)?;
                if kleisli {
                    map_choice(left, result)
                } else {
                    Ok(either(left, result))
                }
            }
            (VmIntrinsic::ArrowFanin, [first, second]) => make_binary_arrow(
                first,
                second,
                "__typeclass_fanin_apply",
                "__typeclass_fanin_apply",
            ),
            (VmIntrinsic::FaninApply, [first, second, input]) => {
                let (is_left, item) = either_payload(input)?;
                let action = if is_left { first } else { second };
                self.apply_intrinsic_callback(action.clone(), vec![item.clone()], depth)
            }
            (VmIntrinsic::CategoryId { op }, []) => {
                let identity = vm_closure("__typeclass_category_identity", Vec::new());
                Ok(if op {
                    vm_wrapper("Op", identity)
                } else {
                    identity
                })
            }
            (VmIntrinsic::IdentityApply, [input]) => Ok(input.clone()),
            (VmIntrinsic::CategoryKleisliId(monad), []) => Ok(vm_wrapper(
                "Kleisli",
                vm_closure(
                    "__typeclass_kleisli_cid_apply",
                    vec![VmVal::String(monad.to_owned())],
                ),
            )),
            (VmIntrinsic::CategoryKleisliIdApply, [VmVal::String(monad), input]) => {
                pure_choice(monad, input.clone())
            }
            (VmIntrinsic::ComposeKleisli, [outer, inner, input]) => {
                let result =
                    self.apply_intrinsic_callback(inner.clone(), vec![input.clone()], depth)?;
                self.compose_kleisli_result(result, outer, depth)
            }
            (VmIntrinsic::ComposeReader, [outer, inner, environment]) => {
                let value =
                    self.apply_intrinsic_callback(inner.clone(), vec![environment.clone()], depth)?;
                let reader = self.apply_intrinsic_callback(outer.clone(), vec![value], depth)?;
                self.apply_intrinsic_callback(reader, vec![environment.clone()], depth)
            }
            (VmIntrinsic::ArrKleisli(monad), [function]) => Ok(vm_wrapper(
                "Kleisli",
                vm_closure(
                    "__typeclass_arr_apply",
                    vec![VmVal::String(monad.to_owned()), function.clone()],
                ),
            )),
            (VmIntrinsic::ArrApply, [VmVal::String(monad), function, input]) => {
                let value =
                    self.apply_intrinsic_callback(function.clone(), vec![input.clone()], depth)?;
                pure_choice(monad, value)
            }
            (VmIntrinsic::SplitApply { kleisli, fanout }, [first, second, input]) => {
                let (left, right) = if fanout {
                    (input, input)
                } else {
                    pair_inputs(input, "splitA expects a pair")?
                };
                self.apply_split(first, second, (left, right), kleisli, depth)
            }
            (VmIntrinsic::SplitReader, [first, second, arg, environment]) => {
                let first_value =
                    self.apply_intrinsic_callback(first.clone(), vec![environment.clone()], depth)?;
                let second_action =
                    self.apply_intrinsic_callback(second.clone(), vec![arg.clone()], depth)?;
                let second_value =
                    self.apply_intrinsic_callback(second_action, vec![environment.clone()], depth)?;
                Ok(VmVal::Tuple(vec![first_value, second_value].into()))
            }
            _ => Err(vm_err("E02105", "incorrect standard arrow argument count")),
        }
    }

    fn apply_split(
        &mut self,
        first: &VmVal,
        second: &VmVal,
        (left, right): (&VmVal, &VmVal),
        kleisli: bool,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let left_value = self.apply_intrinsic_callback(first.clone(), vec![left.clone()], depth)?;
        if kleisli {
            self.split_kleisli_result(left_value, second, right, depth)
        } else {
            let right_value =
                self.apply_intrinsic_callback(second.clone(), vec![right.clone()], depth)?;
            Ok(VmVal::Tuple(vec![left_value, right_value].into()))
        }
    }

    fn split_kleisli_result(
        &mut self,
        left: VmVal,
        second: &VmVal,
        arg: &VmVal,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        match left {
            VmVal::Data {
                ref type_name,
                ref ctor_name,
                ..
            } if type_name == "Maybe" && ctor_name == "Nothing"
                || type_name == "Either" && ctor_name == "Left" =>
            {
                Ok(left)
            }
            VmVal::Data {
                type_name,
                ctor_name,
                fields,
                ..
            } if matches!(
                (type_name.as_str(), ctor_name.as_str()),
                ("Maybe", "Just") | ("Either", "Right") | ("Identity", "Identity")
            ) =>
            {
                let [value] = fields.as_slice() else {
                    return Err(vm_err("E02101", "invalid Kleisli monadic payload"));
                };
                let right =
                    self.apply_intrinsic_callback(second.clone(), vec![arg.clone()], depth)?;
                map_monadic_value(right, |item| VmVal::Tuple(vec![value.clone(), item].into()))
            }
            VmVal::List(items) => {
                let mut pairs = Vec::new();
                for item in items {
                    let result =
                        self.apply_intrinsic_callback(second.clone(), vec![arg.clone()], depth)?;
                    let VmVal::List(right_items) = result else {
                        return Err(vm_err("E02114", "splitA expects matching List actions"));
                    };
                    pairs.extend(
                        right_items
                            .into_iter()
                            .map(|right| VmVal::Tuple(vec![item.clone(), right].into())),
                    );
                }
                Ok(VmVal::List(pairs.into()))
            }
            VmVal::Data {
                type_name, fields, ..
            } if type_name == "NonEmpty" => {
                let mut pairs = Vec::new();
                for item in non_empty_items(fields)? {
                    let result =
                        self.apply_intrinsic_callback(second.clone(), vec![arg.clone()], depth)?;
                    let VmVal::Data {
                        type_name, fields, ..
                    } = result
                    else {
                        return Err(vm_err("E02114", "splitA expects matching NonEmpty actions"));
                    };
                    if type_name != "NonEmpty" {
                        return Err(vm_err("E02114", "splitA expects matching NonEmpty actions"));
                    }
                    pairs.extend(
                        non_empty_items(fields)?
                            .into_iter()
                            .map(|right| VmVal::Tuple(vec![item.clone(), right].into())),
                    );
                }
                let mut pairs = pairs.into_iter();
                let head = pairs
                    .next()
                    .ok_or_else(|| vm_err("E02101", "empty NonEmpty action"))?;
                Ok(non_empty(head, pairs.collect()))
            }
            reader if resolve_closure_target(reader.clone()).is_ok() => Ok(vm_closure(
                "__typeclass_split_reader",
                vec![reader, second.clone(), arg.clone()],
            )),
            _ => Err(vm_err(
                "E02114",
                "could not resolve monad for Kleisli product",
            )),
        }
    }

    fn compose_kleisli_result(
        &mut self,
        inner: VmVal,
        outer: &VmVal,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        match inner {
            VmVal::Data {
                ref type_name,
                ref ctor_name,
                ..
            } if matches!(
                (type_name.as_str(), ctor_name.as_str()),
                ("Maybe", "Nothing") | ("Either", "Left")
            ) =>
            {
                Ok(inner)
            }
            VmVal::Data {
                type_name,
                ctor_name,
                fields,
                ..
            } if fields.len() == 1
                && matches!(
                    (type_name.as_str(), ctor_name.as_str()),
                    ("Maybe", "Just") | ("Either", "Right") | ("Identity", "Identity")
                ) =>
            {
                self.apply_intrinsic_callback(outer.clone(), fields.into_vec(), depth)
            }
            VmVal::List(items) => {
                let mut result = Vec::new();
                for item in items {
                    let VmVal::List(values) =
                        self.apply_intrinsic_callback(outer.clone(), vec![item], depth)?
                    else {
                        return Err(vm_err(
                            "E02114",
                            "Kleisli composition expects matching List actions",
                        ));
                    };
                    result.extend(values);
                }
                Ok(VmVal::List(result.into()))
            }
            VmVal::Data {
                type_name, fields, ..
            } if type_name == "NonEmpty" => {
                let mut result = Vec::new();
                for item in non_empty_items(fields)? {
                    let VmVal::Data {
                        type_name, fields, ..
                    } = self.apply_intrinsic_callback(outer.clone(), vec![item], depth)?
                    else {
                        return Err(vm_err(
                            "E02114",
                            "Kleisli composition expects matching NonEmpty actions",
                        ));
                    };
                    if type_name != "NonEmpty" {
                        return Err(vm_err(
                            "E02114",
                            "Kleisli composition expects matching NonEmpty actions",
                        ));
                    }
                    result.extend(non_empty_items(fields)?);
                }
                let mut result = result.into_iter();
                let head = result
                    .next()
                    .ok_or_else(|| vm_err("E02101", "empty NonEmpty action"))?;
                Ok(non_empty(head, result.collect()))
            }
            reader if resolve_closure_target(reader.clone()).is_ok() => Ok(vm_closure(
                "__typeclass_compose_reader_apply",
                vec![outer.clone(), reader],
            )),
            _ => Err(vm_err(
                "E02114",
                "could not resolve monad for Kleisli composition",
            )),
        }
    }

    fn make_choice(&self, left: bool, function: &VmVal) -> Result<VmVal, Box<Diagnostic>> {
        if let VmVal::Data {
            type_name, fields, ..
        } = function
            && type_name == "Kleisli"
        {
            let [function] = fields.as_slice() else {
                return Err(vm_err("E02101", "invalid Kleisli wrapper"));
            };
            let monad = self.callback_monad(function).unwrap_or_default();
            let symbol = if left {
                "__typeclass_left_kleisli"
            } else {
                "__typeclass_right_kleisli"
            };
            Ok(vm_wrapper(
                "Kleisli",
                vm_closure(symbol, vec![VmVal::String(monad), function.clone()]),
            ))
        } else {
            let symbol = if left {
                "__typeclass_left_pure"
            } else {
                "__typeclass_right_pure"
            };
            Ok(vm_closure(symbol, vec![function.clone()]))
        }
    }

    fn callback_monad(&self, function: &VmVal) -> Option<String> {
        let (name, captures) = resolve_closure_target(function.clone()).ok()?;
        if matches!(
            name.as_str(),
            "__typeclass_left_kleisli"
                | "__typeclass_right_kleisli"
                | "__typeclass_arr_apply"
                | "__typeclass_app_kleisli_payload"
                | "__typeclass_kleisli_cid_apply"
        ) && let Some(VmVal::String(monad)) = captures.first()
        {
            return Some(monad.clone());
        }
        match name.as_str() {
            "__typeclass_arrow_zero_list_apply" => return Some("List".to_owned()),
            "__typeclass_arrow_zero_maybe_apply" => return Some("Maybe".to_owned()),
            "__typeclass_arrow_plus_apply" => return self.callback_monad(captures.first()?),
            _ => {}
        }
        if matches!(
            VmIntrinsic::from_symbol(&name),
            Some(
                VmIntrinsic::PairApply { kleisli: true, .. }
                    | VmIntrinsic::SplitApply { kleisli: true, .. }
                    | VmIntrinsic::SplitChoiceApply { kleisli: true }
                    | VmIntrinsic::ComposeKleisli
                    | VmIntrinsic::FaninApply
            )
        ) {
            return self.callback_monad(captures.first()?);
        }
        let ty = self.funcs.get(&name)?.return_type.as_ref()?;
        type_head(ty)
    }

    fn apply_choice(
        &mut self,
        function: &VmVal,
        input: &VmVal,
        left: bool,
        monad: Option<&str>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let (is_left, item) = either_payload(input)?;
        if is_left != left {
            return match monad {
                Some(monad) => pure_choice(monad, input.clone()),
                None => Ok(input.clone()),
            };
        }
        let value = self.apply_intrinsic_callback(function.clone(), vec![item.clone()], depth)?;
        if monad.is_some() {
            map_choice(left, value)
        } else {
            Ok(either(left, value))
        }
    }
}

fn pair_inputs<'a>(
    value: &'a VmVal,
    error: &'static str,
) -> Result<(&'a VmVal, &'a VmVal), Box<Diagnostic>> {
    if let VmVal::Tuple(items) = value
        && let [first, second] = items.as_slice()
    {
        Ok((first, second))
    } else {
        Err(vm_err("E02101", error))
    }
}

fn arrow_pair_result(second: bool, other: &VmVal, value: VmVal) -> VmVal {
    let items = if second {
        vec![other.clone(), value]
    } else {
        vec![value, other.clone()]
    };
    VmVal::Tuple(items.into())
}

fn make_pair_arrow(second: bool, function: &VmVal) -> VmVal {
    if let Some(callback) = kleisli_field(function) {
        let symbol = if second {
            "__typeclass_second_kleisli"
        } else {
            "__typeclass_first_kleisli"
        };
        vm_wrapper("Kleisli", vm_closure(symbol, vec![callback.clone()]))
    } else {
        let symbol = if second {
            "__typeclass_second_pure"
        } else {
            "__typeclass_first_pure"
        };
        vm_closure(symbol, vec![function.clone()])
    }
}

fn either_payload(value: &VmVal) -> Result<(bool, &VmVal), Box<Diagnostic>> {
    if let VmVal::Data {
        type_name,
        ctor_name,
        fields,
        ..
    } = value
        && type_name == "Either"
        && let [item] = fields.as_slice()
    {
        return Ok((ctor_name == "Left", item));
    }
    Err(vm_err("E02101", "choice arrow expects an Either payload"))
}

fn make_binary_arrow(
    first: &VmVal,
    second: &VmVal,
    pure: &str,
    kleisli: &str,
) -> Result<VmVal, Box<Diagnostic>> {
    match (kleisli_field(first), kleisli_field(second)) {
        (Some(first), Some(second)) => Ok(vm_wrapper(
            "Kleisli",
            vm_closure(kleisli, vec![first.clone(), second.clone()]),
        )),
        (None, None) => Ok(vm_closure(pure, vec![first.clone(), second.clone()])),
        _ => Err(vm_err("E02114", "expected two arrows of the same type")),
    }
}

fn kleisli_field(value: &VmVal) -> Option<&VmVal> {
    if let VmVal::Data {
        type_name, fields, ..
    } = value
        && type_name == "Kleisli"
        && let [function] = fields.as_slice()
    {
        Some(function)
    } else {
        None
    }
}

fn non_empty_items(fields: VmFields) -> Result<Vec<VmVal>, Box<Diagnostic>> {
    let mut fields = fields.into_vec();
    if fields.len() == 2
        && let Some(VmVal::List(rest)) = fields.pop()
    {
        fields.extend(rest);
        Ok(fields)
    } else {
        Err(vm_err("E02101", "invalid NonEmpty payload"))
    }
}

fn non_empty(head: VmVal, rest: Vec<VmVal>) -> VmVal {
    VmVal::Data {
        type_name: "NonEmpty".to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: "NonEmpty".to_owned(),
        field_names: None,
        fields: vec![head, VmVal::List(rest.into())].into(),
        rc: VmRc::none(),
    }
}

fn type_head(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Con(name) => Some(name.clone()),
        TypeExpr::QualifiedCon(segments) => segments.last().cloned(),
        TypeExpr::App(head, _) => type_head(&head.node),
        TypeExpr::Fun { .. } | TypeExpr::DepFun { .. } => Some("__Fun".to_owned()),
        TypeExpr::Constrained { ty, .. }
        | TypeExpr::EffectAnnotated { ty, .. }
        | TypeExpr::Refined { base: ty, .. }
        | TypeExpr::Lazy(ty) => type_head(&ty.node),
        _ => None,
    }
}

fn either(left: bool, item: VmVal) -> VmVal {
    VmVal::Data {
        type_name: "Either".to_owned(),
        type_module: None,
        tag: if left { 0 } else { 1 },
        ctor_name: if left { "Left" } else { "Right" }.to_owned(),
        field_names: None,
        fields: vec![item].into(),
        rc: VmRc::none(),
    }
}

fn fold_alternative(value: &VmVal, list: bool) -> Result<VmVal, Box<Diagnostic>> {
    let values = foldable_values(value)?;
    if list {
        let mut members = Vec::new();
        for value in values {
            let VmVal::List(items) = value else {
                return Err(vm_err("E02114", "expected a List alternative"));
            };
            members.extend(items);
        }
        Ok(VmVal::List(members.into()))
    } else {
        for value in values {
            if let VmVal::Data {
                type_name,
                ctor_name,
                ..
            } = &value
                && type_name == "Maybe"
            {
                if ctor_name == "Just" {
                    return Ok(value);
                }
            } else {
                return Err(vm_err("E02114", "expected a Maybe alternative"));
            }
        }
        Ok(maybe_value(None))
    }
}

fn foldable_values(value: &VmVal) -> Result<Vec<VmVal>, Box<Diagnostic>> {
    match value {
        VmVal::List(items) => Ok(items.to_vec()),
        VmVal::Data {
            type_name,
            ctor_name,
            fields,
            ..
        } => match (type_name.as_str(), ctor_name.as_str(), fields.as_slice()) {
            ("Maybe", "Nothing", []) | ("Either", "Left", [_]) => Ok(Vec::new()),
            ("Identity", "Identity", [item])
            | ("Maybe", "Just", [item])
            | ("Either", "Right", [item]) => Ok(vec![item.clone()]),
            ("NonEmpty", "NonEmpty", _) => non_empty_items(fields.clone()),
            ("Set", _, [VmVal::List(items)]) => Ok(items.to_vec()),
            ("Map", _, [VmVal::List(entries)]) => entries
                .iter()
                .map(|entry| {
                    if let VmVal::Tuple(items) = entry
                        && let [_, value] = items.as_slice()
                    {
                        Ok(value.clone())
                    } else {
                        Err(vm_err("E02101", "corrupt Map entry"))
                    }
                })
                .collect(),
            _ => Err(vm_err("E02114", "no Foldable instance for runtime value")),
        },
        _ => Err(vm_err("E02114", "no Foldable instance for runtime value")),
    }
}

fn maybe_value(value: Option<VmVal>) -> VmVal {
    VmVal::Data {
        type_name: "Maybe".to_owned(),
        type_module: None,
        tag: u32::from(value.is_some()),
        ctor_name: if value.is_some() { "Just" } else { "Nothing" }.to_owned(),
        field_names: None,
        fields: value.into_iter().collect(),
        rc: VmRc::none(),
    }
}

fn pure_choice(monad: &str, value: VmVal) -> Result<VmVal, Box<Diagnostic>> {
    match monad {
        "Maybe" => Ok(maybe_value(Some(value))),
        "Identity" => Ok(vm_wrapper("Identity", value)),
        "Either" => Ok(either(false, value)),
        "List" => Ok(VmVal::List(vec![value].into())),
        "NonEmpty" => Ok(VmVal::Data {
            type_name: "NonEmpty".to_owned(),
            type_module: None,
            tag: 0,
            ctor_name: "NonEmpty".to_owned(),
            field_names: None,
            fields: vec![value, VmVal::List(Vec::new().into())].into(),
            rc: VmRc::none(),
        }),
        "__Fun" => Ok(vm_closure("__typeclass_reader_pure", vec![value])),
        _ => Err(vm_err(
            "E02114",
            "could not resolve pure for Kleisli choice",
        )),
    }
}

fn map_choice(left: bool, value: VmVal) -> Result<VmVal, Box<Diagnostic>> {
    if resolve_closure_target(value.clone()).is_ok() {
        return Ok(vm_closure(
            if left {
                "__typeclass_reader_left"
            } else {
                "__typeclass_reader_right"
            },
            vec![value],
        ));
    }
    map_monadic_value(value, |item| either(left, item))
}

fn map_monadic_value(value: VmVal, map: impl Fn(VmVal) -> VmVal) -> Result<VmVal, Box<Diagnostic>> {
    match value {
        VmVal::Data {
            ref type_name,
            ref ctor_name,
            ..
        } if type_name == "Maybe" && ctor_name == "Nothing"
            || type_name == "Either" && ctor_name == "Left" =>
        {
            Ok(value)
        }
        VmVal::Data {
            type_name,
            ctor_name,
            fields,
            ..
        } if matches!(ctor_name.as_str(), "Just" | "Right" | "Identity") => {
            let [value] = fields.as_slice() else {
                return Err(vm_err("E02101", "invalid Kleisli monadic payload"));
            };
            pure_choice(&type_name, map(value.clone()))
        }
        VmVal::Data {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields,
            ..
        } if type_name == "NonEmpty" => {
            let [value, VmVal::List(rest)] = fields.as_slice() else {
                return Err(vm_err("E02101", "invalid NonEmpty payload"));
            };
            Ok(VmVal::Data {
                type_name,
                type_module,
                tag,
                ctor_name,
                field_names,
                fields: vec![
                    map(value.clone()),
                    VmVal::List(rest.iter().cloned().map(&map).collect()),
                ]
                .into(),
                rc: VmRc::none(),
            })
        }
        VmVal::List(values) => Ok(VmVal::List(values.into_iter().map(&map).collect())),
        _ => Err(vm_err(
            "E02114",
            "could not resolve functor for Kleisli arrow",
        )),
    }
}
