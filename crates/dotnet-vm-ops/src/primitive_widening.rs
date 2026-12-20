//! Primitive conversions shared by reflection binding and array stores.
use dotnet_types::TypeDescription;
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef},
};
use dotnetdll::prelude::{BaseType, MemberType};

/// Primitive kinds that take part in CLR argument widening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prim {
    Bool,
    Char,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Prim {
    fn from_base<T>(base: &BaseType<T>) -> Option<Self> {
        Some(match base {
            BaseType::Boolean => Self::Bool,
            BaseType::Char => Self::Char,
            BaseType::Int8 => Self::I8,
            BaseType::UInt8 => Self::U8,
            BaseType::Int16 => Self::I16,
            BaseType::UInt16 => Self::U16,
            BaseType::Int32 => Self::I32,
            BaseType::UInt32 => Self::U32,
            BaseType::Int64 => Self::I64,
            BaseType::UInt64 => Self::U64,
            BaseType::Float32 => Self::F32,
            BaseType::Float64 => Self::F64,
            _ => return None,
        })
    }

    /// The primitive a type stores as: itself for `System.*` primitives, the underlying type for
    /// enums.
    pub fn of_type(td: &TypeDescription) -> Option<Self> {
        if let Some(underlying) = td.is_enum() {
            return match underlying {
                MemberType::Base(base) => Self::from_base(&**base),
                _ => None,
            };
        }
        let definition = td.definition();
        if definition.namespace.as_deref() != Some("System") {
            return None;
        }
        Some(match definition.name.as_ref() {
            "Boolean" => Self::Bool,
            "Char" => Self::Char,
            "SByte" => Self::I8,
            "Byte" => Self::U8,
            "Int16" => Self::I16,
            "UInt16" => Self::U16,
            "Int32" => Self::I32,
            "UInt32" => Self::U32,
            "Int64" => Self::I64,
            "UInt64" => Self::U64,
            "Single" => Self::F32,
            "Double" => Self::F64,
            _ => return None,
        })
    }

    /// The CLR's `CanPrimitiveWiden` table.
    pub fn can_widen_to(self, to: Self) -> bool {
        use Prim::*;
        if self == to {
            return true;
        }
        match self {
            Bool | F64 => false,
            Char => matches!(to, U16 | I32 | U32 | I64 | U64 | F32 | F64),
            I8 => matches!(to, I16 | I32 | I64 | F32 | F64),
            U8 => matches!(to, Char | I16 | U16 | I32 | U32 | I64 | U64 | F32 | F64),
            I16 => matches!(to, I32 | I64 | F32 | F64),
            U16 => matches!(to, I32 | U32 | I64 | U64 | F32 | F64),
            I32 => matches!(to, I64 | F32 | F64),
            U32 => matches!(to, I64 | U64 | F32 | F64),
            I64 | U64 => matches!(to, F32 | F64),
            F32 => matches!(to, F64),
        }
    }

    fn read(self, data: &[u8]) -> Option<Num> {
        Some(match self {
            Self::Bool | Self::U8 => Num::Int(i128::from(*data.first()?)),
            Self::I8 => Num::Int(i128::from(*data.first()? as i8)),
            Self::Char | Self::U16 => Num::Int(i128::from(u16::from_le_bytes(
                data.get(..2)?.try_into().ok()?,
            ))),
            Self::I16 => Num::Int(i128::from(i16::from_le_bytes(
                data.get(..2)?.try_into().ok()?,
            ))),
            Self::I32 => Num::Int(i128::from(i32::from_le_bytes(
                data.get(..4)?.try_into().ok()?,
            ))),
            Self::U32 => Num::Int(i128::from(u32::from_le_bytes(
                data.get(..4)?.try_into().ok()?,
            ))),
            Self::I64 => Num::Int(i128::from(i64::from_le_bytes(
                data.get(..8)?.try_into().ok()?,
            ))),
            Self::U64 => Num::Int(i128::from(u64::from_le_bytes(
                data.get(..8)?.try_into().ok()?,
            ))),
            Self::F32 => Num::Float(f64::from(f32::from_le_bytes(
                data.get(..4)?.try_into().ok()?,
            ))),
            Self::F64 => Num::Float(f64::from_le_bytes(data.get(..8)?.try_into().ok()?)),
        })
    }

    fn stack_value<'gc>(self, value: Num) -> StackValue<'gc> {
        match (self, value) {
            (Self::F32, Num::Int(v)) => StackValue::NativeFloat(f64::from(v as f32)),
            (Self::F32, Num::Float(v)) => StackValue::NativeFloat(f64::from(v as f32)),
            (Self::F64, Num::Int(v)) => StackValue::NativeFloat(v as f64),
            (Self::F64, Num::Float(v)) => StackValue::NativeFloat(v),
            (Self::I64 | Self::U64, Num::Int(v)) => StackValue::Int64(v as i64),
            (_, Num::Int(v)) => StackValue::Int32(v as i32),
            // Widening never narrows a float into an integer.
            (_, Num::Float(v)) => StackValue::Int32(v as i32),
        }
    }
}

#[derive(Clone, Copy)]
enum Num {
    Int(i128),
    Float(f64),
}

/// Convert the boxed primitive or enum in `arg` to the primitive kind `to`.
pub fn widen_boxed<'gc>(arg: ObjectRef<'gc>, from: Prim, to: Prim) -> Option<StackValue<'gc>> {
    let value = arg.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(o) => o.instance_storage.with_data(|data| from.read(data)),
        _ => None,
    })?;
    Some(to.stack_value(value))
}
