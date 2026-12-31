// Interlocked.Add returns the wrapped sum, as the CLR does: integer overflow is not checked.
using System.Threading;

public static class Program
{
    static int i32 = int.MaxValue;
    static long i64 = long.MaxValue;

    public static int Main()
    {
        if (Interlocked.Add(ref i32, 1) != int.MinValue || i32 != int.MinValue) return 1;
        if (Interlocked.Add(ref i32, -1) != int.MaxValue || i32 != int.MaxValue) return 2;
        if (Interlocked.Add(ref i64, 1) != long.MinValue || i64 != long.MinValue) return 3;
        if (Interlocked.Add(ref i64, -1) != long.MaxValue || i64 != long.MaxValue) return 4;

        int local = int.MinValue;
        if (Interlocked.Add(ref local, int.MinValue) != 0 || local != 0) return 5;
        return 42;
    }
}
