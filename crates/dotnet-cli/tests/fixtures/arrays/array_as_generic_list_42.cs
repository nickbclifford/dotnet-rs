using System;
using System.Collections.Generic;

// The IList<T> and IReadOnlyList<T> indexers of a vector.
public static class Program
{
    private static int failures;

    // `expected` is the result as text, or the exception's type.
    private static void Check(string name, string expected, Func<object?> run)
    {
        string actual;
        try { actual = run()?.ToString() ?? "null"; }
        catch (Exception e) { actual = e.GetType().Name; }
        if (actual == expected) return;
        Console.WriteLine(name + ": " + actual + ", expected " + expected);
        failures++;
    }

    private static object? Store<T>(IList<T> list, int index, T value)
    {
        list[index] = value;
        return list[index];
    }

    public static int Main()
    {
        const string Range = nameof(ArgumentOutOfRangeException);
        int[] numbers = { 5, 3, 9 };
        Check("get", "9", () => ((IList<int>)numbers)[2]);
        Check("get past the end", Range, () => ((IList<int>)numbers)[3]);
        Check("get negative", Range, () => ((IReadOnlyList<int>)numbers)[-1]);
        Check("set", "7", () => Store(numbers, 1, 7));
        Check("stored in the array", "7", () => numbers[1]);
        Check("set past the end", Range, () => Store(numbers, 3, 7));
        Check("set reference", "b", () => Store(new[] { "a" }, 0, "b"));
        Check("set through a base type", nameof(ArrayTypeMismatchException), () => Store<object>(new string[1], 0, 1));
        Check("insert", nameof(NotSupportedException), () => { ((IList<int>)numbers).Insert(0, 1); return null; });
        return failures == 0 ? 42 : 1;
    }
}
