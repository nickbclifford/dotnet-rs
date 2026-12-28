using System;

public class Program
{
    private struct Pair
    {
        public object Reference;
        public long Number;
    }

    private static class Grid<T>
    {
        public static T[,] Fill(int rows, int columns, Func<int, int, T> make)
        {
            var grid = new T[rows, columns];
            for (int i = 0; i < rows; i++)
                for (int j = 0; j < columns; j++)
                    grid[i, j] = make(i, j);
            return grid;
        }

        public static T Last(T[,] grid) => grid[grid.GetUpperBound(0), grid.GetUpperBound(1)];
    }

    public static int Main()
    {
        var two = new int[2, 3];
        for (int i = 0; i < 2; i++)
            for (int j = 0; j < 3; j++)
            {
                if (two[i, j] != 0) return 1;
                two[i, j] = 10 * i + j;
            }
        for (int i = 0; i < 2; i++)
            for (int j = 0; j < 3; j++)
                if (two[i, j] != 10 * i + j) return 2;

        var three = new long[2, 3, 4];
        long next = 0;
        for (int i = 0; i < 2; i++)
            for (int j = 0; j < 3; j++)
                for (int k = 0; k < 4; k++)
                    three[i, j, k] = next++;
        if (three[1, 2, 3] != 23 || three[1, 0, 0] != 12 || three[0, 1, 0] != 4) return 3;

        // An initializer is stored in the order the indices read it.
        var initialized = new int[,,] { { { 1, 2 }, { 3, 4 } }, { { 5, 6 }, { 7, 8 } } };
        if (initialized[0, 1, 1] != 4 || initialized[1, 0, 1] != 6) return 4;

        // Elements narrower than a stack slot keep their neighbours and their sign.
        var bytes = new byte[2, 2];
        bytes[0, 1] = 255;
        bytes[1, 0] = 1;
        if (bytes[0, 0] != 0 || bytes[0, 1] != 255 || bytes[1, 0] != 1 || bytes[1, 1] != 0) return 5;
        var shorts = new short[2, 2];
        shorts[1, 1] = -2;
        if (shorts[1, 1] != -2 || shorts[1, 0] != 0) return 6;
        var flags = new bool[3, 3];
        flags[2, 2] = true;
        if (!flags[2, 2] || flags[2, 1]) return 7;
        var doubles = new double[2, 2];
        doubles[1, 1] = 1.5;
        doubles[1, 1] *= 2;
        if (doubles[1, 1] != 3.0 || doubles[1, 0] != 0.0) return 8;
        var days = new DayOfWeek[2, 2];
        days[0, 1] = DayOfWeek.Friday;
        if (days[0, 1] != DayOfWeek.Friday || days[0, 0] != DayOfWeek.Sunday) return 9;

        var strings = new string[2, 2];
        strings[1, 1] = "x";
        if (strings[1, 1] != "x" || strings[0, 0] != null) return 10;

        var pairs = new Pair[2, 2];
        pairs[1, 0] = new Pair { Reference = "held", Number = 7 };
        GC.Collect();
        if ((string)pairs[1, 0].Reference != "held" || pairs[1, 0].Number != 7) return 11;
        if (pairs[0, 1].Reference != null) return 12;

        if (Grid<string>.Last(Grid<string>.Fill(3, 2, (i, j) => i + "," + j)) != "2,1") return 13;
        if (Grid<int>.Last(Grid<int>.Fill(3, 2, (i, j) => 10 * i + j)) != 21) return 14;
        if (Grid<Pair>.Last(Grid<Pair>.Fill(1, 1, (i, j) => new Pair { Number = 5 })).Number != 5)
            return 15;

        // Elements that are arrays, and arrays read under another type with the same representation.
        var cells = new int[2, 2][];
        cells[1, 0] = new[] { 1, 2, 3 };
        if (cells[1, 0][2] != 3 || cells[0, 0] != null) return 16;
        var unsigned = (uint[,])(object)two;
        unsigned[1, 2] = uint.MaxValue;
        if (two[1, 2] != -1) return 17;
        return 42;
    }
}
