using System;
using System.Collections.Generic;

public class Program
{
    private static bool Stores(object[] target, object value)
    {
        try { target[0] = value; return ReferenceEquals(target[0], value); }
        catch (ArrayTypeMismatchException) { return false; }
    }

    public static int Main()
    {
        // A vector of general arrays, stored through its own type.
        var jagged = new int[2][,];
        jagged[0] = new int[1, 2];
        jagged[1] = new int[3, 4];
        if (jagged[0].Length != 2 || jagged[1].GetLength(1) != 4) return 1;

        // Through a covariant reference the array's own element type decides, rank included.
        if (!Stores(new string[1][,], new string[1, 1])) return 2;
        if (Stores(new string[1][,], new string[1])) return 3;
        if (Stores(new string[1][,], new string[1, 1, 1])) return 4;
        if (!Stores(new object[1][,], new string[1, 1])) return 5;
        if (Stores(new string[1][], new string[1, 1])) return 6;
        if (!Stores(new Array[1], new string[1, 1])) return 7;

        // Alternate ranks at one store site, so a remembered verdict for one is not reused.
        object[] slots = new int[2][,];
        object[] values = { new int[1, 1], new int[1, 1, 1], new int[1] };
        for (int i = 0; i < 30; i++)
        {
            bool stored;
            try { slots[i % 2] = values[i % 3]; stored = true; }
            catch (ArrayTypeMismatchException) { stored = false; }
            if (stored != (i % 3 == 0)) return 8;
        }

        var list = new List<int[,]>();
        for (int i = 0; i < 10; i++) list.Add(new int[i, 2]);
        if (list.Count != 10 || list[9].GetLength(0) != 9) return 9;
        return 42;
    }
}
