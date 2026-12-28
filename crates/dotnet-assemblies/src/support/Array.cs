using System.Collections;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

[Stub(InPlaceOf = "System.Array")]
public class Array : ICloneable, IList, IStructuralComparable, IStructuralEquatable
{
    // Sentinel for array constructors used by runtime
    [UsedImplicitly] internal void CtorArraySentinel() { }

    public extern int Length { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public long LongLength => GetLongLength(0);

    public nuint NativeLength => (nuint)Length;

    public static int MaxLength => 0X7FFFFFC7;

    public extern int Rank { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public virtual int GetLength(int dimension)
    {
        if (dimension != 0) throw new IndexOutOfRangeException();
        return Length;
    }

    public long GetLongLength(int dimension) => GetLength(dimension);

    public virtual int GetRank() => Rank;

    public virtual int GetLowerBound(int dimension)
    {
        if (dimension != 0) throw new IndexOutOfRangeException();
        return 0;
    }

    public virtual int GetUpperBound(int dimension)
    {
        if (dimension != 0) throw new IndexOutOfRangeException();
        return Length - 1;
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern object? GetValue(int index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern object? GetValue(long index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public virtual extern object? GetValue(params int[] indices);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern void SetValue(object? value, int index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern void SetValue(object? value, long index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public virtual extern void SetValue(object? value, params int[] indices);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern System.Array CreateInstance(Type elementType, int length);

    public object Clone() => MemberwiseClone();

    // IList implementation
    public bool IsFixedSize => true;
    public bool IsReadOnly => false;
    public bool IsSynchronized => false;
    public object SyncRoot => this;
    public int Count => Length;

    object? IList.this[int index]
    {
        get => GetValue(index);
        set => SetValue(value, index);
    }

    int IList.Add(object? value) => throw new NotSupportedException();
    void IList.Clear() => throw new NotSupportedException();
    bool IList.Contains(object? value) => IndexOf(this, value) >= 0;
    int IList.IndexOf(object? value) => IndexOf(this, value);
    void IList.Insert(int index, object? value) => throw new NotSupportedException();
    void IList.Remove(object? value) => throw new NotSupportedException();
    void IList.RemoveAt(int index) => throw new NotSupportedException();

    public IEnumerator GetEnumerator() => new ArrayEnumerator(this);

    public void CopyTo(System.Array array, int index)
    {
        ArgumentNullException.ThrowIfNull(array);
        if (Rank != 1) throw new RankException();
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        if (index + Length > array.Length) throw new ArgumentException();

        for (int i = 0; i < Length; i++)
        {
            array.SetValue(GetValue(i), index + i);
        }
    }

    // IStructuralComparable / IStructuralEquatable stubs
    int IStructuralComparable.CompareTo(object? other, IComparer comparer) => throw new NotImplementedException();
    bool IStructuralEquatable.Equals(object? other, IEqualityComparer comparer) => throw new NotImplementedException();
    int IStructuralEquatable.GetHashCode(IEqualityComparer comparer) => throw new NotImplementedException();

    // Static helper methods
    public static int IndexOf(Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf(array, value, 0, array.Length);
    }

    public static int IndexOf(Array array, object? value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return IndexOf(array, value, startIndex, array.Length - startIndex);
    }

    public static int IndexOf(Array array, object? value, int startIndex, int count)
    {
        ArgumentNullException.ThrowIfNull(array);
        if (startIndex < 0 || startIndex > array.Length) throw new ArgumentOutOfRangeException(nameof(startIndex));
        if (count < 0 || startIndex + count > array.Length) throw new ArgumentOutOfRangeException(nameof(count));

        for (int i = startIndex; i < startIndex + count; i++)
        {
            var item = array.GetValue(i);
            if (item == null && value == null) return i;
            if (item != null && item.Equals(value)) return i;
        }
        return -1;
    }

    public static int LastIndexOf(Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf(array, value, array.Length - 1, array.Length);
    }

    public static int LastIndexOf(Array array, object? value, int startIndex)
    {
        ArgumentNullException.ThrowIfNull(array);
        return LastIndexOf(array, value, startIndex, startIndex + 1);
    }

    public static int LastIndexOf(Array array, object? value, int startIndex, int count)
    {
        ArgumentNullException.ThrowIfNull(array);
        if (array.Length == 0) return -1;
        if (startIndex < 0 || startIndex >= array.Length) throw new ArgumentOutOfRangeException(nameof(startIndex));
        if (count < 0 || startIndex - count + 1 < 0) throw new ArgumentOutOfRangeException(nameof(count));

        for (int i = startIndex; i > startIndex - count; i--)
        {
            var item = array.GetValue(i);
            if (item == null && value == null) return i;
            if (item != null && item.Equals(value)) return i;
        }
        return -1;
    }

    public static int IndexOf<T>(T[] array, T value)
    {
        return IndexOf((Array)(object)array, value, 0, array.Length);
    }

    public static int IndexOf<T>(T[] array, T value, int startIndex)
    {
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
        Copy(sourceArray, 0, destinationArray, 0, length);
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

    public static void Copy(Array sourceArray, int sourceIndex, Array destinationArray, int destinationIndex, int length)
    {
        ArgumentNullException.ThrowIfNull(sourceArray);
        ArgumentNullException.ThrowIfNull(destinationArray);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        ArgumentOutOfRangeException.ThrowIfNegative(sourceIndex);
        ArgumentOutOfRangeException.ThrowIfNegative(destinationIndex);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(sourceIndex + length, sourceArray.Length);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(destinationIndex + length, destinationArray.Length);

        if (ArrayOps.TryBlit(sourceArray, sourceIndex, destinationArray, destinationIndex, length))
        {
            return;
        }

        // An overlapping copy within one array must not read elements it has already written.
        if (ReferenceEquals(sourceArray, destinationArray) && sourceIndex < destinationIndex)
        {
            for (int i = length - 1; i >= 0; i--)
            {
                destinationArray.SetValue(sourceArray.GetValue(sourceIndex + i), destinationIndex + i);
            }
            return;
        }

        for (int i = 0; i < length; i++)
        {
            destinationArray.SetValue(sourceArray.GetValue(sourceIndex + i), destinationIndex + i);
        }
    }

    // The non-generic Sort, BinarySearch and Reverse members and ConstrainedCopy are declared
    // here because CoreLib's bodies read the array's MethodTable. Generic members such as
    // Sort<T>, BinarySearch<T> and Find<T> are not declared: a call to them resolves to
    // CoreLib's IL, which works on a T[] directly.

    public static void Sort(System.Array array) => Sort(array, null, null);

    public static void Sort(System.Array keys, System.Array? items) => Sort(keys, items, null);

    public static void Sort(System.Array array, int index, int length) => Sort(array, null, index, length, null);

    public static void Sort(System.Array keys, System.Array? items, int index, int length) =>
        Sort(keys, items, index, length, null);

    public static void Sort(System.Array array, IComparer? comparer) => Sort(array, null, comparer);

    public static void Sort(System.Array keys, System.Array? items, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(keys);
        Sort(keys, items, 0, keys.Length, comparer);
    }

    public static void Sort(System.Array array, int index, int length, IComparer? comparer) =>
        Sort(array, null, index, length, comparer);

    public static void Sort(System.Array keys, System.Array? items, int index, int length, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(keys);
        if (keys.Rank != 1 || (items != null && items.Rank != 1)) throw new RankException();
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        if (keys.Length - index < length || (items != null && index > items.Length - length))
        {
            throw new ArgumentException();
        }
        if (length < 2) return;

        // Sort boxed copies with CoreLib's generic sort, then write them back.
        IComparer nonGeneric = comparer ?? Comparer.Default;
        IComparer<object?> generic = Comparer<object?>.Create((x, y) => nonGeneric.Compare(x, y));
        object?[] sortedKeys = new object?[length];
        for (int i = 0; i < length; i++) sortedKeys[i] = keys.GetValue(index + i);

        if (items == null)
        {
            System.Array.Sort(sortedKeys, 0, length, generic);
        }
        else
        {
            object?[] sortedItems = new object?[length];
            for (int i = 0; i < length; i++) sortedItems[i] = items.GetValue(index + i);
            System.Array.Sort(sortedKeys, sortedItems, 0, length, generic);
            for (int i = 0; i < length; i++) items.SetValue(sortedItems[i], index + i);
        }
        for (int i = 0; i < length; i++) keys.SetValue(sortedKeys[i], index + i);
    }

    public static int BinarySearch(System.Array array, object? value)
    {
        ArgumentNullException.ThrowIfNull(array);
        return BinarySearch(array, 0, array.Length, value, null);
    }

    public static int BinarySearch(System.Array array, int index, int length, object? value) =>
        BinarySearch(array, index, length, value, null);

    public static int BinarySearch(System.Array array, object? value, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(array);
        return BinarySearch(array, 0, array.Length, value, comparer);
    }

    public static int BinarySearch(System.Array array, int index, int length, object? value, IComparer? comparer)
    {
        ArgumentNullException.ThrowIfNull(array);
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        if (array.Length - index < length) throw new ArgumentException();
        if (array.Rank != 1) throw new RankException();

        comparer ??= Comparer.Default;
        int lo = index;
        int hi = index + length - 1;
        while (lo <= hi)
        {
            int i = lo + ((hi - lo) >> 1);
            int order;
            try
            {
                order = comparer.Compare(array.GetValue(i), value);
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
        Reverse(array, 0, array.Length);
    }

    public static void Reverse(System.Array array, int index, int length)
    {
        ArgumentNullException.ThrowIfNull(array);
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        if (array.Length - index < length) throw new ArgumentException();
        if (array.Rank != 1) throw new RankException();

        int left = index;
        int right = index + length - 1;
        while (left < right)
        {
            object? value = array.GetValue(left);
            array.SetValue(array.GetValue(right), left);
            array.SetValue(value, right);
            left++;
            right--;
        }
    }

    // Copy that never boxes, unboxes, widens or downcasts: the element types must be the same,
    // or the destination's a base class or interface of the source's.
    public static void ConstrainedCopy(Array sourceArray, int sourceIndex, Array destinationArray, int destinationIndex, int length)
    {
        ArgumentNullException.ThrowIfNull(sourceArray);
        ArgumentNullException.ThrowIfNull(destinationArray);
        Type source = sourceArray.GetType().GetElementType()!;
        Type destination = destinationArray.GetType().GetElementType()!;
        if (source != destination
            && (source.IsValueType || destination.IsValueType || !destination.IsAssignableFrom(source)))
        {
            throw new ArrayTypeMismatchException();
        }
        Copy(sourceArray, sourceIndex, destinationArray, destinationIndex, length);
    }

    public static void Clear(Array array)
    {
        ArgumentNullException.ThrowIfNull(array);
        Clear(array, 0, array.Length);
    }

    public static void Clear(Array array, int index, int length)
    {
        ArgumentNullException.ThrowIfNull(array);
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        ArgumentOutOfRangeException.ThrowIfNegative(length);
        if (index + length > array.Length) throw new ArgumentException();

        for (int i = index; i < index + length; i++)
        {
            array.SetValue(null, i);
        }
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

    private class ArrayEnumerator(Array array) : IEnumerator
    {
        private int _index = -1;

        public object? Current => array.GetValue(_index);

        public bool MoveNext()
        {
            if (_index < array.Length - 1)
            {
                _index++;
                return true;
            }
            return false;
        }

        public void Reset() => _index = -1;
    }

}

internal sealed class SZArrayHelper<T> : IEnumerable<T>, ICollection<T>, IList<T>, IReadOnlyCollection<T>, IReadOnlyList<T>
{
    private static Array AsArray(object self) => (Array)self;

    public int Count => AsArray(this).Length;
    public bool IsReadOnly => true;

    public T this[int index]
    {
        get => (T)AsArray(this).GetValue(index)!;
        set => throw new NotSupportedException();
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
        ArgumentNullException.ThrowIfNull(array);
        ArgumentOutOfRangeException.ThrowIfNegative(arrayIndex);

        var source = AsArray(this);
        if (arrayIndex + source.Length > array.Length) throw new ArgumentException();

        for (int i = 0; i < source.Length; i++)
        {
            array[arrayIndex + i] = (T)source.GetValue(i)!;
        }
    }

    public IEnumerator<T> GetEnumerator() => new SZGenericArrayEnumerator<T>(AsArray(this));

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();

    private sealed class SZGenericArrayEnumerator<TElement>(Array array) : IEnumerator<TElement>
    {
        private int _index = -1;

        object? IEnumerator.Current { get { return Current; } }
        public TElement Current { get { return (TElement)array.GetValue(_index)!; } }

        public bool MoveNext()
        {
            if (_index < array.Length - 1)
            {
                _index++;
                return true;
            }
            return false;
        }

        public void Reset() => _index = -1;
        public void Dispose() { }
    }
}
