use super::{Vm, VmIntrinsic, VmVal, resolve_closure_target, vm_closure, vm_err, vm_wrapper};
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
            _ => Err(vm_err("E02105", "incorrect standard arrow argument count")),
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
            "__typeclass_left_kleisli" | "__typeclass_right_kleisli"
        ) && let Some(VmVal::String(monad)) = captures.first()
        {
            return Some(monad.clone());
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
        let VmVal::Data {
            type_name,
            ctor_name,
            fields,
            ..
        } = input
        else {
            return Err(vm_err("E02101", "choice arrow expects Either"));
        };
        let [item] = fields.as_slice() else {
            return Err(vm_err("E02101", "choice arrow expects an Either payload"));
        };
        if type_name != "Either" {
            return Err(vm_err("E02101", "choice arrow expects Either"));
        }
        if (ctor_name == "Left") != left {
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
        fields: vec![item],
    }
}

fn pure_choice(monad: &str, value: VmVal) -> Result<VmVal, Box<Diagnostic>> {
    match monad {
        "Maybe" => Ok(VmVal::Data {
            type_name: "Maybe".to_owned(),
            type_module: None,
            tag: 1,
            ctor_name: "Just".to_owned(),
            field_names: None,
            fields: vec![value],
        }),
        "Identity" => Ok(vm_wrapper("Identity", value)),
        "Either" => Ok(either(false, value)),
        "List" => Ok(VmVal::List(vec![value])),
        "NonEmpty" => Ok(VmVal::Data {
            type_name: "NonEmpty".to_owned(),
            type_module: None,
            tag: 0,
            ctor_name: "NonEmpty".to_owned(),
            field_names: None,
            fields: vec![value, VmVal::List(Vec::new())],
        }),
        "__Fun" => Ok(vm_closure("__typeclass_reader_pure", vec![value])),
        _ => Err(vm_err(
            "E02114",
            "could not resolve pure for Kleisli choice",
        )),
    }
}

fn map_choice(left: bool, value: VmVal) -> Result<VmVal, Box<Diagnostic>> {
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
            pure_choice(&type_name, either(left, value.clone()))
        }
        VmVal::Data {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields,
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
                    either(left, value.clone()),
                    VmVal::List(
                        rest.iter()
                            .cloned()
                            .map(|item| either(left, item))
                            .collect(),
                    ),
                ],
            })
        }
        VmVal::List(values) => Ok(VmVal::List(
            values.into_iter().map(|item| either(left, item)).collect(),
        )),
        reader if resolve_closure_target(reader.clone()).is_ok() => Ok(vm_closure(
            if left {
                "__typeclass_reader_left"
            } else {
                "__typeclass_reader_right"
            },
            vec![reader],
        )),
        _ => Err(vm_err(
            "E02114",
            "could not resolve functor for Kleisli choice",
        )),
    }
}
