use super::{
    BaseTypeEnv, ByteRange, ClassConstraint, ClassInfo, CtorDef, DataInfo, InstanceInfo, Kind,
    KindScheme, Ty, TypeEnv, build_app_ty, build_arrow_kind, head_con_name,
    lower_type_expr_aliases,
};
use crate::stdlib::{TYPECLASSOPEDIA_MODULES, normalize_module_name, parsed_stdlib_module};
use crate::syntax::{CtorKind, Decl};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub(super) struct ImportedData {
    types: BTreeMap<String, DataInfo>,
    constructors: BTreeMap<String, CtorDef>,
    instances: Vec<InstanceInfo>,
}

impl TypeEnv {
    pub(super) fn import_typeclassopedia_data(&mut self, name: &str) {
        let Some((&module_name, data)) = self
            .base
            .typeclassopedia_data
            .get_key_value(normalize_module_name(name))
        else {
            return;
        };
        if !self.imported_typeclassopedia_data.insert(module_name) {
            return;
        }
        self.types.extend(data.types.clone());
        self.ctors.extend(data.constructors.clone());
        for instance in &data.instances {
            self.instances
                .entry(instance.class_name.clone())
                .or_default()
                .push(instance.clone());
        }
    }
}

fn constraint(class: &str, arg: Ty) -> ClassConstraint {
    ClassConstraint {
        class_name: class.to_owned(),
        args: vec![arg],
    }
}

impl BaseTypeEnv {
    pub(super) fn register_typeclassopedia(&mut self) {
        let unary = Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star));
        let binary = Kind::Arrow(Box::new(Kind::Star), Box::new(unary.clone()));
        let aliases = BTreeMap::new();

        for &module_name in TYPECLASSOPEDIA_MODULES {
            let module =
                parsed_stdlib_module(module_name).expect("parse embedded Typeclassopedia module");
            for decl in &module.decls {
                match &decl.node {
                    Decl::Class {
                        name,
                        supers,
                        params,
                        methods,
                        defaults,
                        ..
                    } => {
                        let kind = match name.as_str() {
                            "Alternative" | "MonadPlus" | "MonadFix" | "Contravariant"
                            | "Comonad" => &unary,
                            _ => &binary,
                        };
                        let supers = supers
                            .iter()
                            .map(|sp| ClassConstraint {
                                class_name: sp.node.class_name.clone(),
                                args: sp
                                    .node
                                    .args
                                    .iter()
                                    .map(|arg| lower_type_expr_aliases(&arg.node, &aliases))
                                    .collect(),
                            })
                            .collect();
                        let methods = methods
                            .iter()
                            .map(|method| {
                                (
                                    method.node.name.clone(),
                                    lower_type_expr_aliases(&method.node.ty.node, &aliases),
                                )
                            })
                            .collect();
                        self.classes.insert(
                            name.clone(),
                            ClassInfo {
                                declared: None,
                                // No method of these classes has a constraint of its own.
                                method_constraints: BTreeMap::new(),
                                supers,
                                params: params
                                    .iter()
                                    .map(|p| (p.name.clone(), kind.clone()))
                                    .collect(),
                                kind_vars: Vec::new(),
                                methods,
                                defaults: defaults.iter().map(|d| d.node.name.clone()).collect(),
                            },
                        );
                    }
                    Decl::Data {
                        name,
                        params,
                        ctors,
                        ..
                    } => {
                        let params: Vec<_> = params
                            .iter()
                            .map(|param| {
                                (
                                    param.name.clone(),
                                    if name == "Kleisli" && param.name == "m" {
                                        unary.clone()
                                    } else {
                                        Kind::Star
                                    },
                                )
                            })
                            .collect();
                        let args: Vec<_> = params.iter().map(|(v, _)| variable(v)).collect();
                        let data = self.typeclassopedia_data.entry(module_name).or_default();
                        data.types.insert(
                            name.clone(),
                            DataInfo {
                                kind: KindScheme::mono(build_arrow_kind(&params)),
                                params,
                                nonneg_indices: BTreeSet::new(),
                            },
                        );
                        for ctor in ctors {
                            let CtorKind::Positional(fields) = &ctor.node.kind else {
                                unreachable!("Typeclassopedia data use positional constructors")
                            };
                            data.constructors.insert(
                                ctor.node.name.clone(),
                                CtorDef {
                                    type_name: name.clone(),
                                    type_module: None,
                                    quantified_vars: args
                                        .iter()
                                        .filter_map(|arg| match arg {
                                            Ty::Var(name) => Some(name.clone()),
                                            _ => None,
                                        })
                                        .collect(),
                                    field_names: None,
                                    field_types: fields
                                        .iter()
                                        .map(|field| lower_type_expr_aliases(&field.node, &aliases))
                                        .collect(),
                                    ret_type: build_app_ty(name, &args),
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        self.register_typeclassopedia_instances();
    }

    fn register_typeclassopedia_instances(&mut self) {
        let mut instance = |class: &str, arg: Ty, constraints: Vec<ClassConstraint>| {
            let head = head_con_name(&arg);
            let definition = InstanceInfo {
                constraints,
                class_name: class.to_owned(),
                args: vec![arg],
                span: ByteRange::new(0, 0),
                is_written: false,
                methods: None,
            };
            if let Some(data) = self.typeclassopedia_data.values_mut().find(|data| {
                head.as_ref()
                    .is_some_and(|head| data.types.contains_key(head))
            }) {
                data.instances.push(definition);
            } else {
                self.instances
                    .entry(class.to_owned())
                    .or_default()
                    .push(definition);
            }
        };
        let unary = |name: &str, var: &str| build_app_ty(name, &[variable(var)]);
        let builtin = |name: &str| Ty::Con(name.to_owned());
        for class in ["Alternative", "MonadPlus", "MonadFix"] {
            for ty in ["Maybe", "List"] {
                instance(class, builtin(ty), Vec::new());
            }
        }

        for ty in ["Predicate", "Comparison", "Equivalence"] {
            instance("Contravariant", builtin(ty), Vec::new());
        }
        instance("Contravariant", unary("Op", "r"), Vec::new());
        for ty in ["Either", "__Tuple2"] {
            instance("Bifunctor", builtin(ty), Vec::new());
        }
        instance("Profunctor", builtin("__Fun"), Vec::new());
        for class in ["Functor", "Applicative", "Monad", "MonadFix"] {
            instance(class, unary("__Fun", "r"), Vec::new());
        }
        instance("MonadFix", unary("Either", "e"), Vec::new());
        for ty in [
            builtin("NonEmpty"),
            unary("__Tuple2", "e"),
            builtin("Identity"),
        ] {
            instance("Comonad", ty, Vec::new());
        }
        instance("Functor", unary("__Tuple2", "e"), Vec::new());

        for class in [
            "Functor",
            "Applicative",
            "Monad",
            "Foldable",
            "Traversable",
            "MonadFix",
        ] {
            instance(class, builtin("Identity"), Vec::new());
        }
        for class in ["Eq", "Ord", "Show"] {
            instance(
                class,
                unary("Identity", "a"),
                vec![constraint(class, variable("a"))],
            );
        }

        for class in ["Semigroupoid", "Category"] {
            instance(class, builtin("__Fun"), Vec::new());
            instance(class, builtin("Op"), Vec::new());
            instance(
                class,
                unary("Kleisli", "m"),
                vec![constraint("Monad", variable("m"))],
            );
        }
        for class in ["Arrow", "ArrowChoice", "ArrowApply"] {
            instance(class, builtin("__Fun"), Vec::new());
            instance(
                class,
                unary("Kleisli", "m"),
                vec![constraint("Monad", variable("m"))],
            );
        }
        for class in ["ArrowZero", "ArrowPlus"] {
            instance(
                class,
                unary("Kleisli", "m"),
                vec![constraint("MonadPlus", variable("m"))],
            );
        }
        instance("ArrowLoop", builtin("__Fun"), Vec::new());
        instance(
            "ArrowLoop",
            unary("Kleisli", "m"),
            vec![constraint("MonadFix", variable("m"))],
        );
    }
}

fn variable(name: &str) -> Ty {
    Ty::Var(name.to_owned())
}
