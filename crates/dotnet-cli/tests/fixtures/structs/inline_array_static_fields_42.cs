using System.Runtime.CompilerServices;

[InlineArray(2)]
public struct Pair
{
    private int first;
    public static int First;
    public static int Second;
    public static int Third;
}

static class Program
{
    static int Main()
    {
        Pair.First = 1;
        Pair.Second = 10;
        Pair.Third = 31;

        return Pair.First == 1 && Pair.Second == 10 && Pair.Third == 31 ? 42 : 1;
    }
}
