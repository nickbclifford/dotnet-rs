using System;
using System.Collections;
using System.Linq;

// Members of System.Array that take only one dimension, and those that take any array.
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

    private static object? Done(Action action)
    {
        action();
        return "done";
    }

    public static int Main()
    {
        const string Rank = nameof(RankException);
        const string Range = nameof(IndexOutOfRangeException);
        var grid = new[,] { { 1, 2, 3 }, { 4, 5, 6 } };
        Array vector = new[] { 5, 3, 9, 3 };
        Array words = new string?[] { "a", null, "b", null };

        Check("IndexOf", Rank, () => Array.IndexOf(grid, 1));
        Check("IndexOf, rank before range", Rank, () => Array.IndexOf(grid, 1, 90, -1));
        Check("LastIndexOf", Rank, () => Array.LastIndexOf(grid, 1));
        Check("LastIndexOf, range before rank", "ArgumentOutOfRangeException:startIndex", () => Array.LastIndexOf(grid, 1, 90));
        Check("LastIndexOf, empty grid", "-1", () => Array.LastIndexOf(new int[0, 2], 1));
        Check("Sort", Rank, () => Done(() => Array.Sort(grid)));
        Check("Sort items", Rank, () => Done(() => Array.Sort(vector, grid)));
        Check("Reverse", Rank, () => Done(() => Array.Reverse(grid)));
        Check("Reverse, range before rank", "ArgumentException", () => Done(() => Array.Reverse(grid, 0, 60)));
        Check("BinarySearch", Rank, () => Array.BinarySearch(grid, 1));

        Check("IndexOf in vector", "1", () => Array.IndexOf(vector, 3));
        Check("LastIndexOf in vector", "3", () => Array.LastIndexOf(vector, 3));
        Check("IndexOf another type", "-1", () => Array.IndexOf(vector, 3L));
        Check("IndexOf null", "1", () => Array.IndexOf(words, null));
        Check("LastIndexOf null", "3", () => Array.LastIndexOf(words, null));
        Check("IndexOf null array", "ArgumentNullException:array", () => Array.IndexOf(null!, 3));
        Check("IndexOf start", "ArgumentOutOfRangeException:startIndex", () => Array.IndexOf(vector, 3, 5));
        Check("IndexOf count", "ArgumentOutOfRangeException:count", () => Array.IndexOf(vector, 3, 1, 4));
        Check("LastIndexOf count", "ArgumentOutOfRangeException:endIndex", () => Array.LastIndexOf(vector, 3, 1, 3));

        Check("Clear range", "1,0,0,0,5,6", () =>
        {
            var copy = (Array)grid.Clone();
            Array.Clear(copy, 1, 3);
            return copy;
        });
        Check("Clear, negative index", Range, () => Done(() => Array.Clear(grid, -1, 1)));
        Check("Clear, too long", Range, () => Done(() => Array.Clear(grid, 1, 6)));
        Check("Clear, negative length", Range, () => Done(() => Array.Clear(grid, 1, -1)));
        Check("Clear null", "ArgumentNullException:array", () => Done(() => Array.Clear(null!)));

        IList list = grid;
        Check("IList get", "ArgumentException", () => list[1]);
        Check("IList Contains", Rank, () => list.Contains(1));
        Check("IList Add", "NotSupportedException", () => list.Add(1));
        Check("IList Clear", "0,0,0,0,0,0", () =>
        {
            var copy = (Array)grid.Clone();
            ((IList)copy).Clear();
            return copy;
        });

        IEnumerator elements = grid.GetEnumerator();
        Check("Current before the first", "InvalidOperationException", () => elements.Current);
        int digits = 0;
        while (elements.MoveNext()) digits = digits * 10 + (int)elements.Current!;
        Check("enumerated", "123456", () => digits);
        Check("Current after the last", "InvalidOperationException", () => elements.Current);
        Check("MoveNext after the last", "False", () => elements.MoveNext());
        return failures == 0 ? 42 : 1;
    }
}
