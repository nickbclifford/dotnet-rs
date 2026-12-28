using System;

public class Program
{
    private static bool Fails<TException>(Action action) where TException : Exception
    {
        try { action(); return false; }
        catch (TException) { return true; }
    }

    private static bool OutOfRange(int[,] grid, int i, int j) =>
        Fails<IndexOutOfRangeException>(() => _ = grid[i, j])
        && Fails<IndexOutOfRangeException>(() => grid[i, j] = 1)
        && Fails<IndexOutOfRangeException>(() => { ref int slot = ref grid[i, j]; });

    private static bool OutOfRange(int[,,] cube, int i, int j, int k) =>
        Fails<IndexOutOfRangeException>(() => _ = cube[i, j, k])
        && Fails<IndexOutOfRangeException>(() => cube[i, j, k] = 1)
        && Fails<IndexOutOfRangeException>(() => { ref int slot = ref cube[i, j, k]; });

    public static int Main()
    {
        // Several of these flat positions exist; each index is checked against its own dimension.
        var grid = new int[2, 3];
        if (!OutOfRange(grid, 2, 0)) return 1;
        if (!OutOfRange(grid, 0, 3)) return 2;
        if (!OutOfRange(grid, -1, 0)) return 3;
        if (!OutOfRange(grid, 1, -1)) return 4;
        if (!OutOfRange(grid, int.MaxValue, int.MaxValue)) return 5;
        if (!OutOfRange(grid, int.MinValue, 0)) return 6;

        var cube = new int[2, 3, 4];
        if (!OutOfRange(cube, 2, 0, 0)) return 7;
        if (!OutOfRange(cube, 0, 3, 0)) return 8;
        if (!OutOfRange(cube, 0, 0, 4)) return 9;
        if (!OutOfRange(cube, 0, 0, -1)) return 10;
        foreach (int x in grid) if (x != 0) return 11;
        foreach (int x in cube) if (x != 0) return 12;

        if (!OutOfRange(new int[0, 3], 0, 0)) return 13;
        if (!OutOfRange(new int[3, 0], 0, 0)) return 14;

        // C# also indexes with the wider integer types.
        grid[1, 2] = 9;
        if (grid[1L, 2UL] != 9 || grid[1u, (byte)2] != 9) return 15;
        uint large = uint.MaxValue;
        if (!Fails<IndexOutOfRangeException>(() => _ = grid[large, 0])) return 16;

        int[,] missing = null;
        if (!Fails<NullReferenceException>(() => _ = missing[0, 0])) return 17;
        if (!Fails<NullReferenceException>(() => missing[0, 0] = 1)) return 18;
        if (!Fails<NullReferenceException>(() => { ref int slot = ref missing[0, 0]; })) return 19;
        return 42;
    }
}
