// The ways to reach a P/Invoke, and where its result goes.
using System;
using System.Reflection;
using System.Runtime.InteropServices;

public static class Program {
    [DllImport("libm.so.6")] static extern double sqrt(double value);
    [DllImport("libc")] static extern int abs(int value);
    [DllImport("libc")] static extern Quotient div(int numerator, int denominator);
    [DllImport("libc")] static extern long time(out long now);
    [DllImport("libc")] static extern void srand(uint seed);
    [DllImport("libc")] static extern int rand();
    [DllImport("libc", EntryPoint = "no_such_function")] static extern int Missing(int value);

    struct Quotient { public int Quot; public int Rem; }
    delegate double Sqrt(double value);
    delegate int Abs(int value);
    delegate void Seed(uint seed);

    static MethodInfo Method(string name) => typeof(Program).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Static)!;

    static T Apply<T>(Func<T, T> function, T value) => function(value);

    static bool Filter(int value) => abs(value) == 3;

    static int Unwind() {
        int calls = 0;
        try {
            try { throw new InvalidOperationException(); }
            finally { calls += abs(-1); }
        } catch (InvalidOperationException) when (Filter(-3)) {
            calls += abs(-10);
        }
        return calls;
    }

    public static int Main() {
        if (sqrt(16) != 4 || abs(-5) + abs(6) * abs(-2) != 17) return 1;

        Sqrt viaDelegate = sqrt;
        if (viaDelegate(25) != 5 || Apply(abs, -7) != 7) return 2;
        Abs both = abs;
        both += value => value + 1;
        both += abs;
        if (both(-8) != 8) return 3;

        if ((double)Method("sqrt").Invoke(null, new object[] { 36.0 })! != 6) return 4;
        var arguments = new object?[] { null };
        long result = (long)Method("time").Invoke(null, arguments)!;
        if (result <= 0 || (long)arguments[0]! != result) return 5;

        var quotient = div(17, 5);
        if (quotient.Quot != 3 || quotient.Rem != 2) return 6;

        // No result: directly, through a delegate and through reflection.
        srand(1);
        int first = rand();
        Seed seed = srand;
        seed(1);
        if (rand() != first) return 7;
        if (Method("srand").Invoke(null, new object[] { 1u }) != null || rand() != first) return 8;

        if (Unwind() != 11) return 9;

        try { Missing(1); return 10; } catch (EntryPointNotFoundException) { }
        try { Method("Missing").Invoke(null, new object[] { 1 }); return 11; }
        catch (TargetInvocationException e) when (e.InnerException is EntryPointNotFoundException) { }
        return abs(-42);
    }
}
