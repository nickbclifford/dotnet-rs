public class Program
{
    public static int Main()
    {
        int read = 0;
        foreach (int x in new[,] { { 1, 2 }, { 3, 4 } }) read = read * 10 + x;
        if (read != 1234) return 1;

        string text = "";
        foreach (string s in new[,,] { { { "a", "b" } }, { { "c", "d" } } }) text += s;
        if (text != "abcd") return 2;

        foreach (int x in new int[0, 5]) return 3;

        // A vector of general arrays, and a general array of vectors.
        var jagged = new int[2][,];
        jagged[0] = new int[1, 2];
        jagged[0][0, 1] = 4;
        jagged[1] = new int[,] { { 5 }, { 6 } };
        if (jagged[0][0, 1] != 4 || jagged[1][1, 0] != 6) return 4;
        int sum = 0;
        foreach (int[,] grid in jagged)
            foreach (int x in grid) sum += x;
        if (sum != 15) return 5;

        var cells = new int[2, 2][];
        for (int i = 0; i < 2; i++)
            for (int j = 0; j < 2; j++)
                cells[i, j] = new[] { i, j };
        int total = 0;
        foreach (int[] cell in cells) total = total * 4 + cell[0] * 2 + cell[1];
        if (total != 0 * 64 + 1 * 16 + 2 * 4 + 3) return 6;
        return 42;
    }
}
