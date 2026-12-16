using System;

public static class Program
{
    public static int Main()
    {
        const string empty = "00000000-0000-0000-0000-000000000000";
        if (typeof(int[]).GUID.ToString() != empty) return 1;
        if (typeof(int).MakeByRefType().GUID.ToString() != empty) return 2;
        return 42;
    }
}
