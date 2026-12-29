using System;
using System.Linq;

// The GetValue and SetValue overloads of System.Array check the rank, then the indices, then the
// element type.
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

    private static int[,] Grid() => new[,] { { 1, 2, 3 }, { 4, 5, 6 } };

    private static object? Stored(Array array, Action<Array> store)
    {
        store(array);
        return array;
    }

    public static int Main()
    {
        const long Huge = 1L << 40;
        int[,] grid = Grid();
        int[] vector = { 5, 3, 9 };
        var cube = new string[2, 2, 2];
        cube[1, 0, 1] = "x";

        Check("get (int, int)", "6", () => grid.GetValue(1, 2));
        Check("get int[]", "2", () => grid.GetValue(new[] { 0, 1 }));
        Check("get (long, long)", "4", () => grid.GetValue(1L, 0L));
        Check("get long[]", "5", () => grid.GetValue(new[] { 1L, 1L }));
        Check("get (int, int, int)", "x", () => cube.GetValue(1, 0, 1));
        Check("get (long, long, long)", "x", () => cube.GetValue(1L, 0L, 1L));
        Check("get null element", "null", () => cube.GetValue(0, 1, 1));
        Check("get vector", "9", () => vector.GetValue(new[] { 2 }));

        Check("rank 1 of 2", "ArgumentException", () => grid.GetValue(1));
        Check("rank 1 of 2 long", "ArgumentException", () => grid.GetValue(1L));
        Check("rank 2 of 1", "ArgumentException", () => vector.GetValue(1, 1));
        Check("rank 3 of 2", "ArgumentException", () => grid.GetValue(9, 9, 9));
        Check("one index in int[]", "ArgumentException", () => grid.GetValue(new[] { 1 }));
        Check("three indices in long[]", "ArgumentException", () => grid.GetValue(new[] { 1, 1, Huge }));
        Check("null int[]", "ArgumentNullException:indices", () => grid.GetValue((int[])null!));
        Check("null long[]", "ArgumentNullException:indices", () => grid.GetValue((long[])null!));

        Check("first out of range", "IndexOutOfRangeException", () => grid.GetValue(2, 0));
        Check("second out of range", "IndexOutOfRangeException", () => grid.GetValue(0, 3));
        Check("negative", "IndexOutOfRangeException", () => grid.GetValue(-1, 0));
        Check("vector out of range", "IndexOutOfRangeException", () => vector.GetValue(-1));

        // An index beyond int is reported before the rank, except for a long[].
        Check("huge index", "ArgumentOutOfRangeException:index", () => grid.GetValue(Huge));
        Check("huge index1", "ArgumentOutOfRangeException:index1", () => grid.GetValue(Huge, Huge));
        Check("huge index2", "ArgumentOutOfRangeException:index2", () => grid.GetValue(0, Huge));
        Check("huge index3", "ArgumentOutOfRangeException:index3", () => cube.GetValue(0, 0, Huge));
        Check("huge in long[]", "ArgumentOutOfRangeException:index", () => grid.GetValue(new[] { 0, Huge }));

        Check("set (int, int)", "1,2,3,4,8,6", () => Stored(Grid(), a => a.SetValue(8, 1, 1)));
        Check("set int[]", "8,2,3,4,5,6", () => Stored(Grid(), a => a.SetValue(8, new[] { 0, 0 })));
        Check("set (long, long)", "1,2,8,4,5,6", () => Stored(Grid(), a => a.SetValue(8, 0L, 2L)));
        Check("set long[]", "1,2,3,4,5,8", () => Stored(Grid(), a => a.SetValue(8, new[] { 1L, 2L })));
        Check("set null", "1,2,3,0,5,6", () => Stored(Grid(), a => a.SetValue(null, 1, 0)));
        Check("set widened", "1,2,3,97,5,6", () => Stored(Grid(), a => a.SetValue('a', 1, 0)));
        cube.SetValue("y", 0, 1, 1);
        cube.SetValue("z", 1L, 1L, 1L);
        Check("set cube", "null,null,null,y,null,x,null,z", () => cube);

        Check("set rank first", "ArgumentException", () => Stored(grid, a => a.SetValue("bad", 9)));
        Check("set index second", "IndexOutOfRangeException", () => Stored(grid, a => a.SetValue("bad", 9, 9)));
        Check("set type last", "InvalidCastException", () => Stored(grid, a => a.SetValue("bad", 0, 0)));
        Check("set null int[]", "ArgumentNullException:indices", () => Stored(grid, a => a.SetValue(1, (int[])null!)));
        Check("unchanged", "1,2,3,4,5,6", () => grid);

        Func<int, int, object?> read = grid.GetValue;
        Check("through a delegate", "5", () => read(1, 1));
        var pair = typeof(Array).GetMethod("GetValue", new[] { typeof(int), typeof(int) })!;
        Check("through reflection", "4", () => pair.Invoke(grid, new object[] { 1, 0 }));
        return failures == 0 ? 42 : 1;
    }
}
