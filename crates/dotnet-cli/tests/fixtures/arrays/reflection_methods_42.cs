using System;
using System.Collections.Generic;
using System.Linq;
using System.Linq.Expressions;
using System.Reflection;
using System.Runtime.CompilerServices;

public struct Point { public int X; public override string ToString() => "P" + X; }

public struct Counted
{
    public int Value;
    public Counted() { Value = 7; }
}

// Get, Set and Address of array types: what reflection reports, and Invoke and delegates.
public static class Program
{
    private static int failures;

    private static void Check(string expected, Func<object> f, [CallerLineNumber] int line = 0)
    {
        string actual;
        try { actual = Text(f()); }
        catch (Exception e)
        {
            actual = e.GetType().Name;
            if (e is TargetInvocationException) actual += " <- " + e.InnerException.GetType().Name;
        }
        if (actual == expected) return;
        Console.WriteLine($"line {line}: {actual}, expected {expected}");
        failures++;
    }

    private static string Text(object value)
    {
        if (value is null) return "null";
        if (value is string || value is not System.Collections.IEnumerable items) return value.ToString();
        var texts = new List<string>();
        foreach (var item in items) texts.Add(Text(item));
        return string.Join(";", texts);
    }

    private static object[] Args(params object[] arguments) => arguments;

    private static void Metadata()
    {
        const BindingFlags Declared = BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly;
        Check("Int32 Get(Int32);Void Set(Int32, Int32);Int32& Address(Int32)", () => typeof(int[]).GetMethods(Declared));
        Check("System.String Get(Int32, Int32);Void Set(Int32, Int32, System.String);System.String& Address(Int32, Int32)", () => typeof(string[,]).GetMethods(Declared));
        Check("Int32[] Get(Int32);Void Set(Int32, Int32[]);Int32[]& Address(Int32)", () => typeof(int[][]).GetMethods(Declared));
        Check("Get;Set;Address", () => typeof(int[,]).GetMethods().Where(m => m.DeclaringType == typeof(int[,])).Select(m => m.Name));

        var get = typeof(int[,]).GetMethod("Get");
        Check("Public", () => get.Attributes);
        Check("System.Int32", () => get.ReturnType);
        Check("System.Int32[,]", () => get.DeclaringType);
        Check("-1", () => get.ReturnParameter.Position);
        Check("False", () => get.IsGenericMethod);
        Check("InvalidOperationException", () => get.GetGenericMethodDefinition());
        Check("True", () => get.GetBaseDefinition() == get);
        Check("System.Int32&", () => typeof(int[,]).GetMethod("Address").ReturnType);
        Check("System.Void", () => typeof(int[,]).GetMethod("Set").ReturnType);

        var i = typeof(int);
        Check("True", () => ReferenceEquals(typeof(int[,]).GetMethod("Get", new[] { i, i }), get));
        Check("null", () => typeof(int[,]).GetMethod("Get", new[] { i }));
        Check("null", () => typeof(int[,]).GetMethod("get"));
        Check("True", () => typeof(int[,]).GetMethod("get", BindingFlags.Public | BindingFlags.Instance | BindingFlags.IgnoreCase) == get);
        Check("null", () => typeof(int[,]).GetMethod("Get", BindingFlags.NonPublic | BindingFlags.Instance));
        Check("True", () => get == MethodBase.GetMethodFromHandle(get.MethodHandle, typeof(int[,]).TypeHandle));
    }

    private static void Invoke()
    {
        var get = typeof(int[,]).GetMethod("Get");
        var set = typeof(int[,]).GetMethod("Set");
        var a = new int[,] { { 1, 2 }, { 3, 4 } };
        Check("3", () => get.Invoke(a, Args(1, 0)));
        Check("3", () => get.Invoke(a, Args((byte)1, null)));
        Check("null", () => set.Invoke(a, Args(1, 0, 9)));
        Check("9", () => a[1, 0]);
        Check("null", () => set.Invoke(a, Args(1, 0, (short)8)));
        Check("null", () => set.Invoke(a, Args(1, 1, null)));
        Check("1;2;8;0", () => a);
        Check("ArgumentException", () => set.Invoke(a, Args(0, 0, 5L)));
        Check("TargetInvocationException <- IndexOutOfRangeException", () => get.Invoke(a, Args(2, 0)));
        Check("IndexOutOfRangeException", () => get.Invoke(a, BindingFlags.DoNotWrapExceptions, null, Args(2, 0), null));
        Check("TargetInvocationException <- IndexOutOfRangeException", () => set.Invoke(a, Args(0, -1, 5)));
        Check("TargetException", () => get.Invoke(null, Args(0, 0)));
        Check("TargetException", () => get.Invoke(new int[1], Args(0, 0)));
        Check("TargetException", () => get.Invoke(new long[1, 1], Args(0, 0)));
        Check("TargetParameterCountException", () => get.Invoke(a, Args(0)));
        Check("TargetParameterCountException", () => get.Invoke(a, null));

        // A string[,] seen as an object[,].
        var objects = typeof(object[,]);
        var strings = new string[,] { { "x" } };
        Check("x", () => objects.GetMethod("Get").Invoke(strings, Args(0, 0)));
        Check("null", () => objects.GetMethod("Set").Invoke(strings, Args(0, 0, "y")));
        Check("y", () => strings[0, 0]);
        Check("TargetInvocationException <- ArrayTypeMismatchException", () => objects.GetMethod("Set").Invoke(strings, Args(0, 0, new object())));
        Check("ArgumentException", () => typeof(string[,]).GetMethod("Set").Invoke(strings, Args(0, 0, new object())));

        var points = new Point[] { new Point { X = 1 } };
        Check("null", () => typeof(Point[]).GetMethod("Set").Invoke(points, Args(0, new Point { X = 5 })));
        Check("P5", () => typeof(Point[]).GetMethod("Get").Invoke(points, Args(0)));
        var maybe = new int?[] { null, 3 };
        Check("null", () => typeof(int?[]).GetMethod("Get").Invoke(maybe, Args(0)));
        Check("3", () => typeof(int?[]).GetMethod("Get").Invoke(maybe, Args(1)));

        var bounded = Array.CreateInstance(typeof(int), new[] { 2 }, new[] { 5 });
        Check("null", () => bounded.GetType().GetMethod("Set").Invoke(bounded, Args(6, 4)));
        Check("4", () => bounded.GetType().GetMethod("Get").Invoke(bounded, Args(6)));
        Check("TargetInvocationException <- IndexOutOfRangeException", () => bounded.GetType().GetMethod("Get").Invoke(bounded, Args(4)));
    }

    private static void Uses()
    {
        var a = new int[,] { { 1, 2 }, { 3, 4 } };
        var get = typeof(int[,]).GetMethod("Get");
        Check("3", () => get.CreateDelegate<Func<int[,], int, int, int>>()(a, 1, 0));
        Check("4", () => get.CreateDelegate<Func<int, int, int>>(a)(1, 1));
        Check("ArgumentException", () => get.CreateDelegate<Func<int>>());

        Expression<Func<int[,], int>> element = x => x[1, 0];
        Check("3", () => element.Compile()(a));

        var counted = new Counted[2];
        counted.Initialize();
        Check("7;7", () => counted.Select(c => c.Value));
        a.Initialize();
        Check("1;2;3;4", () => a);
    }

    public static int Main()
    {
        Metadata();
        Invoke();
        Uses();
        return failures == 0 ? 42 : 1;
    }
}
