using System.Runtime.CompilerServices;

namespace DotnetRs;

/// <summary>
/// The members the VES supplies for array types (ECMA-335 II.14.2), for <see cref="ArrayTypeMembers"/>.
/// Each runs what <c>newobj</c> or <c>call</c> of the member runs, with its checks and exceptions.
/// </summary>
/// <remarks>
/// <c>arrayType</c> is always the <see cref="RuntimeType"/> of an array type without open type
/// parameters, <c>array</c> an instance of it or null, and there is one index per dimension.
/// </remarks>
internal static class ArrayAccessors
{
    /// <summary>A new array from the arguments of one of the type's constructors.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern object Construct(Type arrayType, int[] arguments);

    /// <summary>The element, boxed if it is a value type. A pointer comes back as an IntPtr.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern object? Get(Type arrayType, object? array, int[] indices);

    /// <summary>The element that the result of <c>Address</c> points to, as <see cref="Get"/> returns it.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern object? Address(Type arrayType, object? array, int[] indices);

    /// <param name="value">What <c>RuntimeType.CheckValue</c> returned for the element type.</param>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern void Set(Type arrayType, object? array, int[] indices, object? value);

    /// <summary>A handle that <c>MethodBase.GetMethodFromHandle</c> turns back into <paramref name="method"/>.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern System.RuntimeMethodHandle HandleOf(System.Reflection.MethodBase method);
}
