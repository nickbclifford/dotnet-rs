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

    /// Whether the two differ at most in sign, so that an array of one can hold the elements of
    /// the other unchanged. `Boolean` and `Char` equal only themselves.
    pub fn same_representation(self, other: Self) -> bool {
        self.signed() == other.signed()
    }

    fn signed(self) -> Self {
        match self {
            Self::U8 => Self::I8,
            Self::U16 => Self::I16,
            Self::U32 => Self::I32,
            Self::U64 => Self::I64,
            other => other,
        }
    }

    /// The size in bytes of a value of this kind.
    pub fn size(self) -> usize {
        match self {
            Self::Bool | Self::I8 | Self::U8 => 1,
            Self::Char | Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
        }
    }

    /// Converts a stored value of this kind to the stored form of `to`, which it must widen to.
    /// `None` if `data` is shorter than this kind or `out` is not exactly the size of `to`.
    pub fn widen_bytes(self, to: Self, data: &[u8], out: &mut [u8]) -> Option<()> {
        debug_assert!(self.can_widen_to(to));
        if out.len() != to.size() {
            return None;
        }
        match (to, self.read(data)?) {
            (Self::F32, Num::Int(v)) => out.copy_from_slice(&(v as f32).to_le_bytes()),
            (Self::F32, Num::Float(v)) => out.copy_from_slice(&(v as f32).to_le_bytes()),
            (Self::F64, Num::Int(v)) => out.copy_from_slice(&(v as f64).to_le_bytes()),
            (Self::F64, Num::Float(v)) => out.copy_from_slice(&v.to_le_bytes()),
            (_, Num::Int(v)) => out.copy_from_slice(&v.to_le_bytes()[..to.size()]),
            // Widening never turns a float into an integer.
            (_, Num::Float(_)) => return None,
        }
        Some(())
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
            U16 => matches!(to, Char | I32 | U32 | I64 | U64 | F32 | F64),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn widen<const N: usize>(from: Prim, to: Prim, data: &[u8]) -> Option<[u8; N]> {
        let mut out = [0; N];
        from.widen_bytes(to, data, &mut out).map(|()| out)
    }

    #[test]
    fn widening_extends_by_the_sign_of_the_source() {
        assert_eq!(
            widen(Prim::I8, Prim::I32, &[0xFE]),
            Some((-2i32).to_le_bytes())
        );
        assert_eq!(
            widen(Prim::U8, Prim::I32, &[0xFE]),
            Some(254i32.to_le_bytes())
        );
        assert_eq!(
            widen(Prim::U32, Prim::U64, &u32::MAX.to_le_bytes()),
            Some(u64::from(u32::MAX).to_le_bytes())
        );
        assert_eq!(
            widen(Prim::Char, Prim::U16, &0xD800u16.to_le_bytes()),
            Some(0xD800u16.to_le_bytes())
        );
        assert_eq!(
            widen(Prim::I64, Prim::F64, &(-3i64).to_le_bytes()),
            Some((-3f64).to_le_bytes())
        );
        assert_eq!(
            widen(Prim::F32, Prim::F64, &1.5f32.to_le_bytes()),
            Some(1.5f64.to_le_bytes())
        );
    }

    #[test]
    fn char_and_uint16_widen_to_each_other() {
        assert!(Prim::Char.can_widen_to(Prim::U16));
        assert!(Prim::U16.can_widen_to(Prim::Char));
    }

    #[test]
    fn widening_rejects_buffers_of_the_wrong_size() {
        assert_eq!(widen::<4>(Prim::I32, Prim::I64, &[0; 4]), None);
        assert_eq!(widen::<8>(Prim::I32, Prim::I64, &[0; 3]), None);
    }

    #[test]
    fn representation_ignores_sign_and_nothing_else() {
        assert!(Prim::I32.same_representation(Prim::U32));
        assert!(Prim::U8.same_representation(Prim::I8));
        assert!(!Prim::Bool.same_representation(Prim::U8));
        assert!(!Prim::Char.same_representation(Prim::U16));
        assert!(!Prim::F32.same_representation(Prim::I32));
    }
}
