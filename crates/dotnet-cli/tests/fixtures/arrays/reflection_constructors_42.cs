using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;

public class Open<T> { public T[,] General; public T[] Vector; }

// The constructors the VES supplies for array types: what reflection reports, and Invoke and
// Activator.CreateInstance through them.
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

    private static string Shape(object array)
    {
        var a = (Array)array;
        var dimensions = Enumerable.Range(0, a.Rank).Select(d => a.GetLowerBound(d) + ":" + a.GetLength(d));
        return a.GetType() + "{" + string.Join(",", dimensions) + "}";
    }

    private static object[] Args(params object[] arguments) => arguments;

    private static void Metadata()
    {
        Check("Void .ctor(Int32)", () => typeof(int[]).GetConstructors());
        Check("Void .ctor(Int32, Int32);Void .ctor(Int32, Int32, Int32, Int32)", () => typeof(int[,]).GetConstructors());
        Check("Void .ctor(Int32);Void .ctor(Int32, Int32)", () => typeof(int).MakeArrayType(1).GetConstructors());
        Check("Void .ctor(Int32);Void .ctor(Int32, Int32);Void .ctor(Int32, Int32, Int32)", () => typeof(string[][][]).GetConstructors());
        Check("Void .ctor(Int32)", () => typeof(int[][,]).GetConstructors());
        Check("", () => typeof(int[]).GetConstructors(BindingFlags.NonPublic | BindingFlags.Instance));
        Check("", () => typeof(int[]).GetConstructors(BindingFlags.Public | BindingFlags.Static));

        var constructor = typeof(int[,]).GetConstructors()[0];
        Check("System.Int32[,]", () => constructor.DeclaringType);
        Check(".ctor", () => constructor.Name);
        Check("Public, RTSpecialName", () => constructor.Attributes);
        Check("Standard, HasThis", () => constructor.CallingConvention);
        Check("null", () => constructor.GetMethodBody());
        Check("", () => constructor.GetCustomAttributes(true));
        Check("Int32;Int32", () => constructor.GetParameters());
        Check("0;1", () => constructor.GetParameters().Select(p => p.Position));
        Check("True", () => constructor.GetParameters().All(p => p.Member == constructor && p.Name == null));
        Check("True", () => ReferenceEquals(constructor, typeof(int[,]).GetConstructors()[0]));

        var i = typeof(int);
        Check("True", () => typeof(int[,]).GetConstructor(new[] { i, i }) == constructor);
        Check("null", () => typeof(int[,]).GetConstructor(new[] { i }));
        Check("null", () => typeof(int[,]).GetConstructor(Type.EmptyTypes));
        Check("Void .ctor(Int32, Int32)", () => typeof(int[,]).GetConstructor(new[] { typeof(short), i }));
        Check("null", () => typeof(int[,]).GetConstructor(BindingFlags.Public | BindingFlags.Instance | BindingFlags.ExactBinding, null, new[] { typeof(short), i }, null));
        Check("null", () => typeof(int[]).GetConstructor(new[] { typeof(string) }));
    }

    private static void Invoke()
    {
        var general = typeof(int[,]).GetConstructors();
        var vector = typeof(string[]).GetConstructors()[0];
        Check("System.Int32[,]{0:2,0:3}", () => Shape(general[0].Invoke(Args(2, 3))));
        Check("System.Int32[,]{5:2,-1:3}", () => Shape(general[1].Invoke(Args(5, 2, -1, 3))));
        Check("System.String[]{0:4}", () => Shape(vector.Invoke(Args(4))));
        Check("System.Int32[*]{3:2}", () => Shape(typeof(int).MakeArrayType(1).GetConstructors()[1].Invoke(Args(3, 2))));
        Check("System.Int32[]{0:2}", () => Shape(typeof(int).MakeArrayType(1).GetConstructors()[0].Invoke(Args(2))));
        Check("4;4;4", () => ((int[][])typeof(int[][]).GetConstructors()[1].Invoke(Args(3, 4))).Select(row => row.Length));
        Check("System.String[]{0:4}", () => Shape(vector.Invoke(Args((short)4))));
        Check("System.String[]{0:0}", () => Shape(vector.Invoke(Args(new object[] { null }))));

        Check("TargetInvocationException <- OverflowException", () => vector.Invoke(Args(-1)));
        Check("OverflowException", () => vector.Invoke(BindingFlags.DoNotWrapExceptions, null, Args(-1), null));
        Check("TargetInvocationException <- OverflowException", () => general[0].Invoke(Args(2, -3)));
        Check("TargetParameterCountException", () => general[0].Invoke(Args(2)));
        Check("TargetParameterCountException", () => vector.Invoke(null));
        Check("ArgumentException", () => vector.Invoke(Args(4L)));
        Check("ArgumentException", () => vector.Invoke(Args("4")));
        Check("ArgumentException", () => vector.Invoke(Args(Type.Missing)));

        var open = typeof(Open<>).GetField("General").FieldType;
        Check("Void .ctor(Int32, Int32);Void .ctor(Int32, Int32, Int32, Int32)", () => open.GetConstructors());
        Check("True", () => open.GetConstructors()[0].ContainsGenericParameters);
        Check("MemberAccessException", () => open.GetConstructors()[0].Invoke(Args(2, 3)));
        var closed = typeof(Open<string>).GetField("General").FieldType;
        Check("System.String[,]{0:2,0:3}", () => Shape(closed.GetConstructors()[0].Invoke(Args(2, 3))));

        // Invoking a constructor on an array that exists.
        Check("TargetException", () => vector.Invoke(null, Args(4)));
        Check("TargetException", () => vector.Invoke(new int[1], Args(4)));
    }

    private static void Activate()
    {
        Check("System.Int32[,]{0:2,0:3}", () => Shape(Activator.CreateInstance(typeof(int[,]), 2, 3)));
        Check("System.Int32[,]{1:2,3:4}", () => Shape(Activator.CreateInstance(typeof(int[,]), 1, 2, 3, 4)));
        Check("System.Int32[]{0:2}", () => Shape(Activator.CreateInstance(typeof(int[]), 2)));
        Check("System.Int32[]{0:2}", () => Shape(Activator.CreateInstance(typeof(int[]), (short)2)));
        Check("MissingMethodException", () => Activator.CreateInstance(typeof(int[])));
        Check("MissingMethodException", () => Activator.CreateInstance(typeof(int[,])));
        Check("MissingMethodException", () => Activator.CreateInstance<int[]>());
        Check("MissingMethodException", () => Activator.CreateInstance(typeof(int[]), 2, 3));
        Check("MissingMethodException", () => Activator.CreateInstance(typeof(int[]), 2L));
        Check("TargetInvocationException <- OverflowException", () => Activator.CreateInstance(typeof(int[]), -2));
        Check("System.Int32[,]{0:2,0:3}", () => Shape(typeof(int[,]).InvokeMember(null, BindingFlags.CreateInstance, null, null, Args(2, 3))));
    }

    public static int Main()
    {
        Metadata();
        Invoke();
        Activate();
        return failures == 0 ? 42 : 1;
    }
}
