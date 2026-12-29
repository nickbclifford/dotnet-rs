using System;
using System.Collections;
using System.Linq;

public enum Small : int { One = 1, Two = 2 }
public enum Wide : long { Nine = 9 }

public class Animal { public override string ToString() => "animal"; }
public class Dog : Animal, IDisposable
{
    public void Dispose() { }
    public override string ToString() => "dog";
}

// Array.Copy and ConstrainedCopy check for null, then rank, then ranges, then element types.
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

    // ConstrainedCopy gives the same result when `constrained` is null.
    private static void Copy(
        string name, Array? source, int sourceIndex, Array? destination, int destinationIndex, int length,
        string expected, string? constrained = null)
    {
        var untouched = (Array?)destination?.Clone();
        Check(name, expected, () =>
        {
            Array.Copy(source!, sourceIndex, destination!, destinationIndex, length);
            return destination;
        });
        Check(name + ", constrained", constrained ?? expected, () =>
        {
            Array.ConstrainedCopy(source!, sourceIndex, untouched!, destinationIndex, length);
            return untouched;
        });
    }

    public static int Main()
    {
        const string Mismatch = nameof(ArrayTypeMismatchException);
        const string Cast = nameof(InvalidCastException);
        const string Rank = nameof(RankException);
        var grid = new[,] { { 1, 2, 3 }, { 4, 5, 6 } };
        int[] vector = { 5, 3, 9 };

        Copy("rank", grid, 0, new int[6], 0, 6, Rank);
        Copy("rank, nothing to copy", grid, 0, new int[6], 0, 0, Rank);
        Copy("rank before range", grid, 0, new int[1, 1, 1], 9, -5, Rank);
        Copy("rank before type", grid, 0, new string[6], 0, 6, Rank);
        Copy("other lengths", grid, 1, new int[3, 2], 2, 4, "0,0,2,3,4,5");
        Copy("widened grid", grid, 0, new long[2, 3], 0, 6, "1,2,3,4,5,6", Mismatch);
        Copy("boxed grid", grid, 0, new object[6, 1], 0, 6, "1,2,3,4,5,6", Mismatch);

        Copy("null source", null, 0, vector, 0, 1, "ArgumentNullException:sourceArray");
        Copy("null destination", vector, 0, null, 0, 1, "ArgumentNullException:destinationArray");
        Copy("negative length", vector, 0, new int[3], 0, -1, "ArgumentOutOfRangeException:length");
        Copy("negative source", vector, -1, new int[3], 0, 1, "ArgumentOutOfRangeException:sourceIndex");
        Copy("negative destination", vector, 0, new int[3], -1, 1, "ArgumentOutOfRangeException:destinationIndex");
        Copy("short source", vector, 2, new int[3], 0, 2, "ArgumentException:sourceArray");
        Copy("short destination", vector, 0, new int[3], 2, 2, "ArgumentException:destinationArray");
        Copy("range before type", new string[1], 0, new int[1], 0, 2, "ArgumentException:sourceArray");

        Copy("narrowing", new[] { 1L }, 0, new int[1], 0, 1, Mismatch);
        Copy("narrowing, nothing to copy", new[] { 1L }, 0, new int[1], 0, 0, Mismatch);
        Copy("string to int", new[] { "a" }, 0, new int[1], 0, 1, Mismatch);
        Copy("bool to byte", new[] { true }, 0, new byte[1], 0, 1, Mismatch);
        Copy("uint to int", new[] { uint.MaxValue }, 0, new int[1], 0, 1, "-1");
        Copy("uint to long", new[] { uint.MaxValue }, 0, new long[1], 0, 1, "4294967295", Mismatch);
        Copy("ushort to char", new ushort[] { 97 }, 0, new char[1], 0, 1, "a", Mismatch);
        Copy("nint to nuint", new nint[] { 1 }, 0, new nuint[1], 0, 1, "1");
        Copy("nint to long", new nint[] { 1 }, 0, new long[1], 0, 1, Mismatch);
        Copy("int to enum", new[] { 2 }, 0, new Small[1], 0, 1, "Two");
        Copy("enum to wider enum", new[] { (Small)9 }, 0, new Wide[1], 0, 1, "Nine", Mismatch);
        Copy("enum to narrower enum", new[] { Wide.Nine }, 0, new Small[1], 0, 1, Mismatch);

        Copy("unboxing", new object[] { 1, 2 }, 0, new int[2], 0, 2, "1,2", Mismatch);
        Copy("unboxing another type", new object[] { 1, (byte)2 }, 0, new int[2], 0, 2, Cast, Mismatch);
        Copy("unboxing null", new object?[] { 1, null }, 0, new int[2], 0, 2, Cast, Mismatch);
        Copy("unboxing to nullable", new object?[] { 1, null }, 0, new int?[2], 0, 2, "1,null", Mismatch);
        Copy("int to nullable", vector, 0, new int?[3], 0, 3, Mismatch);
        Copy("boxing to interface", vector, 0, new IComparable[3], 0, 3, "5,3,9", Mismatch);
        Copy("boxing to missing interface", vector, 0, new IDisposable[3], 0, 3, Mismatch);

        Copy("upcast", new[] { new Dog() }, 0, new Animal[1], 0, 1, "dog");
        var mixed = new Animal[] { new Dog(), new Animal() };
        Copy("downcast", mixed, 0, new Dog[1], 0, 1, "dog", Mismatch);
        Copy("failed downcast", mixed, 0, new Dog[2], 0, 2, Cast, Mismatch);
        Copy("to interface", mixed, 0, new IDisposable[1], 0, 1, "dog", Mismatch);
        Copy("unrelated classes", new string[1], 0, new Animal[1], 0, 1, Mismatch);
        Copy("arrays as IList", new[] { vector }, 0, new IList[1], 0, 1, "5,3,9");
        Copy("arrays of other rank", new int[1][], 0, new int[1][,], 0, 1, Mismatch);

        // A failed copy keeps what it had copied.
        var partial = new Dog?[2];
        Check("partial copy", Cast, () => { Array.Copy(mixed, partial, 2); return null; });
        Check("partial copy result", "dog,null", () => partial);

        string[] letters = { "a", "b", "c", "d" };
        Array.Copy(letters, 0, letters, 1, 3);
        Check("overlap forward", "a,a,b,c", () => letters);
        Array.Copy(letters, 1, letters, 0, 3);
        Check("overlap back", "a,b,c,c", () => letters);
        Array.Copy(grid, 0, grid, 1, 5);
        Check("overlap grid", "1,1,2,3,4,5", () => grid);

        Check("CopyTo from grid", Rank, () => { grid.CopyTo(new int[6], 0); return null; });
        Check("CopyTo into grid", "ArgumentException", () => { vector.CopyTo(new int[3, 1], 0); return null; });
        Check("CopyTo null", "ArgumentNullException:destinationArray", () => { vector.CopyTo(null!, 0); return null; });
        return failures == 0 ? 42 : 1;
    }
}
