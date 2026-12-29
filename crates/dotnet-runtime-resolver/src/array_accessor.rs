//! The members the VES supplies for array types (ECMA-335 II.14.2), and what a method token can
//! resolve to because of them.
use dotnet_types::{
    generics::{ArrayKind, ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::object::ArrayShape;
use dotnetdll::{prelude::*, resolved::signature::ManagedMethod};

/// A member of an array type that has no metadata row: the VES implements it.
///
/// Each takes one `int32` per dimension, or two for the lower-bound constructor. Vectors have
/// these members too, as if they were general arrays of rank 1 without the lower-bound
/// constructor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrayAccessor {
    /// `.ctor(int32 length, …)`. A general array takes one length per dimension. A vector takes
    /// one for itself and optionally one for each level of vectors nested in it, which it
    /// allocates as well: `int32[][]::.ctor(3, 4)` is three vectors of four elements.
    ConstructWithLengths { lengths: usize },
    /// `.ctor(int32 lowerBound, int32 length, …)`, one pair per dimension.
    ConstructWithBounds,
    /// `Get(int32 index, …) : T`
    Get,
    /// `Set(int32 index, …, T value) : void`
    Set,
    /// `Address(int32 index, …) : T&`
    Address,
}

impl ArrayAccessor {
    /// The constructor with `parameters` parameters of the array type with this kind and element,
    /// or `None` if it has no such constructor.
    pub fn constructor(kind: ArrayKind, element: &ConcreteType, parameters: usize) -> Option<Self> {
        let accepts_lengths = match kind {
            ArrayKind::Vector => (1..=1 + nested_vectors(element)).contains(&parameters),
            ArrayKind::General { rank } => parameters == rank,
        };
        if accepts_lengths {
            Some(Self::ConstructWithLengths {
                lengths: parameters,
            })
        } else if kind != ArrayKind::Vector && parameters == 2 * kind.rank() {
            Some(Self::ConstructWithBounds)
        } else {
            None
        }
    }

    /// The accessor that a reference to `name` with `signature` means on the array type with this
    /// kind and element, or `None` if it is not one of them.
    fn classify(
        name: &str,
        signature: &ManagedMethod<MethodType>,
        kind: ArrayKind,
        element: &ConcreteType,
    ) -> Option<Self> {
        let rank = kind.rank();
        if !signature.instance || !(1..=ArrayShape::MAX_RANK).contains(&rank) {
            return None;
        }
        let count = signature.parameters.len();
        let (accessor, int32_count) = match name {
            ".ctor" => (Self::constructor(kind, element, count)?, count),
            "Get" if count == rank => (Self::Get, rank),
            "Set" if count == rank + 1 => (Self::Set, rank),
            "Address" if count == rank => (Self::Address, rank),
            _ => return None,
        };
        signature.parameters[..int32_count]
            .iter()
            .all(is_int32)
            .then_some(accessor)
    }
}

impl std::fmt::Display for ArrayAccessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ConstructWithLengths { .. } | Self::ConstructWithBounds => ".ctor",
            Self::Get => "Get",
            Self::Set => "Set",
            Self::Address => "Address",
        })
    }
}

fn is_int32(parameter: &Parameter<MethodType>) -> bool {
    matches!(
        parameter,
        Parameter(_, ParameterType::Value(MethodType::Base(base)))
            if matches!(base.as_ref(), BaseType::Int32)
    )
}

/// How many levels of vector `element` is: 0 for `int`, 1 for `int[]`, 2 for `int[][]`.
fn nested_vectors(element: &ConcreteType) -> usize {
    std::iter::successors(Some(element), |ty| match ty.as_array() {
        Some((ArrayKind::Vector, inner)) => Some(inner),
        _ => None,
    })
    .count()
        - 1
}

/// An [`ArrayAccessor`] and the array type it is a member of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrayAccessorTarget {
    pub accessor: ArrayAccessor,
    pub kind: ArrayKind,
    /// The array type's element type, normalized as array objects store theirs.
    pub element: ConcreteType,
}

impl ArrayAccessorTarget {
    /// The accessor that a reference to `name` with `signature` means on `array`, or `None` if
    /// `array` is not an array type or has no such accessor.
    pub fn classify(
        name: &str,
        signature: &ManagedMethod<MethodType>,
        array: &ConcreteType,
    ) -> Option<Self> {
        let (kind, element) = array.as_array()?;
        Some(Self {
            accessor: ArrayAccessor::classify(name, signature, kind, element)?,
            kind,
            element: element.clone(),
        })
    }
}

impl std::fmt::Display for ArrayAccessorTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}{}::{}", self.element, self.kind, self.accessor)
    }
}

/// What a method token names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MethodTokenTarget {
    /// A method with a metadata row, and the lookup the callee runs under.
    Method(MethodDescription, GenericLookup),
    ArrayAccessor(ArrayAccessorTarget),
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_types::resolution::ResolutionS;
    use dotnetdll::binary::signature::encoded::ArrayShape;

    fn concrete(base: BaseType<ConcreteType>) -> ConcreteType {
        ConcreteType::new(ResolutionS::NULL, base)
    }

    fn vector(element: ConcreteType) -> ConcreteType {
        concrete(BaseType::Vector(vec![], element))
    }

    fn general(element: ConcreteType, rank: usize) -> ConcreteType {
        concrete(BaseType::Array(
            element,
            ArrayShape {
                rank,
                sizes: vec![],
                lower_bounds: vec![],
            },
        ))
    }

    fn int32() -> ConcreteType {
        concrete(BaseType::Int32)
    }

    fn signature(parameters: Vec<BaseType<MethodType>>) -> ManagedMethod<MethodType> {
        MethodSignature {
            instance: true,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: parameters
                .into_iter()
                .map(|base| {
                    Parameter(
                        vec![],
                        ParameterType::Value(MethodType::Base(Box::new(base))),
                    )
                })
                .collect(),
            return_type: ReturnType(vec![], None),
            varargs: None,
        }
    }

    fn accessor(name: &str, int32s: usize, array: &ConcreteType) -> Option<ArrayAccessor> {
        let signature = signature(vec![BaseType::Int32; int32s]);
        ArrayAccessorTarget::classify(name, &signature, array).map(|target| target.accessor)
    }

    #[test]
    fn constructors_follow_from_kind_and_element() {
        let arities = |array: &ConcreteType| {
            let (kind, element) = array.as_array().unwrap();
            (0..=5)
                .filter(|&count| ArrayAccessor::constructor(kind, element, count).is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(arities(&vector(int32())), [1]);
        assert_eq!(arities(&vector(vector(vector(int32())))), [1, 2, 3]);
        assert_eq!(arities(&vector(general(int32(), 2))), [1]);
        assert_eq!(arities(&general(int32(), 1)), [1, 2]);
        assert_eq!(arities(&general(vector(int32()), 2)), [2, 4]);
    }

    #[test]
    fn general_array_members_are_told_apart_by_name_and_parameter_count() {
        let array = general(int32(), 2);
        let lengths = ArrayAccessor::ConstructWithLengths { lengths: 2 };
        assert_eq!(accessor(".ctor", 2, &array), Some(lengths));
        assert_eq!(
            accessor(".ctor", 4, &array),
            Some(ArrayAccessor::ConstructWithBounds)
        );
        assert_eq!(accessor("Get", 2, &array), Some(ArrayAccessor::Get));
        assert_eq!(accessor("Set", 3, &array), Some(ArrayAccessor::Set));
        assert_eq!(accessor("Address", 2, &array), Some(ArrayAccessor::Address));
        for (name, count) in [
            (".ctor", 0),
            (".ctor", 1),
            (".ctor", 3),
            ("Get", 1),
            ("Get", 3),
            ("Set", 2),
            ("Address", 3),
            ("get_Length", 0),
        ] {
            assert_eq!(accessor(name, count, &array), None, "{name}({count})");
        }
    }

    #[test]
    fn a_vector_constructor_takes_one_length_per_nested_vector() {
        let jagged = vector(vector(int32()));
        for lengths in [1, 2] {
            assert_eq!(
                accessor(".ctor", lengths, &jagged),
                Some(ArrayAccessor::ConstructWithLengths { lengths })
            );
        }
        assert_eq!(accessor(".ctor", 3, &jagged), None);
        // Only vectors nest this way.
        assert_eq!(accessor(".ctor", 2, &vector(general(int32(), 2))), None);
        assert_eq!(
            accessor(".ctor", 1, &general(vector(int32()), 1)),
            Some(ArrayAccessor::ConstructWithLengths { lengths: 1 })
        );
        assert_eq!(
            accessor(".ctor", 2, &general(vector(int32()), 1)),
            Some(ArrayAccessor::ConstructWithBounds)
        );
    }

    #[test]
    fn the_target_keeps_the_array_kind_and_element() {
        let get = signature(vec![BaseType::Int32; 2]);
        let target = ArrayAccessorTarget::classify("Get", &get, &general(int32(), 2)).unwrap();
        assert_eq!(target.kind, ArrayKind::General { rank: 2 });
        assert_eq!(target.element, int32());
        assert_eq!(ArrayAccessorTarget::classify("Get", &get, &int32()), None);
    }

    #[test]
    fn indices_must_be_int32_on_an_instance_signature() {
        let array = general(int32(), 2);
        let wide = signature(vec![BaseType::Int64, BaseType::Int32]);
        assert_eq!(ArrayAccessorTarget::classify("Get", &wide, &array), None);
        // The value `Set` takes has the element type, whatever that is.
        let set = signature(vec![BaseType::Int32, BaseType::Int32, BaseType::String]);
        assert!(ArrayAccessorTarget::classify("Set", &set, &array).is_some());
        let mut static_get = signature(vec![BaseType::Int32; 2]);
        static_get.instance = false;
        assert_eq!(
            ArrayAccessorTarget::classify("Get", &static_get, &array),
            None
        );
    }

    #[test]
    fn a_rank_the_clr_cannot_load_has_no_accessors() {
        assert_eq!(accessor("Get", 33, &general(int32(), 33)), None);
        assert!(accessor("Get", 32, &general(int32(), 32)).is_some());
    }
}
