using System.Runtime.CompilerServices;

[InlineArray(2)]
public struct Pair
{
    private object? first;
}

static class Program
{
    static Pair current;

    static int Main()
    {
        current[0] = "a";
        current[1] = "b";
        if (!ReferenceEquals(current[1], "b")) return 1;

        Pair copy = current;
        current[1] = null;
        if (!ReferenceEquals(copy[0], "a")) return 2;
        return ReferenceEquals(copy[1], "b") ? 42 : 3;
    }
}
