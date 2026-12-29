using System;
using System.Collections;
using System.Linq;

// IStructuralEquatable and IStructuralComparable on arrays.
public static class Program
{
    private static int failures;

    // `expected` is the result as text, or the exception's type and, after a colon, its ParamName.
    private static void Check(string name, string expected, Func<object?> run)
    {
        string actual;
        try { actual = Show(run()); }
        catch (ArgumentException e) when (e.ParamName != null) { actual = e.GetType().Name + ":" + e.ParamName; }
        catch (Exception e) { actual = e.GetType().Name; }
        if (actual == expected) return;
        Console.WriteLine(name + ": " + actual + ", expected " + expected);
        failures++;
    }

    private static string Show(object? value) => value switch
    {
        null => "null",
        Array array => string.Join(",", array.Cast<object?>().Select(Show)),
        _ => value.ToString()!,
    };

    public static int Main()
    {
        IEqualityComparer equality = StructuralComparisons.StructuralEqualityComparer;
        IComparer order = StructuralComparisons.StructuralComparer;
        int[] pair = { 1, 2 };
        var grid = new[,] { { 1, 2 }, { 3, 4 } };

        Check("equal", "True", () => equality.Equals(pair, new[] { 1, 2 }));
        Check("different", "False", () => equality.Equals(pair, new[] { 1, 3 }));
        Check("other length", "False", () => equality.Equals(pair, new[] { 1 }));
        Check("other element type", "False", () => equality.Equals(pair, new[] { 1L, 2L }));
        Check("not an array", "False", () => equality.Equals(pair, "12"));
        Check("null", "False", () => equality.Equals(pair, null));
        Check("nested", "True", () => equality.Equals(new[] { new[] { "a" }, null }, new[] { new[] { "a" }, null }));
        Check("nested different", "False", () => equality.Equals(new[] { new[] { "a" } }, new[] { new[] { "b" } }));

        Check("less", "-1", () => order.Compare(pair, new[] { 1, 3 }));
        Check("greater", "1", () => order.Compare(new[] { new[] { 2 } }, new[] { new[] { 1 } }));
        Check("same", "0", () => order.Compare(pair, new[] { 1, 2 }));
        Check("to null", "1", () => order.Compare(pair, null));
        Check("to other length", "ArgumentException:other", () => order.Compare(pair, new[] { 1 }));
        Check("to no array", "ArgumentException:other", () => ((IStructuralComparable)pair).CompareTo("12", order));

        // Elements are read with one index, so only an array compared with itself, or one without
        // elements, gets an answer for rank 2.
        Check("grid with itself", "True", () => equality.Equals(grid, grid));
        Check("grid", "ArgumentException", () => equality.Equals(grid, grid.Clone()));
        Check("empty grids", "True", () => equality.Equals(new int[0, 1], new int[0, 1]));
        Check("compare grids", "ArgumentException", () => order.Compare(grid, grid.Clone()));
        return failures == 0 ? 42 : 1;
    }
}
