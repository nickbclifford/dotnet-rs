using System;
using System.Linq;

public class Program
{
    private static bool ThrowsRank(Action action)
    {
        try { action(); return false; }
        catch (RankException) { return true; }
    }

    public static int Main()
    {
        var a = new int[,] { { 1, 2 }, { 3, 4 }, { 5, 6 } };
        var b = (int[,])a.Clone();
        if (ReferenceEquals(a, b) || b.Rank != 2 || b.GetLength(0) != 3 || b.GetLength(1) != 2) return 1;
        if (b.GetType() != typeof(int[,]) || b.GetType().ToString() != "System.Int32[,]") return 2;
        Array.Clear(a);
        if (!b.Cast<int>().SequenceEqual(new[] { 1, 2, 3, 4, 5, 6 })) return 3;

        var c = (string[,,])new string[1, 2, 3].Clone();
        if (c.Rank != 3 || c.GetLength(2) != 3) return 4;

        // Members that take only vectors see the rank.
        if (!ThrowsRank(() => Array.Sort(b))) return 5;
        if (!ThrowsRank(() => Array.Reverse(b))) return 6;
        if (!ThrowsRank(() => b.CopyTo(new int[6], 0))) return 7;
        return 42;
    }
}
