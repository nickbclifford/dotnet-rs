using System;
using System.Linq;

public enum Wide : long { Nine = 9 }
public struct Pair { public int First, Second; }

// System.Buffer over arrays of any rank. Only primitive and enum elements are allowed.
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

    private static void Copy(
        string name, Array? source, int sourceOffset, Array? destination, int destinationOffset, int count, string expected) =>
        Check(name, expected, () =>
        {
            Buffer.BlockCopy(source!, sourceOffset, destination!, destinationOffset, count);
            return destination;
        });

    public static int Main()
    {
        const string NotPrimitive = "ArgumentException:";
        var grid = new[,] { { 1, 2, 3 }, { 4, 5, 6 } };
        Check("grid", "24", () => Buffer.ByteLength(grid));
        Check("enum", "32", () => Buffer.ByteLength(new Wide[2, 2]));
        Check("bool", "3", () => Buffer.ByteLength(new bool[3]));
        Check("char", "6", () => Buffer.ByteLength(new char[3]));
        Check("nint", "24", () => Buffer.ByteLength(new nint[3]));
        Check("empty", "0", () => Buffer.ByteLength(new int[0, 4]));
        Check("string", NotPrimitive + "array", () => Buffer.ByteLength(new string[1]));
        Check("decimal", NotPrimitive + "array", () => Buffer.ByteLength(new decimal[1]));
        Check("struct", NotPrimitive + "array", () => Buffer.ByteLength(new Pair[1]));
        Check("nullable", NotPrimitive + "array", () => Buffer.ByteLength(new int?[1]));
        Check("null", "ArgumentNullException:array", () => Buffer.ByteLength(null!));

        Func<Array, int> length = Buffer.ByteLength;
        Check("through a delegate", "24", () => length(grid));

        Check("GetByte", "2", () => Buffer.GetByte(grid, 4));
        Check("GetByte out of range", "ArgumentOutOfRangeException:index", () => Buffer.GetByte(grid, 24));
        Check("SetByte", "1,258,3,4,5,6", () =>
        {
            var copy = (Array)grid.Clone();
            Buffer.SetByte(copy, 5, 1);
            return copy;
        });

        Copy("grid to vector", grid, 4, new int[6], 0, 20, "2,3,4,5,6,0");
        Copy("grid to bytes", grid, 3, new byte[2, 3], 1, 5, "0,0,2,0,0,0");
        Copy("double to long", new[] { 1.0 }, 0, new long[1], 0, 8, "4607182418800017408");
        int[] numbers = { 1, 2, 3, 4 };
        Copy("overlap forward", numbers, 0, numbers, 4, 12, "1,1,2,3");
        Copy("overlap back", numbers, 4, numbers, 0, 12, "1,2,3,3");
        Copy("nothing at the end", numbers, 16, numbers, 16, 0, "1,2,3,3");

        // Null, then element types, then signs, then ranges.
        Copy("null source", null, 0, numbers, 0, 0, "ArgumentNullException:src");
        Copy("null destination", new string[1], 0, null, 0, 0, "ArgumentNullException:dst");
        Copy("string source", new string[1], -1, numbers, 0, 0, NotPrimitive + "src");
        Copy("struct destination", numbers, 0, new Pair[1], -1, 0, NotPrimitive + "dst");
        Copy("negative source offset", numbers, -1, numbers, -1, -1, "ArgumentOutOfRangeException:srcOffset");
        Copy("negative destination offset", numbers, 0, numbers, -1, -1, "ArgumentOutOfRangeException:dstOffset");
        Copy("negative count", numbers, 90, numbers, 90, -1, "ArgumentOutOfRangeException:count");
        Copy("long source", numbers, 1, new byte[90], 0, 16, "ArgumentException");
        Copy("long destination", numbers, 0, new byte[3], 0, 4, "ArgumentException");
        Copy("offsets that overflow", numbers, int.MaxValue, numbers, int.MaxValue, int.MaxValue, "ArgumentException");
        return failures == 0 ? 42 : 1;
    }
}
