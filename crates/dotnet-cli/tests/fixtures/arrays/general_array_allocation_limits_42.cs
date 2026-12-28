using System;

public class Program
{
    private static string Thrown(Func<Array> allocate)
    {
        try { return allocate().Length.ToString(); }
        catch (Exception e) { return e.GetType().Name; }
    }

    public static int Main()
    {
        const string Negative = nameof(OverflowException);
        const string TooLarge = nameof(OutOfMemoryException);
        int minus = -1, large = 65536, max = int.MaxValue;

        if (Thrown(() => new int[2, minus]) != Negative) return 1;
        if (Thrown(() => new int[minus, 2]) != Negative) return 2;
        if (Thrown(() => new int[0, minus]) != Negative) return 3;

        if (Thrown(() => new int[large, large]) != TooLarge) return 4;
        if (Thrown(() => new byte[large, large, 0]) != TooLarge) return 5;
        if (Thrown(() => new byte[max, 0]) != TooLarge) return 6;
        if (Thrown(() => new byte[0, large, large]) != "0") return 7;

        // Which fault is reported when there are two.
        if (Thrown(() => new int[large, large, minus]) != TooLarge) return 8;
        if (Thrown(() => new int[max, minus]) != Negative) return 9;

        try { _ = new int[large, large]; return 10; }
        catch (OutOfMemoryException e)
        {
            if (e.Message != "Array dimensions exceeded supported range.") return 11;
        }

        var grid = new int[3, 2];
        grid[2, 1] = 42;
        return grid[2, 1];
    }
}
