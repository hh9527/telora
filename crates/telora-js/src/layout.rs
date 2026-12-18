//! Closed `Telora TypeId -> JS` structural layout description.
use std::collections::BTreeMap;
use telora_core::mir::{Mir, TypeConstructor as T, TypeId, TypeOperation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsTypeKind {
    Int,
    Float,
    Bool,
    Unit,
    String,
    Bytes,
    Meta,
    Handle,
    Function,
    Never,
    Record,
    Tuple,
    Newtype,
    Enum,
    Option,
    Result,
    FoldControl,
    Array,
    Dict,
    Map,
    CompileTime,
}

#[derive(Clone, Debug)]
pub struct JsTypeInfo {
    pub kind: JsTypeKind,
    pub field_names: Vec<String>,
    pub field_types: Vec<TypeId>,
    pub variant_names: Vec<String>,
    pub variant_payloads: Vec<Option<TypeId>>,
    pub elem: Option<TypeId>,
    pub key: Option<TypeId>,
}

impl Default for JsTypeInfo {
    fn default() -> Self {
        Self {
            kind: JsTypeKind::CompileTime,
            field_names: Vec::new(),
            field_types: Vec::new(),
            variant_names: Vec::new(),
            variant_payloads: Vec::new(),
            elem: None,
            key: None,
        }
    }
}

pub struct JsTypeRegistry {
    pub infos: Vec<JsTypeInfo>,
    pub value_type: Option<usize>,
}

impl JsTypeRegistry {
    pub fn build(mir: &Mir) -> Result<Self, String> {
        let value_type = mir.types.iter().enumerate().find_map(|(i, ty)| {
            let T::Nominal(sym) = ty.constructor else {
                return None;
            };
            let s = &mir.symbols[sym.index()];
            (s.name == "Value"
                && s.module
                    .is_some_and(|m| mir.modules[m.index()].name.as_str() == "std/value"))
            .then_some(i)
        });

        let def_by_sym: BTreeMap<_, _> = mir
            .type_definitions
            .iter()
            .enumerate()
            .map(|(idx, d)| (d.symbol, idx))
            .collect();

        let mut infos = Vec::with_capacity(mir.types.len());
        for (i, ty) in mir.types.iter().enumerate() {
            let mut info = JsTypeInfo::default();
            match &ty.constructor {
                T::Int => info.kind = JsTypeKind::Int,
                T::Float => info.kind = JsTypeKind::Float,
                T::Bool => info.kind = JsTypeKind::Bool,
                T::String => info.kind = JsTypeKind::String,
                T::Bytes => info.kind = JsTypeKind::Bytes,
                T::Type | T::TypeOf => info.kind = JsTypeKind::Meta,
                T::Native(_) => info.kind = JsTypeKind::Handle,
                T::Never => info.kind = JsTypeKind::Never,
                T::Tuple if ty.arguments.is_empty() => info.kind = JsTypeKind::Unit,
                T::Tuple => {
                    info.kind = JsTypeKind::Tuple;
                    for (k, &arg) in ty.arguments.iter().enumerate() {
                        info.field_names.push(k.to_string());
                        info.field_types.push(arg);
                    }
                }
                T::Newtype => {
                    info.kind = JsTypeKind::Newtype;
                    info.field_names.push("0".into());
                    info.field_types.push(ty.arguments[0]);
                }
                T::Record(names) => {
                    info.kind = JsTypeKind::Record;
                    for (name, &arg) in names.iter().zip(&ty.arguments) {
                        info.field_names.push(name.clone());
                        info.field_types.push(arg);
                    }
                }
                T::Enum(variants) => {
                    info.kind = JsTypeKind::Enum;
                    let mut args = ty.arguments.iter().copied();
                    for (name, has_payload) in variants {
                        let p = if *has_payload {
                            Some(args.next().ok_or("telora-js: enum variant missing payload")?)
                        } else {
                            None
                        };
                        info.variant_names.push(name.clone());
                        info.variant_payloads.push(p);
                    }
                }
                T::Option | T::Result | T::FoldControl => {
                    info.kind = match ty.constructor {
                        T::Option => JsTypeKind::Option,
                        T::Result => JsTypeKind::Result,
                        _ => JsTypeKind::FoldControl,
                    };
                    let variants: &[(&str, Option<usize>)] = match ty.constructor {
                        T::Option => &[("None", None), ("Some", Some(0))],
                        T::Result => &[("Err", Some(1)), ("Ok", Some(0))],
                        _ => &[("Break", Some(1)), ("Continue", Some(0))],
                    };
                    for &(name, arg_i) in variants {
                        info.variant_names.push(name.into());
                        info.variant_payloads.push(arg_i.map(|a| ty.arguments[a]));
                    }
                }
                T::Nominal(sym) => {
                    if let (Some(&def_idx), Some(nlay)) =
                        (def_by_sym.get(sym), &mir.type_layouts[i])
                    {
                        let def = &mir.type_definitions[def_idx];
                        match def.operation {
                            TypeOperation::Struct => {
                                info.kind = JsTypeKind::Record;
                                for (m, &mt) in def.members.iter().zip(&nlay.members) {
                                    let fty = mt.ok_or("telora-js: missing nominal field type")?;
                                    info.field_names.push(m.name.clone());
                                    info.field_types.push(fty);
                                }
                            }
                            TypeOperation::Newtype => {
                                info.kind = JsTypeKind::Newtype;
                                let inner = nlay
                                    .members
                                    .first()
                                    .copied()
                                    .flatten()
                                    .ok_or("telora-js: missing newtype inner type")?;
                                info.field_names.push("0".into());
                                info.field_types.push(inner);
                            }
                            TypeOperation::Enum => {
                                info.kind = JsTypeKind::Enum;
                                for (m, &mt) in def.members.iter().zip(&nlay.members) {
                                    info.variant_names.push(m.name.clone());
                                    info.variant_payloads.push(mt);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                T::Array => {
                    info.kind = JsTypeKind::Array;
                    info.elem = Some(ty.arguments[0]);
                }
                T::Dict => {
                    let val_ty = ty.arguments[0];
                    let key_ty = ty.arguments[1];
                    info.kind = if mir.types[key_ty.index()].constructor == T::String {
                        JsTypeKind::Dict
                    } else {
                        JsTypeKind::Map
                    };
                    info.elem = Some(val_ty);
                    info.key = Some(key_ty);
                }
                T::Function => info.kind = JsTypeKind::Function,
                T::Unchecked
                | T::Meta
                | T::Namespace(_)
                | T::Parameter(_)
                | T::Bound(_)
                | T::Quantified(_)
                | T::TypeFunction(_)
                | T::StagedTypeFn(_)
                | T::StagedFn(_)
                | T::TypeIndex(_)
                | T::TypeList
                | T::ArrayLiteral
                | T::TupleLiteral => {}
            }
            infos.push(info);
        }

        // Propagate Unchecked(Owner) layout aliases.
        for (i, ty) in mir.types.iter().enumerate() {
            if ty.constructor == T::Unchecked
                && let Some(&owner) = ty.arguments.first()
            {
                infos[i] = infos[owner.index()].clone();
            }
        }

        Ok(Self { infos, value_type })
    }

    pub fn info(&self, ty: TypeId) -> &JsTypeInfo {
        &self.infos[ty.index()]
    }

    pub fn is_value_type(&self, ty: TypeId) -> bool {
        self.value_type == Some(ty.index())
    }
}
