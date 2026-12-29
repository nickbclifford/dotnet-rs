using System;
using System.Collections.Generic;
using System.Reflection;
using System.Runtime.CompilerServices;

public abstract class Abstract { public Abstract() { } public Abstract(int a) { } }
public class Private { private Private() { } private Private(int a) { } public override string ToString() => "private"; }
public class Ambiguous { public Ambiguous(string a) { } public Ambiguous(Uri a) { } }
public class Throwing { public Throwing(int a) { throw new FormatException(); } }
public class ByReference { public ByReference(ref int a) { a++; } }
public struct Value { private readonly int a; public Value(int a) { this.a = a; } public override string ToString() => "value " + a; }
public ref struct OnStack { public OnStack(int a) { } }
public enum Letter { A, B }

public class Overloaded
{
    private readonly string chosen;
    public Overloaded(object a) { chosen = "object"; }
    public Overloaded(string a) { chosen = "string"; }
    public Overloaded(int a) { chosen = "int"; }
    public Overloaded(long a) { chosen = "long"; }
    public Overloaded(params int[] a) { chosen = "params " + a.Length; }
    public override string ToString() => chosen;
}

// Which constructor Activator.CreateInstance picks for its arguments, and what it refuses.
public static class Program
{
    private static int failures;

    private static void Check(string expected, Func<object> f, [CallerLineNumber] int line = 0)
    {
        string actual;
        try { actual = f()?.ToString() ?? "null"; }
        catch (Exception e)
        {
            actual = e.GetType().Name;
            if (e is TargetInvocationException) actual += " <- " + e.InnerException.GetType().Name;
        }
        if (actual == expected) return;
        Console.WriteLine($"line {line}: {actual}, expected {expected}");
        failures++;
    }

    private static object Create(Type type, params object[] arguments) => Activator.CreateInstance(type, arguments);

    public static int Main()
    {
        Check("string", () => Create(typeof(Overloaded), "x"));
        Check("int", () => Create(typeof(Overloaded), 1));
        Check("long", () => Create(typeof(Overloaded), 1L));
        Check("int", () => Create(typeof(Overloaded), 'c'));
        Check("int", () => Create(typeof(Overloaded), Letter.B));
        Check("params 2", () => Create(typeof(Overloaded), new int[2]));
        Check("params 3", () => Create(typeof(Overloaded), 1, 2, 3));
        Check("params 0", () => Create(typeof(Overloaded)));
        Check("AmbiguousMatchException", () => Create(typeof(Ambiguous), new object[] { null }));

        Check("value 3", () => Create(typeof(Value), 3));
        Check("value 3", () => Create(typeof(Value), (byte)3));
        Check("value 0", () => Create(typeof(Value)));
        Check("MissingMethodException", () => Create(typeof(Value), 3L));
        Check("aaa", () => Create(typeof(string), 'a', 3));
        Check("2", () => ((List<int>)Create(typeof(List<int>), new[] { 1, 2 })).Count);
        Check("2", () => { var arguments = new object[] { 1 }; Create(typeof(ByReference), arguments); return arguments[0]; });

        Check("MissingMethodException", () => Create(typeof(Abstract)));
        Check("MemberAccessException", () => Create(typeof(Abstract), 1));
        Check("MemberAccessException", () => typeof(Abstract).GetConstructor(new[] { typeof(int) }).Invoke(new object[] { 1 }));
        Check("MissingMethodException", () => Create(typeof(Private)));
        Check("MissingMethodException", () => Create(typeof(Private), 1));
        Check("private", () => Activator.CreateInstance(typeof(Private), true));
        Check("MissingMethodException", () => Activator.CreateInstance(typeof(Private), false));
        Check("private", () => Activator.CreateInstance(typeof(Private), BindingFlags.NonPublic | BindingFlags.Instance, null, new object[] { 1 }, null));
        Check("TargetInvocationException <- FormatException", () => Create(typeof(Throwing), 1));
        Check("NotSupportedException", () => Create(typeof(OnStack)));
        Check("TargetException", () => Create(typeof(OnStack), 1));
        Check("NotSupportedException", () => Create(typeof(void)));
        Check("MissingMethodException", () => Create(typeof(IDisposable)));
        Check("MissingMethodException", () => Create(typeof(int).MakeByRefType()));
        Check("ArgumentException", () => Create(typeof(List<>), 1));
        Check("MemberAccessException", () => typeof(List<>).GetConstructor(Type.EmptyTypes).Invoke(null));
        Check("ArgumentNullException", () => Create(null, 1));
        return failures == 0 ? 42 : 1;
    }
}
