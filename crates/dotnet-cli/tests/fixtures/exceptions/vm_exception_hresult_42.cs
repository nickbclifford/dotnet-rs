using System;
using System.Collections.Generic;

// An exception that the VM raises must carry the HResult that the type's constructors store.
public static class Program
{
    private sealed class FailingInitializer
    {
        public static int Value = Fail();

        private static int Fail() => throw new FormatException();
    }

    private static int s_failures;

    private static void Check<T>(string label, Action raise)
        where T : Exception, new()
    {
        int expected = new T().HResult;
        try
        {
            raise();
            Console.WriteLine($"FAIL {label}: nothing thrown");
            s_failures++;
        }
        catch (Exception e)
        {
            if (e.GetType() != typeof(T) || e.HResult != expected || expected == 0)
            {
                Console.WriteLine(
                    $"FAIL {label}: {e.GetType().Name} 0x{e.HResult:X8}, expected {typeof(T).Name} 0x{expected:X8}");
                s_failures++;
            }
        }
    }

    public static int Main()
    {
        int zero = Environment.TickCount == int.MinValue ? 1 : 0;
        int minusOne = zero - 1;
        string? nothing = zero == 0 ? null : "";
        object text = "text";
        int[] three = new int[3];
        object[] strings = new string[1];

        Check<DivideByZeroException>("div", () => GC.KeepAlive(1 / zero));
        Check<DivideByZeroException>("rem", () => GC.KeepAlive(1 % zero));
        Check<NullReferenceException>("null call", () => GC.KeepAlive(nothing!.Length));
        Check<IndexOutOfRangeException>("ldelem", () => GC.KeepAlive(three[3 + zero]));
        Check<InvalidCastException>("castclass", () => GC.KeepAlive((Version)text));
        Check<InvalidCastException>("unbox", () => GC.KeepAlive((int)text));
        Check<OverflowException>("add.ovf", () => GC.KeepAlive(checked(int.MaxValue + zero + 1)));
        Check<OverflowException>("conv.ovf", () => GC.KeepAlive(checked((byte)(300 + zero))));
        Check<OverflowException>("newarr", () => GC.KeepAlive(new int[minusOne]));
        Check<ArrayTypeMismatchException>("stelem", () => strings[zero] = new object());
        Check<ArgumentNullException>("ThrowIfNull", () => ArgumentNullException.ThrowIfNull(nothing));
        Check<ArgumentOutOfRangeException>("Substring", () => GC.KeepAlive("abc".Substring(5 + zero)));
        Check<KeyNotFoundException>("managed throw", () => GC.KeepAlive(new Dictionary<int, int>()[zero]));

        try
        {
            GC.KeepAlive(FailingInitializer.Value);
            Console.WriteLine("FAIL cctor: nothing thrown");
            s_failures++;
        }
        catch (TypeInitializationException e)
        {
            int expected = new TypeInitializationException("T", null).HResult;
            if (e.HResult != expected || e.InnerException!.HResult != new FormatException().HResult)
            {
                Console.WriteLine($"FAIL cctor: 0x{e.HResult:X8}, expected 0x{expected:X8}");
                s_failures++;
            }
        }

        // Exception.HResult stays writable.
        try
        {
            GC.KeepAlive(1 / zero);
        }
        catch (DivideByZeroException e)
        {
            e.HResult = 7;
            if (e.HResult != 7)
            {
                s_failures++;
            }
        }

        Console.WriteLine(s_failures == 0 ? "ok" : $"{s_failures} failures");
        return s_failures == 0 ? 42 : 1;
    }
}
