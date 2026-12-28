using System;

public class Program
{
    private static bool ThrowsIndexOutOfRange(Func<int> f)
    {
        try { f(); return false; }
        catch (IndexOutOfRangeException) { return true; }
    }

    private static bool ThrowsOverflow(int first, int second)
    {
        try { return new int[first, second].Length < 0; }
        catch (OverflowException) { return true; }
    }

    public static int Main()
    {
        var a = new int[2, 3];
        if (a.Rank != 2 || a.Length != 6 || a.LongLength != 6) return 1;
        if (a.GetLength(0) != 2 || a.GetLength(1) != 3 || a.GetLongLength(1) != 3) return 2;
        if (a.GetLowerBound(0) != 0 || a.GetLowerBound(1) != 0) return 3;
        // `foreach` over a general array is lowered to `GetUpperBound` per dimension.
        if (a.GetUpperBound(0) != 1 || a.GetUpperBound(1) != 2) return 4;

        var b = new string[4, 1, 5];
        if (b.Rank != 3 || b.Length != 20) return 5;
        if (b.GetLength(0) != 4 || b.GetLength(1) != 1 || b.GetLength(2) != 5) return 6;

        // One dimension of length 0 empties the array and leaves the others alone.
        var empty = new int[2, 0];
        if (empty.Length != 0 || empty.GetLength(0) != 2 || empty.GetUpperBound(1) != -1) return 7;

        if (!ThrowsIndexOutOfRange(() => a.GetLength(2))) return 8;
        if (!ThrowsIndexOutOfRange(() => a.GetLength(-1))) return 9;
        if (!ThrowsIndexOutOfRange(() => a.GetLowerBound(2))) return 10;
        if (!ThrowsIndexOutOfRange(() => a.GetUpperBound(-1))) return 11;

        var vector = new int[7];
        if (vector.Rank != 1 || vector.LongLength != 7 || vector.GetLength(0) != 7) return 12;
        if (vector.GetLowerBound(0) != 0 || vector.GetUpperBound(0) != 6) return 13;
        if (!ThrowsIndexOutOfRange(() => vector.GetLength(1))) return 14;
        if (!ThrowsIndexOutOfRange(() => vector.GetUpperBound(1))) return 15;

        if (!ThrowsOverflow(2, -1) || !ThrowsOverflow(-1, 0)) return 16;
        return 42;
    }
}
