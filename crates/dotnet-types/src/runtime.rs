use crate::{
    TypeDescription, TypeResolver, WellKnown,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::ResolutionS,
};
use dotnetdll::{
    binary::signature::kinds::StandAloneCallingConvention,
    prelude::{BaseType, CallingConvention, MethodType, TypeSource, UserType, ValueKind},
    resolved::signature::{MethodSignature, Parameter, ParameterType, ReturnType},
};
use gc_arena::static_collect;
use std::{fmt::Debug, hash::Hash};

/// Encode a registry index as a guest-visible managed function pointer, reserving zero for null.
pub fn managed_method_pointer(index: usize) -> isize {
    isize::try_from(index)
        .ok()
        .and_then(|index| index.checked_add(1))
        .expect("managed method pointer token space exhausted")
}

/// Decode a guest-visible managed function pointer; native pointers are not registry tokens.
pub fn managed_method_index(pointer: isize) -> Option<usize> {
    usize::try_from(pointer).ok()?.checked_sub(1)
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RuntimeMethodSignature {
    pub instance: bool,
    pub explicit_this: bool,
    pub calling_convention: CallingConvention,
    pub return_type: Box<RuntimeType>,
    pub parameters: Vec<RuntimeType>,
}

impl Hash for RuntimeMethodSignature {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.instance.hash(state);
        self.explicit_this.hash(state);
        match self.calling_convention {
            CallingConvention::Default => 0u8.hash(state),
            CallingConvention::Vararg => 1u8.hash(state),
            CallingConvention::Generic(i) => {
                2u8.hash(state);
                i.hash(state);
            }
        }
        self.return_type.hash(state);
        self.parameters.hash(state);
    }
}

pub fn runtime_type_from_concrete(
    loader: &impl TypeResolver,
    concrete: &ConcreteType,
) -> Option<RuntimeType> {
    match concrete.get() {
        BaseType::Boolean => Some(RuntimeType::Boolean),
        BaseType::Char => Some(RuntimeType::Char),
        BaseType::Int8 => Some(RuntimeType::Int8),
        BaseType::UInt8 => Some(RuntimeType::UInt8),
        BaseType::Int16 => Some(RuntimeType::Int16),
        BaseType::UInt16 => Some(RuntimeType::UInt16),
        BaseType::Int32 => Some(RuntimeType::Int32),
        BaseType::UInt32 => Some(RuntimeType::UInt32),
        BaseType::Int64 => Some(RuntimeType::Int64),
        BaseType::UInt64 => Some(RuntimeType::UInt64),
        BaseType::Float32 => Some(RuntimeType::Float32),
        BaseType::Float64 => Some(RuntimeType::Float64),
        BaseType::IntPtr => Some(RuntimeType::IntPtr),
        BaseType::UIntPtr => Some(RuntimeType::UIntPtr),
        BaseType::Object => Some(RuntimeType::Object),
        BaseType::String => Some(RuntimeType::String),
        BaseType::Type {
            source: TypeSource::User(user),
            ..
        } => loader
            .locate_type(concrete.resolution(), *user)
            .ok()
            .map(|td| {
                match (
                    td.definition().namespace.as_deref(),
                    td.definition().name.as_ref(),
                ) {
                    (Some("System"), "Void") => RuntimeType::Void,
                    (Some("System"), "TypedReference") => RuntimeType::TypedReference,
                    (Some("System"), "Boolean") => RuntimeType::Boolean,
                    (Some("System"), "Char") => RuntimeType::Char,
                    (Some("System"), "SByte") => RuntimeType::Int8,
                    (Some("System"), "Byte") => RuntimeType::UInt8,
                    (Some("System"), "Int16") => RuntimeType::Int16,
                    (Some("System"), "UInt16") => RuntimeType::UInt16,
                    (Some("System"), "Int32") => RuntimeType::Int32,
                    (Some("System"), "UInt32") => RuntimeType::UInt32,
                    (Some("System"), "Int64") => RuntimeType::Int64,
                    (Some("System"), "UInt64") => RuntimeType::UInt64,
                    (Some("System"), "Single") => RuntimeType::Float32,
                    (Some("System"), "Double") => RuntimeType::Float64,
                    (Some("System"), "IntPtr") => RuntimeType::IntPtr,
                    (Some("System"), "UIntPtr") => RuntimeType::UIntPtr,
                    (Some("System"), "Object") => RuntimeType::Object,
                    (Some("System"), "String") => RuntimeType::String,
                    (Some("System"), "Delegate") => loader
                        .corlib_wkt(WellKnown::Delegate)
                        .ok()
                        .map(RuntimeType::Type)
                        .unwrap_or_else(|| RuntimeType::Type(td)),
                    (Some("System"), "MulticastDelegate") => loader
                        .corlib_wkt(WellKnown::MulticastDelegate)
                        .ok()
                        .map(RuntimeType::Type)
                        .unwrap_or_else(|| RuntimeType::Type(td)),
                    _ => {
                        // If the type has generic parameters but no args were supplied, this is
                        // a generic type definition (e.g. `typeof(IDictionary<,>)`).
                        let n_params = td.definition().generic_parameters.len();
                        if n_params > 0 {
                            let params = (0..n_params as u16)
                                .map(|index| RuntimeType::TypeParameter { owner: td, index })
                                .collect();
                            RuntimeType::Generic(td, params)
                        } else {
                            RuntimeType::Type(td)
                        }
                    }
                }
            }),
        BaseType::Type {
            source:
                TypeSource::Generic {
                    base: user,
                    parameters,
                },
            ..
        } => {
            let td = loader.locate_type(concrete.resolution(), *user).ok()?;
            let args = parameters
                .iter()
                .map(|p| runtime_type_from_concrete(loader, p))
                .collect::<Option<Vec<_>>>()?;
            Some(RuntimeType::Generic(td, args))
        }
        BaseType::Vector(_, inner) => {
            runtime_type_from_concrete(loader, inner).map(|t| RuntimeType::Vector(Box::new(t)))
        }
        BaseType::Array(inner, shape) => runtime_type_from_concrete(loader, inner)
            .map(|t| RuntimeType::Array(Box::new(t), shape.rank as u32)),
        BaseType::ValuePointer(_, Some(inner)) => {
            runtime_type_from_concrete(loader, inner).map(|t| RuntimeType::Pointer(Box::new(t)))
        }
        BaseType::ValuePointer(_, None) => Some(RuntimeType::IntPtr),
        _ => None,
    }
}

pub fn runtime_type_from_method_type(
    loader: &impl TypeResolver,
    source_resolution: ResolutionS,
    method_type: &MethodType,
    lookup: &GenericLookup,
) -> Option<RuntimeType> {
    let concrete = lookup
        .make_concrete(source_resolution, method_type.clone(), loader)
        .ok()?;
    runtime_type_from_concrete(loader, &concrete)
}

runtime_type_impls! {
    simple_types: {
        Boolean => "Boolean",
        Char => "Char",
        Int8 => "SByte",
        UInt8 => "Byte",
        Int16 => "Int16",
        UInt16 => "UInt16",
        Int32 => "Int32",
        UInt32 => "UInt32",
        Int64 => "Int64",
        UInt64 => "UInt64",
        Float32 => "Single",
        Float64 => "Double",
        IntPtr => "IntPtr",
        UIntPtr => "UIntPtr",
        Object => "Object",
        String => "String",
    },
    complex_types: {
        Void,
        TypedReference,
        Type(TypeDescription),
        Generic(TypeDescription, Vec<RuntimeType>),
        Vector(Box<RuntimeType>),
        Array(Box<RuntimeType>, u32),
        Pointer(Box<RuntimeType>),
        ByRef(Box<RuntimeType>),
        ValuePointer(Box<RuntimeType>, bool),
        FunctionPointer(RuntimeMethodSignature),
        TypeParameter {
            owner: TypeDescription,
            index: u16,
        },
        MethodParameter {
            owner: MethodDescription,
            index: u16,
        },
    },
    resolution: |loader| {
        Void | TypedReference => loader
            .corlib_wkt(WellKnown::Object)
            .expect("System.Object must exist")
            .resolution,
        Type(td) => td.resolution,
        Generic(td, _) => td.resolution,
        TypeParameter { owner, .. } => owner.resolution,
        MethodParameter { owner, .. } => owner.resolution(),

        Vector(_)
        | Array(_, _)
        | Pointer(_)
        | ByRef(_)
        | ValuePointer(_, _)
        | FunctionPointer(_) => loader
            .corlib_wkt(WellKnown::Object)
            .expect("System.Object must exist")
            .resolution,
    },
    get_name: {
        Void => "Void".to_string(),
        TypedReference => "TypedReference".to_string(),
        Type(td) | Generic(td, _) => td.definition().name.to_string(),
        Vector(t) => format!("{}[]", t.get_name()),
        Array(t, rank) => {
            let commas = if *rank > 1 {
                ",".repeat(*rank as usize - 1)
            } else {
                "".to_string()
            };
            format!("{}[{}]", t.get_name(), commas)
        },
        Pointer(t) => format!("{}*", t.get_name()),
        ByRef(t) => format!("{}&", t.get_name()),
        ValuePointer(t, _) => format!("{}*", t.get_name()),
        TypeParameter { owner, index } => owner
            .definition()
            .generic_parameters
            .get(*index as usize)
            .map(|p| p.name.to_string())
            .unwrap_or_else(|| format!("!{}", index)),
        MethodParameter { owner, index } => owner
            .method()
            .generic_parameters
            .get(*index as usize)
            .map(|p| p.name.to_string())
            .unwrap_or_else(|| format!("!!{}", index)),
        FunctionPointer(sig) => {
            let mut name = "method* ".to_string();
            name.push_str(&sig.return_type.get_name());
            name.push('(');
            for (i, p) in sig.parameters.iter().enumerate() {
                if i > 0 {
                    name.push_str(", ");
                }
                name.push_str(&p.get_name());
            }
            name.push(')');
            name
        },
    },
    to_concrete: |loader, corlib_res| {
        Void => ConcreteType::from(
            loader
                .corlib_wkt(WellKnown::Void)
                .expect("System.Void must exist"),
        ),
        TypedReference => ConcreteType::from(
            loader
                .corlib_wkt(WellKnown::TypedReference)
                .expect("System.TypedReference must exist"),
        ),
        Type(td) => ConcreteType::from(*td),
        Generic(td, args) => {
            let source = TypeSource::Generic {
                base: UserType::Definition(td.index),
                parameters: args.iter().map(|a| a.to_concrete(loader)).collect(),
            };
            ConcreteType::new(
                td.resolution,
                BaseType::Type {
                    source,
                    value_kind: None,
                },
            )
        },
        Vector(t) => {
            ConcreteType::new(corlib_res, BaseType::Vector(vec![], t.to_concrete(loader)))
        },
        Array(t, rank) => ConcreteType::new(
            corlib_res,
            BaseType::Array(
                t.to_concrete(loader),
                dotnetdll::binary::signature::encoded::ArrayShape {
                    rank: *rank as usize,
                    sizes: vec![],
                    lower_bounds: vec![],
                },
            ),
        ),
        Pointer(t) | ValuePointer(t, _) => {
            ConcreteType::new(
                corlib_res,
                BaseType::ValuePointer(vec![], Some(t.to_concrete(loader))),
            )
        },
        ByRef(t) => {
            let by_ref_type = loader
                .corlib_wkt(WellKnown::ByRef1)
                .expect("System.ByReference`1 not found");
            ConcreteType::new(
                by_ref_type.resolution,
                BaseType::Type {
                    source: TypeSource::Generic {
                        base: UserType::Definition(by_ref_type.index),
                        parameters: vec![t.to_concrete(loader)],
                    },
                    value_kind: Some(ValueKind::ValueType),
                },
            )
        },
        TypeParameter { .. } | MethodParameter { .. } => {
            ConcreteType::new(corlib_res, BaseType::Object)
        },
        FunctionPointer(sig) => {
            let parameters = sig.parameters.iter().map(|p| {
                Parameter(vec![], ParameterType::Value(p.to_concrete(loader)))
            }).collect();
            let return_type = match &*sig.return_type {
                Void => ReturnType(vec![], None),
                t => ReturnType(vec![], Some(ParameterType::Value(t.to_concrete(loader)))),
            };
            let calling_convention = match sig.calling_convention {
                CallingConvention::Default => StandAloneCallingConvention::DefaultManaged,
                CallingConvention::Vararg => StandAloneCallingConvention::Vararg,
                _ => StandAloneCallingConvention::DefaultManaged, // Default fallback
            };
            let managed_method = MethodSignature {
                instance: sig.instance,
                explicit_this: sig.explicit_this,
                calling_convention,
                parameters,
                return_type,
                varargs: None,
            };
            ConcreteType::new(corlib_res, BaseType::FunctionPointer(managed_method))
        },
    }
}

static_collect!(RuntimeType);

impl RuntimeType {
    /// The CLR's Type.ToString representation.
    pub fn display_name(&self, loader: &impl TypeResolver) -> String {
        self.format_name(loader, false)
            .unwrap_or_else(|| self.get_name())
    }

    /// The CLR's Type.FullName representation (absent for open constructed types).
    pub fn full_name(&self, loader: &impl TypeResolver) -> Option<String> {
        self.format_name(loader, true)
    }

    /// The CLR's Type.AssemblyQualifiedName representation.
    pub fn assembly_qualified_name(&self, loader: &impl TypeResolver) -> Option<String> {
        let name = self.full_name(loader)?;
        Some(format!("{name}, {}", self.assembly_display_name(loader)?))
    }

    /// The display name of the assembly that defines the type, or its element type.
    pub fn assembly_display_name(&self, loader: &impl TypeResolver) -> Option<String> {
        let assembly = self
            .assembly_resolution(loader)
            .definition()
            .assembly
            .clone()?;
        let version = assembly.version;
        let token = assembly
            .public_key
            .as_deref()
            .map(public_key_token)
            .unwrap_or_else(|| "null".into());
        Some(format!(
            "{}, Version={}.{}.{}.{}, Culture={}, PublicKeyToken={token}",
            assembly.name,
            version.major,
            version.minor,
            version.build,
            version.revision,
            assembly.culture.as_deref().unwrap_or("neutral"),
        ))
    }

    fn assembly_resolution(&self, loader: &impl TypeResolver) -> ResolutionS {
        match self {
            Self::Vector(t)
            | Self::Array(t, _)
            | Self::Pointer(t)
            | Self::ByRef(t)
            | Self::ValuePointer(t, _) => t.assembly_resolution(loader),
            _ => self.resolution(loader),
        }
    }

    fn format_name(&self, loader: &impl TypeResolver, full: bool) -> Option<String> {
        use RuntimeType::*;
        fn definition_name(td: &TypeDescription) -> std::string::String {
            fn nested(
                td: &TypeDescription,
                index: dotnetdll::prelude::TypeIndex,
            ) -> std::string::String {
                let def = &td.resolution.definition()[index];
                match def.encloser {
                    Some(parent) => format!("{}+{}", nested(td, parent), def.name),
                    None => def.type_name(),
                }
            }
            nested(td, td.index)
        }
        match self {
            Type(td) => Some(definition_name(td)),
            Generic(td, args) => {
                let mut name = definition_name(td);
                let definition = args.iter().enumerate().all(|(i, arg)| matches!(arg, TypeParameter { owner, index } if owner == td && *index as usize == i));
                if full && definition {
                    return Some(name);
                }
                let mut parts = Vec::with_capacity(args.len());
                for arg in args {
                    if full {
                        let arg_name = arg.format_name(loader, true)?;
                        let resolution = arg.assembly_resolution(loader);
                        let assembly = resolution.definition().assembly.as_ref()?;
                        let v = assembly.version;
                        let token = assembly
                            .public_key
                            .as_ref()
                            .map(|key| public_key_token(key))
                            .unwrap_or_else(|| "null".into());
                        parts.push(format!("[{arg_name}, {}, Version={}.{}.{}.{}, Culture={}, PublicKeyToken={token}]", assembly.name, v.major, v.minor, v.build, v.revision, assembly.culture.as_deref().unwrap_or("neutral")));
                    } else {
                        parts.push(arg.display_name(loader));
                    }
                }
                name.push('[');
                name.push_str(&parts.join(","));
                name.push(']');
                Some(name)
            }
            Vector(t) => Some(format!("{}[]", t.format_name(loader, full)?)),
            Array(t, rank) => Some(format!(
                "{}[{}]",
                t.format_name(loader, full)?,
                if *rank == 1 {
                    "*".into()
                } else {
                    ",".repeat(rank.saturating_sub(1) as usize)
                }
            )),
            Pointer(t) | ValuePointer(t, _) => Some(format!("{}*", t.format_name(loader, full)?)),
            ByRef(t) => Some(format!("{}&", t.format_name(loader, full)?)),
            TypeParameter { .. } | MethodParameter { .. } if full => None,
            TypeParameter { .. } | MethodParameter { .. } | FunctionPointer(_) => {
                Some(self.get_name())
            }
            _ => Some(format!("System.{}", self.get_name())),
        }
    }
}

// ECMA-335 assembly identities use the last eight bytes of SHA-1, reversed.
fn public_key_token(key: &[u8]) -> String {
    let mut bytes = key.to_vec();
    let bits = (bytes.len() as u64) * 8;
    bytes.push(0x80);
    while bytes.len() % 64 != 56 {
        bytes.push(0);
    }
    bytes.extend_from_slice(&bits.to_be_bytes());
    let mut h = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for chunk in bytes.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let digest: Vec<u8> = h.iter().flat_map(|x| x.to_be_bytes()).collect();
    digest[12..]
        .iter()
        .rev()
        .map(|b| format!("{b:02x}"))
        .collect()
}
