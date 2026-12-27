using System;

// Unbounded recursion. The CLR terminates the process: it prints "Stack overflow." and aborts
// without running the catch or finally blocks below.
public static class Program
{
    static int Recurse(int n) => Recurse(n + 1) + 1;

    public static int Main()
    {
        Console.WriteLine("before");
        try
        {
            return Recurse(0);
        }
        catch (Exception)
        {
            Console.WriteLine("caught");
            return 42;
        }
        finally
        {
            Console.WriteLine("finally");
        }
    }
}
