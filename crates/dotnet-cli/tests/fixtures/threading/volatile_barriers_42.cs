using System.Threading;

public static class Program
{
    private static object? shared;

    public static int Main()
    {
        int value = 0;
        Volatile.WriteBarrier();
        Volatile.Write(ref value, 42);
        Volatile.ReadBarrier();
        if (Volatile.Read(ref value) != 42) return 1;

        object published = new object();
        Volatile.WriteBarrier();
        Volatile.Write(ref shared, published);
        Volatile.ReadBarrier();
        if (!ReferenceEquals(Volatile.Read(ref shared), published)) return 2;

        return 42;
    }
}
