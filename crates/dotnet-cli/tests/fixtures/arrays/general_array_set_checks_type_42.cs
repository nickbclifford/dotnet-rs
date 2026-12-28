using System;

public class Program
{
    private static string Thrown(Action action)
    {
        try { action(); return "none"; }
        catch (Exception e) { return e.GetType().Name; }
    }

    private const string Mismatch = nameof(ArrayTypeMismatchException);
    private const string Range = nameof(IndexOutOfRangeException);

    public static int Main()
    {
        object[,] strings = new string[2, 2];
        if (Thrown(() => strings[1, 1] = "ok") != "none" || (string)strings[1, 1] != "ok") return 1;
        if (Thrown(() => strings[1, 1] = 1) != Mismatch) return 2;
        if ((string)strings[1, 1] != "ok") return 3;
        if (Thrown(() => strings[1, 1] = null) != "none" || strings[1, 1] != null) return 4;

        // The type is checked before the indices, unlike in a vector.
        if (Thrown(() => strings[2, 0] = 1) != Mismatch) return 5;
        if (Thrown(() => strings[2, 0] = null) != Range) return 6;
        object[,] empty = new string[0, 0];
        if (Thrown(() => empty[0, 0] = 1) != Mismatch) return 7;
        object[] vector = new string[1];
        if (Thrown(() => vector[1] = 1) != Range) return 8;

        // A ref could store any object, so its type must be exactly the element type.
        if (Thrown(() => { ref object slot = ref strings[0, 0]; }) != Mismatch) return 9;
        if (Thrown(() => { ref object slot = ref strings[9, 0]; }) != Mismatch) return 10;
        object[,] objects = new object[1, 1];
        if (Thrown(() => { ref object slot = ref objects[0, 0]; slot = 1; }) != "none") return 11;
        if ((int)objects[0, 0] != 1) return 12;

        // Interfaces, and elements that are arrays themselves.
        var comparables = new IComparable[1, 1];
        if (Thrown(() => comparables[0, 0] = 5) != "none") return 13;
        object[,] cells = new int[1, 1][];
        if (Thrown(() => cells[0, 0] = new int[1]) != "none") return 14;
        if (Thrown(() => cells[0, 0] = new int[1, 1]) != Mismatch) return 15;
        if (Thrown(() => cells[0, 0] = new long[1]) != Mismatch) return 16;

        // Value types with one representation share arrays, refs included.
        var ints = new int[1, 1];
        var unsigned = (uint[,])(object)ints;
        if (Thrown(() => { ref uint slot = ref unsigned[0, 0]; slot = 7; }) != "none") return 17;
        if (ints[0, 0] != 7) return 18;
        return 42;
    }
}
