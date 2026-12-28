using System;

public class Program
{
    private struct Counter
    {
        public int Value;
        public string Name;
        public void Add(int amount) => Value += amount;
    }

    private static void Increment(ref int slot) => slot++;

    private static void Assign(out string slot) => slot = "assigned";

    private static ref int Find(int[,] grid, int value)
    {
        for (int i = 0; i < grid.GetLength(0); i++)
            for (int j = 0; j < grid.GetLength(1); j++)
                if (grid[i, j] == value) return ref grid[i, j];
        throw new InvalidOperationException();
    }

    private static void Swap<T>(T[,] grid, int i, int j)
    {
        ref T first = ref grid[i, j];
        ref T second = ref grid[j, i];
        T saved = first;
        first = second;
        second = saved;
    }

    public static int Main()
    {
        var grid = new int[2, 3];
        ref int slot = ref grid[1, 2];
        slot = 5;
        if (grid[1, 2] != 5) return 1;
        grid[1, 2] = 6;
        if (slot != 6) return 2;

        grid[0, 0]++;
        grid[0, 0] += 4;
        grid[0, 0] <<= 1;
        if (grid[0, 0] != 10 || grid[0, 1] != 0) return 3;

        Increment(ref grid[0, 1]);
        Increment(ref grid[0, 1]);
        if (grid[0, 1] != 2) return 4;
        Find(grid, 6) = 60;
        if (grid[1, 2] != 60) return 5;

        var names = new string[2, 2, 2];
        Assign(out names[1, 0, 1]);
        if (names[1, 0, 1] != "assigned" || names[1, 0, 0] != null) return 6;
        names[1, 0, 1] += "!";
        if (names[1, 0, 1] != "assigned!") return 7;

        var counters = new Counter[2, 2];
        counters[1, 1].Add(3);
        counters[1, 1].Value++;
        counters[1, 1].Name = "c";
        if (counters[1, 1].Value != 4 || counters[1, 1].Name != "c" || counters[1, 0].Value != 0)
            return 8;

        var letters = new string[,] { { "a", "b" }, { "c", "d" } };
        Swap(letters, 0, 1);
        if (letters[0, 1] != "c" || letters[1, 0] != "b") return 9;

        // The pointer keeps the array alive, and still points into it, after a collection.
        ref string held = ref new string[,] { { "x", "y" } }[0, 1];
        for (int i = 0; i < 3; i++) { _ = new int[100, 10]; GC.Collect(); }
        held += "z";
        if (held != "yz") return 10;
        return 42;
    }
}
