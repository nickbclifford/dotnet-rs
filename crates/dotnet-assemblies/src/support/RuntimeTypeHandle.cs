using System.Runtime.CompilerServices;
using System.Runtime.Serialization;
using JetBrains.Annotations;

namespace DotnetRs;

[Stub(InPlaceOf = "System.RuntimeTypeHandle")]
public struct RuntimeTypeHandle : IEquatable<RuntimeTypeHandle>, ISerializable
{
    [RuntimeSlot(RuntimeSlotId.RuntimeTypeHandleValue)]
    [UsedImplicitly] private nint _value;
    public IntPtr Value => ToIntPtr(this);
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern RuntimeTypeHandle(nint value);
    
    public override bool Equals(object? obj)
    {
        if (obj is RuntimeTypeHandle o)
        {
            return Equals(o);
        }
        return false;
    }
    public bool Equals(RuntimeTypeHandle other) => other._value == _value;
    public static bool operator ==(object left, RuntimeTypeHandle right) => right.Equals(left);
    public static bool operator !=(object left, RuntimeTypeHandle right) => !(left == right);
    public static bool operator ==(RuntimeTypeHandle left, object right) => left.Equals(right);
    public static bool operator !=(RuntimeTypeHandle left, object right) => !(left == right);
    
    public static RuntimeTypeHandle FromIntPtr(IntPtr value) => new (value);

    // CoreLib's ComparerHelpers builds the default comparers through this seam, and
    // ArraySortHelper<TKey, TValue> its default sort helper through the two-argument overload.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object CreateInstanceForAnotherGenericParameter(RuntimeType type, RuntimeType genericParameter);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object CreateInstanceForAnotherGenericParameter(RuntimeType type, RuntimeType genericParameter1, RuntimeType genericParameter2);
    
    public override int GetHashCode() => _value.GetHashCode();
    
    // obsolete according to docs, so I won't bother
    public void GetObjectData(SerializationInfo info, StreamingContext context) { }

    public static IntPtr ToIntPtr(RuntimeTypeHandle rth) => rth._value;
}