using System.Runtime.CompilerServices;

namespace DotnetRs;

/// <summary>How the elements of one array become the elements of another.</summary>
/// <remarks>
/// The values are the discriminants of <c>ArrayCopyKind</c> in
/// <c>crates/dotnet-intrinsics-core/src/array_ops.rs</c>.
/// </remarks>
internal enum ArrayCopyKind
{
    /// <summary>The source's element type cannot become the destination's.</summary>
    Mismatch = 0,

    /// <summary>The stored representation is copied as it is.</summary>
    Unchanged = 1,

    /// <summary>Primitives are converted to a wider primitive.</summary>
    Widen = 2,

    /// <summary>Value types are boxed.</summary>
    Box = 3,

    /// <summary>Boxes are unboxed, each checked.</summary>
    Unbox = 4,

    /// <summary>References are stored, each checked.</summary>
    Cast = 5,
}

/// <summary>
/// The array primitives the VM supplies. They take positions in the array's row-major storage,
/// counted from 0 whatever the rank and lower bounds; <see cref="FlatIndex(object, int[])"/>
/// computes one. The public members of <see cref="Array"/> check their arguments before calling
/// these.
/// </summary>
internal static class ArrayOps
{
    /// <summary>
    /// A zeroed array with one dimension per length, counted from the lower bounds or from 0. One
    /// dimension from 0 is a vector. Throws the CLR's exceptions for an element type that arrays
    /// cannot have, then for too many dimensions, then for dimensions that are too large.
    /// </summary>
    /// <param name="elementType">A <see cref="RuntimeType"/>.</param>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern System.Array Create(Type elementType, int[] lengths, int[]? lowerBounds);

    /// <summary>
    /// The position of the element at <paramref name="index"/> of an array of rank 1. Throws
    /// IndexOutOfRangeException when there is none.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern int FlatIndex(object array, int index);

    /// <summary>
    /// The position of the element at <paramref name="indices"/>, one per dimension. Throws
    /// IndexOutOfRangeException when there is none.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern int FlatIndex(object array, int[] indices);

    /// <summary>The element at a position, boxed if it is a value type.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern object? GetFlat(object array, int position);

    /// <summary>
    /// Stores <paramref name="value"/> at a position with the conversions of Array.SetValue: null
    /// zeroes a value type, and a boxed primitive is widened.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern void SetFlat(object array, int position, object? value);

    /// <summary>Zeroes a range of elements.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern void ClearFlat(object array, int position, int length);

    /// <summary>An <see cref="ArrayCopyKind"/>, from the element types alone.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern int ClassifyCopy(object source, object destination);

    /// <summary>
    /// Copies a range between arrays classified <see cref="ArrayCopyKind.Unchanged"/>. The ranges
    /// may overlap.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern void CopyFlat(object source, int sourcePosition, object destination, int destinationPosition, int length);

    /// <summary>Copies a range between arrays classified <see cref="ArrayCopyKind.Widen"/>.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern void WidenFlat(object source, int sourcePosition, object destination, int destinationPosition, int length);
}
