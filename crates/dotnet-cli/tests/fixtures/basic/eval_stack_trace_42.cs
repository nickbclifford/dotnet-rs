using System.Runtime.CompilerServices;

public static class Program
{
    [MethodImpl(MethodImplOptions.NoInlining)]
    private static int Echo(int value) => value;

    public static int Main() => Echo(137419123) == 137419123 ? 42 : 1;
}
