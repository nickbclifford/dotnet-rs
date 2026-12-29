using System.Collections;
using System.Collections.Generic;
using System.Reflection;
using System.Runtime.CompilerServices;

namespace DotnetRs;

[Stub(InPlaceOf = "System.Array")]
public class Array : ICloneable, IList, IStructuralComparable, IStructuralEquatable
{
    private const string Need1DArray = "Array was not a one-dimensional array.";
    private const string Need2DArray = "Array was not a two-dimensional array.";
    private const string Need3DArray = "Array was not a three-dimensional array.";
    private const string NeedAtLeast1Rank = "Must provide at least one rank.";
    private const string RanksAndBounds = "Number of lengths and lowerBounds must match.";
    private const string NonZeroLowerBound = "The lower bound of target array must be zero.";
    private const string MustBeRuntimeType = "Type must be a type provided by the runtime.";
    private const string MustBeArrayType = "Must be an array type.";
    private const string OpenType = "Cannot create arrays of open type.";
    private const string SingleDimensionRequired = "Only single dimensional arrays are supported for the requested action.";
    private const string RankIndices = "Indices length does not match the array rank.";
    private const string HugeArrayNotSupported = "Arrays larger than 2GB are not supported.";
    private const string RankMultiDimNotSupported = "Only single dimension arrays are supported here.";
    private const string LowerBoundsMustMatch = "The arrays' lower bounds must be identical.";
    private const string NeedNonNegNum = "Non-negative number required.";
    private const string InvalidOffLen = "Offset and length were out of bounds for the array or count is greater than the number of elements from index to the end of the source collection.";
    private const string FixedSizeCollection = "Collection was of a fixed size.";
    private const string StartIndexMustBeLessOrEqual = "Index was out of range. Must be non-negative and less than or equal to the size of the collection.";
    private const string StartIndexMustBeLess = "Index was out of range. Must be non-negative and less than the size of the collection.";
    private const string CountOutOfRange = "Count must be positive and count must refer to a location within the string/array/collection.";

    private protected Array() { }

    public extern int Length { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public long LongLength => Length;

    internal nuint NativeLength => (nuint)Length;

    public static int MaxLength => 0X7FFFFFC7;

    public extern int Rank { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern int GetLength(int dimension);

    public long GetLongLength(int dimension) => GetLength(dimension);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern int GetLowerBound(int dimension);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern int GetUpperBound(int dimension);

    // Element access by index. The bodies follow CoreLib's, which check the rank, then the indices,
    // then the element type, but reach the elements through ArrayOps where CoreLib computes
    // addresses from the array's MethodTable.

    public object? GetValue(int index)
    {
        if (Rank != 1) throw new ArgumentException(Need1DArray);
        return ArrayOps.GetFlat(this, ArrayOps.FlatIndex(this, index));
    }

    public object? GetValue(int index1, int index2)
    {
        if (Rank != 2) throw new ArgumentException(Need2DArray);
        return ArrayOps.GetFlat(this, ArrayOps.FlatIndex(this, [index1, index2]));
    }

    public object? GetValue(int index1, int index2, int index3)
    {
        if (Rank != 3) throw new ArgumentException(Need3DArray);
        return ArrayOps.GetFlat(this, ArrayOps.FlatIndex(this, [index1, index2, index3]));
    }

    public object? GetValue(params int[] indices)
    {
        ArgumentNullException.ThrowIfNull(indices);
        if (Rank != indices.Length) throw new ArgumentException(RankIndices);
        return ArrayOps.GetFlat(this, ArrayOps.FlatIndex(this, indices));
    }

    public object? GetValue(long index) => GetValue(ToInt32(index, nameof(index)));

    public object? GetValue(long index1, long index2) =>
        GetValue(ToInt32(index1, nameof(index1)), ToInt32(index2, nameof(index2)));

    public object? GetValue(long index1, long index2, long index3) =>
        GetValue(
            ToInt32(index1, nameof(index1)),
            ToInt32(index2, nameof(index2)),
            ToInt32(index3, nameof(index3)));

    public object? GetValue(params long[] indices) => GetValue(ToInt32Indices(indices));

    public void SetValue(object? value, int index)
    {
        if (Rank != 1) throw new ArgumentException(Need1DArray);
        ArrayOps.SetFlat(this, ArrayOps.FlatIndex(this, index), value);
    }

    public void SetValue(object? value, int index1, int index2)
    {
        if (Rank != 2) throw new ArgumentException(Need2DArray);
        ArrayOps.SetFlat(this, ArrayOps.FlatIndex(this, [index1, index2]), value);
    }

    public void SetValue(object? value, int index1, int index2, int index3)
    {
        if (Rank != 3) throw new ArgumentException(Need3DArray);
        ArrayOps.SetFlat(this, ArrayOps.FlatIndex(this, [index1, index2, index3]), value);
    }

    public void SetValue(object? value, params int[] indices)
    {
        ArgumentNullException.ThrowIfNull(indices);
        if (Rank != indices.Length) throw new ArgumentException(RankIndices);
        ArrayOps.SetFlat(this, ArrayOps.FlatIndex(this, indices), value);
    }

    public void SetValue(object? value, long index) => SetValue(value, ToInt32(index, nameof(index)));

    public void SetValue(object? value, long index1, long index2) =>
        SetValue(value, ToInt32(index1, nameof(index1)), ToInt32(index2, nameof(index2)));

    public void SetValue(object? value, long index1, long index2, long index3) =>
        SetValue(
            value,
            ToInt32(index1, nameof(index1)),
            ToInt32(index2, nameof(index2)),
            ToInt32(index3, nameof(index3)));

    public void SetValue(object? value, params long[] indices) => SetValue(value, ToInt32Indices(indices));

    private static int ToInt32(long value, string parameter)
    {
        int narrowed = (int)value;
        if (value != narrowed) throw new ArgumentOutOfRangeException(parameter, HugeArrayNotSupported);
        return narrowed;
    }

    private int[] ToInt32Indices(long[] indices)
    {
        ArgumentNullException.ThrowIfNull(indices);
        if (Rank != indices.Length) throw new ArgumentException(RankIndices);
        int[] narrowed = new int[indices.Length];
        for (int i = 0; i < indices.Length; i++) narrowed[i] = ToInt32(indices[i], "index");
        return narrowed;
    }

    // Creation by type. The checks are in CoreLib's order: null, then the counts, then whether the
    // type is the runtime's, then the signs. ArrayOps.Create checks the element type after them.

    public static System.Array CreateInstance(Type elementType, int length)
    {
        ThrowIfNull(elementType, nameof(elementType));
        if (length < 0) ArgumentOutOfRangeException.ThrowIfNegative(length);
        return ArrayOps.Create(RequireElementType(elementType), [length], null);
    }

    public static System.Array CreateInstance(Type elementType, int length1, int length2)
    {
        ThrowIfNull(elementType, nameof(elementType));
        if (length1 < 0) ArgumentOutOfRangeException.ThrowIfNegative(length1);
        if (length2 < 0) ArgumentOutOfRangeException.ThrowIfNegative(length2);
        return ArrayOps.Create(RequireElementType(elementType), [length1, length2], null);
    }

    public static System.Array CreateInstance(Type elementType, int length1, int length2, int length3)
    {
        ThrowIfNull(elementType, nameof(elementType));
        if (length1 < 0) ArgumentOutOfRangeException.ThrowIfNegative(length1);
        if (length2 < 0) ArgumentOutOfRangeException.ThrowIfNegative(length2);
        if (length3 < 0) ArgumentOutOfRangeException.ThrowIfNegative(length3);
        return ArrayOps.Create(RequireElementType(elementType), [length1, length2, length3], null);
    }

    public static System.Array CreateInstance(Type elementType, params int[] lengths)
    {
        ThrowIfNull(elementType, nameof(elementType));
        ThrowIfNull(lengths, nameof(lengths));
        if (lengths.Length == 0) throw new ArgumentException(NeedAtLeast1Rank);
        RuntimeType element = RequireElementType(elementType);
        CheckLengths(lengths);
        return ArrayOps.Create(element, lengths, null);
    }

    public static System.Array CreateInstance(Type elementType, int[] lengths, int[] lowerBounds)
    {
        ThrowIfNull(elementType, nameof(elementType));
        ThrowIfNull(lengths, nameof(lengths));
        ThrowIfNull(lowerBounds, nameof(lowerBounds));
        if (lengths.Length != lowerBounds.Length) throw new ArgumentException(RanksAndBounds);
        if (lengths.Length == 0) throw new ArgumentException(NeedAtLeast1Rank);
        RuntimeType element = RequireElementType(elementType);
        CheckLengths(lengths);
        return ArrayOps.Create(element, lengths, lowerBounds);
    }

    public static System.Array CreateInstance(Type elementType, params long[] lengths)
    {
        ThrowIfNull(lengths, nameof(lengths));
        int[] narrowed = new int[lengths.Length];
        for (int i = 0; i < lengths.Length; i++) narrowed[i] = ToInt32(lengths[i], "len");
        return CreateInstance(elementType, narrowed);
    }

    // .NET 8 does not have CreateInstanceFromArrayType.

    public static System.Array CreateInstanceFromArrayType(Type arrayType, int length)
    {
        ThrowIfNull(arrayType, nameof(arrayType));
        if (length < 0) ArgumentOutOfRangeException.ThrowIfNegative(length);
        RuntimeType type = RequireArrayType(arrayType);
        if (type.GetArrayRank() != 1) throw new ArgumentException(SingleDimensionRequired, nameof(arrayType));
        return CreateFromArrayType(type, [length], null);
    }

    public static System.Array CreateInstanceFromArrayType(Type arrayType, params int[] lengths)
    {
        ThrowIfNull(arrayType, nameof(arrayType));
        ThrowIfNull(lengths, nameof(lengths));
        RuntimeType type = RequireArrayType(arrayType);
        if (type.GetArrayRank() != lengths.Length) throw new ArgumentException(RankIndices);
        CheckLengths(lengths);
        return CreateFromArrayType(type, lengths, null);
    }

    public static System.Array CreateInstanceFromArrayType(Type arrayType, int[] lengths, int[] lowerBounds)
    {
        ThrowIfNull(arrayType, nameof(arrayType));
        ThrowIfNull(lengths, nameof(lengths));
        ThrowIfNull(lowerBounds, nameof(lowerBounds));
        if (lengths.Length != lowerBounds.Length) throw new ArgumentException(RanksAndBounds);
        RuntimeType type = RequireArrayType(arrayType);
        if (type.GetArrayRank() != lengths.Length) throw new ArgumentException(RankIndices);
        if (lowerBounds[0] != 0 && type.IsSZArray) throw new ArgumentException(NonZeroLowerBound);
        CheckLengths(lengths);
        return CreateFromArrayType(type, lengths, lowerBounds);
    }

    // The rank and the lower bounds already fit `arrayType`, and one dimension from 0 is a vector
    // even for T[*], so its element type is all that is left to use.
    private static System.Array CreateFromArrayType(RuntimeType arrayType, int[] lengths, int[]? lowerBounds)
    {
        Type element = arrayType.GetElementType()!;
        // Create reports a T that is itself the element type in other words, and accepts T*.
        if (element.ContainsGenericParameters) throw new NotSupportedException(OpenType);
        return ArrayOps.Create(element, lengths, lowerBounds);
    }

    private static void ThrowIfNull(object? argument, string parameter)
    {
        if (argument is null) throw new ArgumentNullException(parameter);
    }

    private static RuntimeType RequireElementType(Type elementType) =>
        elementType.UnderlyingSystemType as RuntimeType
            ?? throw new ArgumentException(MustBeRuntimeType, nameof(elementType));

    private static RuntimeType RequireArrayType(Type arrayType)
    {
        if (arrayType is not RuntimeType type) throw new ArgumentException(MustBeRuntimeType, nameof(arrayType));
        if (!type.IsArray) throw new ArgumentException(MustBeArrayType, nameof(arrayType));
        return type;
    }

    private static void CheckLengths(int[] lengths)
    {
        for (int i = 0; i < lengths.Length; i++)
        {
            if (lengths[i] < 0) throw new ArgumentOutOfRangeException($"lengths[{i}]", NeedNonNegNum);
        }
    }

    public object Clone() => MemberwiseClone();

    /// <summary>
    /// Runs the parameterless constructor of the element type on every element, if it is a value
    /// type that has one.
    /// </summary>
    public void Initialize()
    {
        var element = GetType().GetElementType()!;
        if (!element.IsValueType) return;
        var constructor = element.GetConstructor(
            BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance, null, Type.EmptyTypes, null);
        if (constructor is null) return;
        for (var i = 0; i < Length; i++)
        {
            var value = ArrayOps.GetFlat(this, i);
            constructor.Invoke(value, BindingFlags.DoNotWrapExceptions, null, null, null);
            ArrayOps.SetFlat(this, i, value);
        }
    }

    // IList implementation
    public bool IsFixedSize => true;
    public bool IsReadOnly => false;
    public bool IsSynchronized => false;
    public object SyncRoot => this;
    int ICollection.Count => Length;

    object? IList.this[int index]
    {
        get => GetValue(index);
        set => SetValue(value, index);
    }

    int IList.Add(object? value) => throw new NotSupportedException(FixedSizeCollection);
    void IList.Clear() => Clear(this);
    bool IList.Contains(object? value) => IndexOf(this, value) >= GetLowerBound(0);
    int IList.IndexOf(object? value) => IndexOf(this, value);
    void IList.Insert(int index, object? value) => throw new NotSupportedException(FixedSizeCollection);
    void IList.Remove(object? value) => throw new NotSupportedException(FixedSizeCollection);
    void IList.RemoveAt(int index) => throw new NotSupportedException(FixedSizeCollection);

    public IEnumerator GetEnumerator() => new ArrayEnumerator(this);

    public void CopyTo(System.Array array, int index)
    {
        if (array != null && array.Rank != 1)
        {
            throw new ArgumentException(SingleDimensionRequired);
        }
        Copy(this, GetLowerBound(0), (Array)(object)array!, index, Length);
    }

    public void CopyTo(System.Array array, long index) => CopyTo(array, ToInt32(index, nameof(index)));

    // The structural members use GetValue(int) as CoreLib's do, so an array of rank 2 or more that
    // is not empty throws ArgumentException.

    int IStructuralComparable.CompareTo(object? other, IComparer comparer)
    {
        if (other == null) return 1;
        if (other is not Array array || Length != array.Length)
        {
            throw new ArgumentException("The object is not an array with the same number of elements as the array to compare it to.", nameof(other));
        }

        int order = 0;
        for (int i = 0; i < array.Length && order == 0; i++)
        {
            order = comparer.Compare(GetValue(i), array.GetValue(i));
        }
        return order;
    }

    bool IStructuralEquatable.Equals(object? other, IEqualityComparer comparer)
    {
        if (other == null) return false;
        if (ReferenceEquals(this, other)) return true;
        if (other is not Array array || array.Length != Length) return false;

        for (int i = 0; i < array.Length; i++)
        {
            if (!comparer.Equals(GetValue(i), array.GetValue(i))) return false;
        }
        return true;
    }

    int IStructuralEquatable.GetHashCode(IEqualityComparer comparer)
    {
        ArgumentNullException.ThrowIfNull(comparer);
        HashCode hash = default;
        for (int i = Length >= 8 ? Length - 8 : 0; i < Length; i++)
        {
            hash.Add(comparer.GetHashCode(GetValue(i)!));
        }
        return hash.ToHashCode();
    }

    // Static helper methods. An index parameter counts from the array's lower bound, and a search
    // that finds nothing returns the lower bound minus 1. The checks are in CoreLib's order.

    public static int IndexOf(Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf(array, value, array.GetLowerBound(0), array.Length);
    }

    public static int IndexOf(Array array, object? value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf(array, value, startIndex, array.Length - startIndex + array.GetLowerBound(0));
    }

    public static int IndexOf(Array array, object? value, int startIndex, int count)
    {
        ArgumentNullException.ThrowIfNull(array);
        if (array.Rank != 1) throw new RankException(RankMultiDimNotSupported);
        int lowerBound = array.GetLowerBound(0);
        if (startIndex < lowerBound || startIndex > array.Length + lowerBound)
        {
            throw new ArgumentOutOfRangeException(nameof(startIndex), StartIndexMustBeLessOrEqual);
        }
        if (count < 0 || count > array.Length - startIndex + lowerBound)
        {
            throw new ArgumentOutOfRangeException(nameof(count), CountOutOfRange);
        }

        int first = startIndex - lowerBound;
        for (int i = first; i < first + count; i++)
        {
            if (ElementEquals(ArrayOps.GetFlat(array, i), value)) return i + lowerBound;
        }
        return lowerBound - 1;
    }

    private static bool ElementEquals(object? element, object? value) =>
        value == null ? element == null : element != null && element.Equals(value);

    public static int LastIndexOf(Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf(array, value, array.Length - 1 + array.GetLowerBound(0), array.Length);
    }

    public static int LastIndexOf(Array array, object? value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf(array, value, startIndex, startIndex + 1 - array.GetLowerBound(0));
    }

    public static int LastIndexOf(Array array, object? value, int startIndex, int count)
    {
        ArgumentNullException.ThrowIfNull(array);
        int lowerBound = array.GetLowerBound(0);
        if (array.Length == 0) return lowerBound - 1;
        if (startIndex < lowerBound || startIndex >= array.Length + lowerBound)
        {
            throw new ArgumentOutOfRangeException(nameof(startIndex), StartIndexMustBeLess);
        }
        if (count < 0) throw new ArgumentOutOfRangeException(nameof(count), CountOutOfRange);
        if (count > startIndex - lowerBound + 1)
        {
            throw new ArgumentOutOfRangeException("endIndex", "endIndex cannot be greater than startIndex.");
        }
        if (array.Rank != 1) throw new RankException(RankMultiDimNotSupported);

        int last = startIndex - lowerBound;
        for (int i = last; i > last - count; i--)
        {
            if (ElementEquals(ArrayOps.GetFlat(array, i), value)) return i + lowerBound;
        }
        return lowerBound - 1;
    }

    public static int IndexOf<T>(T[] array, T value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf((Array)(object)array, value, 0, array.Length);
    }

    public static int IndexOf<T>(T[] array, T value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf((Array)(object)array, value, startIndex, array.Length - startIndex);
    }

    public static int IndexOf<T>(T[] array, T value, int startIndex, int count)
    {
        return IndexOf((Array)(object)array, value, startIndex, count);
    }

    public static int LastIndexOf<T>(T[] array, T value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf((Array)(object)array, value, array.Length - 1, array.Length);
    }

    public static int LastIndexOf<T>(T[] array, T value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf((Array)(object)array, value, startIndex, startIndex + 1);
    }

    public static int LastIndexOf<T>(T[] array, T value, int startIndex, int count)
    {
        return LastIndexOf((Array)(object)array, value, startIndex, count);
    }

    public static void Fill<T>(T[] array, T value)
    {
        if (array is null) throw new ArgumentNullException(nameof(array));
        Fill(array, value, 0, array.Length);
    }

    public static void Fill<T>(T[] array, T value, int startIndex, int count)
    {
        if (array is null) throw new ArgumentNullException(nameof(array));
        if (startIndex < 0 || startIndex > array.Length)
        {
            throw new ArgumentOutOfRangeException(nameof(startIndex));
        }
        if (count < 0 || count > array.Length - startIndex)
        {
            throw new ArgumentOutOfRangeException(nameof(count));
        }

        int endIndex = startIndex + count;
        for (int i = startIndex; i < endIndex; i++)
        {
            array[i] = value;
        }
    }

    public static void Copy(Array sourceArray, Array destinationArray, int length)
    {
        // Null arguments are reported by the checks both overloads share.
        CopyRange(
            sourceArray,
            sourceArray?.GetLowerBound(0) ?? 0,
            destinationArray,
            destinationArray?.GetLowerBound(0) ?? 0,
            length,
            constrained: false);
    }

    public static void Reverse<T>(T[] array)
    {
        ArgumentNullException.ThrowIfNull(array);

        int left = 0;
        int right = array.Length - 1;

        while (left < right)
        {
            T value = array[left];
            array[left] = array[right];
            array[right] = value;
            left++;
            right--;
        }
    }

    public static void Copy(Array sourceArray, int sourceIndex, Array destinationArray, int destinationIndex, int length) =>
        CopyRange(sourceArray, sourceIndex, destinationArray, destinationIndex, length, constrained: false);

    // Copy that never boxes, unboxes, widens or downcasts, so it cannot fail part of the way.
    public static void ConstrainedCopy(Array sourceArray, int sourceIndex, Array destinationArray, int destinationIndex, int length) =>
        CopyRange(sourceArray, sourceIndex, destinationArray, destinationIndex, length, constrained: true);

    private static void CopyRange(
        Array? sourceArray, int sourceIndex, Array? destinationArray, int destinationIndex, int length, bool constrained)
    {
        // The ThrowIf helpers format the message; each is called only once its check has failed,
        // because a call costs more than the comparison.
        if (sourceArray == null) throw new ArgumentNullException(nameof(sourceArray));
        if (destinationArray == null) throw new ArgumentNullException(nameof(destinationArray));
        if (sourceArray.Rank != destinationArray.Rank)
        {
            throw new RankException("The specified arrays must have the same number of dimensions.");
        }
        if (length < 0) ArgumentOutOfRangeException.ThrowIfNegative(length);

        int lowerBound = sourceArray.GetLowerBound(0);
        if (sourceIndex < lowerBound) ArgumentOutOfRangeException.ThrowIfLessThan(sourceIndex, lowerBound);
        sourceIndex -= lowerBound;
        if (sourceIndex < 0 || (uint)(sourceIndex + length) > (uint)sourceArray.Length)
        {
            throw new ArgumentException(
                "Source array was not long enough. Check the source index, length, and the array's lower bounds.",
                nameof(sourceArray));
        }

        lowerBound = destinationArray.GetLowerBound(0);
        if (destinationIndex < lowerBound) ArgumentOutOfRangeException.ThrowIfLessThan(destinationIndex, lowerBound);
        destinationIndex -= lowerBound;
        if (destinationIndex < 0 || (uint)(destinationIndex + length) > (uint)destinationArray.Length)
        {
            throw new ArgumentException(
                "Destination array was not long enough. Check the destination index, length, and the array's lower bounds.",
                nameof(destinationArray));
        }

        ArrayCopyKind kind = (ArrayCopyKind)ArrayOps.ClassifyCopy(sourceArray, destinationArray);
        if (constrained && kind != ArrayCopyKind.Unchanged)
        {
            throw new ArrayTypeMismatchException(
                "Array.ConstrainedCopy will only work on array types that are provably compatible, without any form of boxing, unboxing, widening, or casting of each array element.  Change the array types (i.e., copy a Derived[] to a Base[]), or use a mitigation strategy in the CER for Array.Copy's less powerful reliability contract, such as cloning the array or throwing away the potentially corrupt destination array.");
        }

        switch (kind)
        {
            case ArrayCopyKind.Unchanged:
                ArrayOps.CopyFlat(sourceArray, sourceIndex, destinationArray, destinationIndex, length);
                break;
            case ArrayCopyKind.Widen:
                ArrayOps.WidenFlat(sourceArray, sourceIndex, destinationArray, destinationIndex, length);
                break;
            case ArrayCopyKind.Box:
            case ArrayCopyKind.Cast:
                for (int i = 0; i < length; i++)
                {
                    ArrayOps.SetFlat(destinationArray, destinationIndex + i, ArrayOps.GetFlat(sourceArray, sourceIndex + i));
                }
                break;
            case ArrayCopyKind.Unbox:
                CopyUnboxed(sourceArray, sourceIndex, destinationArray, destinationIndex, length);
                break;
            default:
                throw new ArrayTypeMismatchException(
                    "Source array type cannot be assigned to destination array type.");
        }
    }

    // SetFlat widens a boxed primitive and zeroes a value type for null. A copy does neither: the
    // box must hold exactly the element type, and only a Nullable<T> takes null.
    private static void CopyUnboxed(Array source, int sourceIndex, Array destination, int destinationIndex, int length)
    {
        Type element = destination.GetType().GetElementType()!;
        Type? underlying = Nullable.GetUnderlyingType(element);
        for (int i = 0; i < length; i++)
        {
            object? value = ArrayOps.GetFlat(source, sourceIndex + i);
            if (value == null ? underlying == null : value.GetType() != (underlying ?? element))
            {
                throw new InvalidCastException("At least one element in the source array could not be cast down to the destination array type.");
            }
            ArrayOps.SetFlat(destination, destinationIndex + i, value);
        }
    }

    // The non-generic Sort, BinarySearch and Reverse members are declared here because CoreLib's
    // bodies read the array's MethodTable. Generic members such as
    // Sort<T>, BinarySearch<T> and Find<T> are not declared: a call to them resolves to
    // CoreLib's IL, which works on a T[] directly.

    public static void Sort(System.Array array)
    {
        ArgumentNullException.ThrowIfNull(array);
        Sort(array, null, array.GetLowerBound(0), array.Length, null);
    }

    public static void Sort(System.Array keys, System.Array? items) => Sort(keys, items, null);

    public static void Sort(System.Array array, int index, int length) => Sort(array, null, index, length, null);

    public static void Sort(System.Array keys, System.Array? items, int index, int length) =>
        Sort(keys, items, index, length, null);

    public static void Sort(System.Array array, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(array);
        Sort(array, null, array.GetLowerBound(0), array.Length, comparer);
    }

    public static void Sort(System.Array keys, System.Array? items, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(keys);
        Sort(keys, items, keys.GetLowerBound(0), keys.Length, comparer);
    }

    public static void Sort(System.Array array, int index, int length, IComparer? comparer) =>
        Sort(array, null, index, length, comparer);

    public static void Sort(System.Array keys, System.Array? items, int index, int length, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(keys);
        if (keys.Rank != 1 || (items != null && items.Rank != 1)) throw new RankException(RankMultiDimNotSupported);
        int lowerBound = keys.GetLowerBound(0);
        if (items != null && lowerBound != items.GetLowerBound(0)) throw new ArgumentException(LowerBoundsMustMatch);
        CheckRange(keys, index, length);
        int first = index - lowerBound;
        if (items != null && first > items.Length - length) throw new ArgumentException(InvalidOffLen);
        if (length < 2) return;

        // Sort boxed copies with CoreLib's generic sort, then write them back.
        IComparer nonGeneric = comparer ?? Comparer.Default;
        IComparer<object?> generic = Comparer<object?>.Create((x, y) => nonGeneric.Compare(x, y));
        object?[] sortedKeys = new object?[length];
        for (int i = 0; i < length; i++) sortedKeys[i] = ArrayOps.GetFlat(keys, first + i);

        if (items == null)
        {
            System.Array.Sort(sortedKeys, 0, length, generic);
        }
        else
        {
            object?[] sortedItems = new object?[length];
            for (int i = 0; i < length; i++) sortedItems[i] = ArrayOps.GetFlat(items, first + i);
            System.Array.Sort(sortedKeys, sortedItems, 0, length, generic);
            for (int i = 0; i < length; i++) ArrayOps.SetFlat(items, first + i, sortedItems[i]);
        }
        for (int i = 0; i < length; i++) ArrayOps.SetFlat(keys, first + i, sortedKeys[i]);
    }

    // The range checks Sort, BinarySearch and Reverse share. `index` counts from the lower bound.
    private static void CheckRange(System.Array array, int index, int length)
    {
        int lowerBound = array.GetLowerBound(0);
        if (index < lowerBound) throw new ArgumentOutOfRangeException(nameof(index), NeedNonNegNum);
        if (length < 0) throw new ArgumentOutOfRangeException(nameof(length), NeedNonNegNum);
        if (array.Length - (index - lowerBound) < length) throw new ArgumentException(InvalidOffLen);
    }

    public static int BinarySearch(System.Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return BinarySearch(array, array.GetLowerBound(0), array.Length, value, null);
    }

    public static int BinarySearch(System.Array array, int index, int length, object? value) =>
        BinarySearch(array, index, length, value, null);

    public static int BinarySearch(System.Array array, object? value, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(array);
        return BinarySearch(array, array.GetLowerBound(0), array.Length, value, comparer);
    }

    public static int BinarySearch(System.Array array, int index, int length, object? value, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(array);
        CheckRange(array, index, length);
        if (array.Rank != 1) throw new RankException(RankMultiDimNotSupported);

        comparer ??= Comparer.Default;
        int lowerBound = array.GetLowerBound(0);
        int lo = index;
        int hi = index + length - 1;
        while (lo <= hi)
        {
            int i = lo + ((hi - lo) >> 1);
            int order;
            try
            {
                order = comparer.Compare(ArrayOps.GetFlat(array, i - lowerBound), value);
            }
            catch (Exception e)
            {
                throw new InvalidOperationException("Failed to compare two elements in the array.", e);
            }

            if (order == 0) return i;
            if (order < 0) lo = i + 1;
            else hi = i - 1;
        }
        return ~lo;
    }

    public static void Reverse(System.Array array)
    {
        ArgumentNullException.ThrowIfNull(array);
        Reverse(array, array.GetLowerBound(0), array.Length);
    }

    public static void Reverse(System.Array array, int index, int length)
    {
        ArgumentNullException.ThrowIfNull(array);
        CheckRange(array, index, length);
        if (array.Rank != 1) throw new RankException(RankMultiDimNotSupported);

        int left = index - array.GetLowerBound(0);
        int right = left + length - 1;
        while (left < right)
        {
            object? value = ArrayOps.GetFlat(array, left);
            ArrayOps.SetFlat(array, left, ArrayOps.GetFlat(array, right));
            ArrayOps.SetFlat(array, right, value);
            left++;
            right--;
        }
    }

    public static void Clear(Array array)
    {
        if (array == null) throw new ArgumentNullException(nameof(array));
        ArrayOps.ClearFlat(array, 0, array.Length);
    }

    public static void Clear(Array array, int index, int length)
    {
        if (array == null) throw new ArgumentNullException(nameof(array));
        int lowerBound = array.GetLowerBound(0);
        int first = index - lowerBound;
        if (index < lowerBound || first < 0 || length < 0 || (uint)(first + length) > (uint)array.Length)
        {
            throw new IndexOutOfRangeException();
        }
        ArrayOps.ClearFlat(array, first, length);
    }

    public static T[] Empty<T>() => new T[0];

    public static void Resize<T>(ref T[]? array, int newSize)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(newSize);

        if (array == null)
        {
            array = new T[newSize];
            return;
        }

        if (array.Length == newSize)
        {
            return;
        }

        T[] newArray = new T[newSize];
        int copyLength = Math.Min(array.Length, newSize);
        Copy((Array) (object) array, 0, (Array) (object) newArray, 0, copyLength);
        array = newArray;
    }

    // Enumerates every element in storage order, whatever the rank.
    private sealed class ArrayEnumerator(Array array) : IEnumerator, ICloneable
    {
        private readonly int _length = array.Length;
        private int _index = -1;

        public object? Current
        {
            get
            {
                if ((uint)_index >= (uint)_length) ThrowNoCurrent(_index);
                return ArrayOps.GetFlat(array, _index);
            }
        }

        public bool MoveNext()
        {
            int next = _index + 1;
            if (next >= _length)
            {
                _index = _length;
                return false;
            }
            _index = next;
            return true;
        }

        public void Reset() => _index = -1;

        public object Clone() => MemberwiseClone();
    }

    internal static void ThrowNoCurrent(int index) =>
        throw new InvalidOperationException(
            index < 0 ? "Enumeration has not started. Call MoveNext." : "Enumeration already finished.");
}

internal sealed class SZArrayHelper<T> : IEnumerable<T>, ICollection<T>, IList<T>, IReadOnlyCollection<T>, IReadOnlyList<T>
{
    private static Array AsArray(object self) => (Array)self;

    public int Count => AsArray(this).Length;
    public bool IsReadOnly => true;

    public T this[int index]
    {
        get
        {
            CheckIndex(index);
            return (T)ArrayOps.GetFlat(this, index)!;
        }
        set
        {
            CheckIndex(index);
            ((T[])(object)this)[index] = value;
        }
    }

    private void CheckIndex(int index)
    {
        if ((uint)index >= (uint)AsArray(this).Length)
        {
            throw new ArgumentOutOfRangeException(nameof(index), "Index was out of range. Must be non-negative and less than the size of the collection.");
        }
    }

    public void Add(T item) => throw new NotSupportedException();
    public void Clear() => throw new NotSupportedException();
    public bool Remove(T item) => throw new NotSupportedException();
    public void Insert(int index, T item) => throw new NotSupportedException();
    public void RemoveAt(int index) => throw new NotSupportedException();

    public bool Contains(T item) => Array.IndexOf(AsArray(this), item) >= 0;

    public int IndexOf(T item) => Array.IndexOf(AsArray(this), item);

    public void CopyTo(T[] array, int arrayIndex)
    {
        var source = AsArray(this);
        Array.Copy(source, 0, (Array)(object)array, arrayIndex, source.Length);
    }

    public IEnumerator<T> GetEnumerator() => new SZGenericArrayEnumerator<T>(AsArray(this));

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();

    private sealed class SZGenericArrayEnumerator<TElement>(Array array) : IEnumerator<TElement>
    {
        private readonly int _length = array.Length;
        private int _index = -1;

        object? IEnumerator.Current { get { return Current; } }
        public TElement Current
        {
            get
            {
                if ((uint)_index >= (uint)_length) Array.ThrowNoCurrent(_index);
                return (TElement)ArrayOps.GetFlat(array, _index)!;
            }
        }

        public bool MoveNext()
        {
            int next = _index + 1;
            if (next >= _length)
            {
                _index = _length;
                return false;
            }
            _index = next;
            return true;
        }

        public void Reset() => _index = -1;
        public void Dispose() { }
    }
}
