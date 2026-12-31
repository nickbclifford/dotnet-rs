using System;
using System.Collections.Generic;
using System.Reflection.Emit;

// Every handler starts with an empty evaluation stack (a catch or filter block with only the
// exception), whatever the protected block had pushed when control left it.
public class Program
{
    struct Triple { public long A; public string B; public long C; }

    sealed class Node
    {
        public readonly string Name;
        public Node(string name) { Name = name; }
    }

    static readonly List<string> Events = new List<string>();
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static int Deep(int n) => n == 0 ? Boom(9) : 1 + Deep(n - 1);
    static bool Filter(string name, bool answer) { Collect(); Note("filter " + name); return answer; }

    // Overwrites the evaluation-stack slots above the caller, then collects.
    static string Collect()
    {
        string text = "";
        for (int i = 0; i < 20; i++) text = string.Concat(i.ToString(), "/", text.Length.ToString());
        GC.Collect();
        return text;
    }

    static int Finally(int d) { try { return d + Boom(d); } finally { Note("finally"); } }
    static int EmptyStack(int d) { try { return Boom(d) + d; } finally { Note("finally"); } }
    static int Several(int d) { try { return d * (d + (d - Deep(4))); } finally { Note("finally " + Collect().Length); } }

    static int Catch(int d)
    {
        int r;
        try { r = d + (d * Boom(d)); }
        catch (InvalidOperationException e) { Note("catch " + e.Message); r = d + d * Math.Max(d, 3); }
        return r;
    }

    static int CatchThenFinally(int d)
    {
        try { return d + Boom(d); }
        catch (InvalidOperationException e) { Note("catch " + e.Message); return d + d.ToString().Length; }
        finally { Note("finally"); }
    }

    static int Filtered(int d, bool answer)
    {
        try
        {
            try { return d + Boom(d); }
            catch (InvalidOperationException) when (Filter("inner", answer)) { Note("inner catch"); return d + Math.Abs(-1); }
            finally { Note("finally"); }
        }
        catch (InvalidOperationException e) when (Filter("outer", true)) { Note("outer catch " + e.Message); return d + Math.Abs(-2); }
    }

    static int FilterThrows(int d)
    {
        try { return d + Boom(d); }
        catch (InvalidOperationException) when (d + Boom(d + 1) == 0) { return -1; }
        catch (InvalidOperationException e) { Note("next " + e.Message); return d + Math.Abs(-3); }
    }

    static int Nested(int d)
    {
        try
        {
            int r = d;
            try
            {
                r += d * Outer(d, Inner(d, r));
            }
            finally { Note("middle"); Collect(); }
            return r;
        }
        finally { Note("outer"); Collect(); }
    }
    static int Inner(int a, int b) => a - b;
    static int Outer(int a, int b)
    {
        try
        {
            try { return a + (b + Boom(a)); }
            finally { Note("callee inner"); }
        }
        finally { Note("callee outer"); }
    }

    static int Lexical(int d)
    {
        try
        {
            try
            {
                try { return d + (d + Boom(d)); }
                finally { Note("1"); }
            }
            finally { Note("2"); }
        }
        finally { Note("3"); }
    }

    static string References(Node node)
    {
        try { return string.Concat(new Node("a" + node.Name).Name, "b" + node.Name, Combine(new Node("c"), node, Boom(1))); }
        finally { Collect(); Note("finally " + node.Name); }
    }
    static string Combine(Node a, Node b, int c) => a.Name + b.Name + c;

    static string Structs(Triple t)
    {
        try { return Show(t, new Triple { A = 1, B = "x", C = 2 }, 1.5, 7L, Boom(2)); }
        finally { Collect(); Note(Show(t, t, 2.5, 8L, 3)); }
    }
    static string Show(Triple a, Triple b, double d, long l, int i) => a.A + a.B + a.C + b.B + (d * 2) + l + i;

    static int Byrefs(int d, int[] array)
    {
        int local = d;
        try { return Write(ref local, ref array[1], out d, Boom(d)); }
        finally { Collect(); Write(ref local, ref array[1], out d, 5); Note(local + " " + array[1] + " " + d); }
    }
    static int Write(ref int a, ref int b, out int c, int v) { a += v; b += v; c = v; return a; }

    static int Compound(int d, int[] array)
    {
        try { array[1] += Boom(d); return 0; }
        finally { Collect(); array[1] += Math.Abs(-4); Note("array " + array[1]); }
    }

    static int ThrowInsideFinally(int d)
    {
        try { return d + Boom(d); }
        finally
        {
            try { Note((d + Boom(d + 1)).ToString()); }
            catch (InvalidOperationException e) { Note("in finally " + e.Message); }
            finally { Note("finally in finally"); }
            Note("end");
        }
    }

    static int Replaced(int d)
    {
        try { return d + Boom(d); }
        finally { Note("replacing"); Note((d + Boom(d + 1)).ToString()); }
    }

    static int Rethrow(int d)
    {
        try
        {
            try { return d + Boom(d); }
            catch (InvalidOperationException e) { Note("catch " + e.Message); Collect(); if (d > 0) throw; return 0; }
            finally { Note("inner"); }
        }
        finally { Note("outer"); }
    }

    static int ThrowInCatch(int d)
    {
        try
        {
            try { return d + Boom(d); }
            catch (InvalidOperationException e) { return d + Fail(e); }
            finally { Note("inner"); }
        }
        finally { Note("outer"); }
    }
    static int Fail(Exception e) => throw new InvalidOperationException("wrapped", e);

    // The interpreter itself raises these, without a callee.
    static int Implicit(int d, int zero, int[] array, Node node)
    {
        int r = 0;
        try { try { r = d + (d / zero); } finally { Note("div"); } } catch (DivideByZeroException) { r += Math.Abs(-1); }
        try { try { r = d + array[d + 100]; } finally { Note("index"); } } catch (IndexOutOfRangeException) { r += Math.Abs(-1); }
        try { try { r = d + node.Name.Length; } finally { Note("null"); } } catch (NullReferenceException) { r += Math.Abs(-1); }
        try { try { r = d + ((string)(object)array).Length; } finally { Note("cast"); } } catch (InvalidCastException) { r += Math.Abs(-1); }
        return r;
    }

    static int Lock(object gate, int d) { lock (gate) { return d + Boom(d); } }

    sealed class Resource : IDisposable { public void Dispose() { Note("dispose"); } }
    static int Using(int d) { using (new Resource()) { return d + Boom(d); } }

    // The compiler guards MoveNext with a fault block that calls Dispose.
    static IEnumerable<int> Iterator(int d)
    {
        try
        {
            yield return d;
            yield return d + (d * Boom(d));
        }
        finally { Note("iterator finally"); }
    }
    static int Fault(int d) { int sum = 0; foreach (int i in Iterator(d)) sum += i; return sum; }

    static int Loop(int d)
    {
        int sum = 0;
        for (int i = 0; i < 50; i++)
        {
            try { try { sum += i + Boom(i); } finally { sum += Math.Max(1, i % 2); } }
            catch (InvalidOperationException) { sum += Math.Min(1, 5); }
        }
        return sum;
    }

    static class BadInit
    {
        public static int Value = Boom(6);
        public static int Get() => Value;
    }
    static int Initializer(int d)
    {
        try { return d + BadInit.Get(); }
        catch (TypeInitializationException e) { Note(e.InnerException.Message); return d + Math.Abs(-1); }
        finally { Note("finally"); }
    }

    static int Reflection(int d)
    {
        try { return d + (int)typeof(Program).GetMethod("Public")!.Invoke(null, new object[] { d }); }
        finally { Collect(); Note("finally"); }
    }
    public static int Public(int d) => Boom(d);

    static int Callback(int d)
    {
        try { return d + Array.ConvertAll(new[] { 1, 2 }, Boom).Length; }
        finally { Note("finally"); }
    }

    // `leave` also empties the stack. C# has no expression that needs it.
    static int Leave(int d)
    {
        var note = typeof(Program).GetMethod("PublicNote")!;
        var identity = typeof(Program).GetMethod("PublicIdentity")!;
        var method = new DynamicMethod("Leave", typeof(int), new[] { typeof(int) }, typeof(Program).Module);
        var il = method.GetILGenerator();
        var result = il.DeclareLocal(typeof(int));
        il.BeginExceptionBlock();
        il.Emit(OpCodes.Ldarg_0);
        il.Emit(OpCodes.Ldstr, "left behind");
        il.BeginFinallyBlock();
        il.Emit(OpCodes.Ldstr, "leave finally");
        il.Emit(OpCodes.Call, note);
        il.EndExceptionBlock();
        il.BeginExceptionBlock();
        il.Emit(OpCodes.Ldarg_0);
        il.Emit(OpCodes.Ldstr, "left behind");
        il.BeginCatchBlock(typeof(Exception));
        il.EndExceptionBlock();
        il.Emit(OpCodes.Ldarg_0);
        il.Emit(OpCodes.Call, identity);
        il.Emit(OpCodes.Ret);
        return ((Func<int, int>)method.CreateDelegate(typeof(Func<int, int>)))(d);
    }
    public static void PublicNote(string text) => Note(text);
    public static int PublicIdentity(int d) => d;

    static void Check(string name, Func<object> run, string expected)
    {
        Events.Clear();
        string result;
        try { result = "returned " + run(); }
        catch (Exception e) { result = "threw " + e.GetType().Name + " " + e.Message; }
        Events.Add(result);
        string actual = string.Join(", ", Events);
        Console.WriteLine(name + ": " + actual);
        if (actual != expected)
        {
            Console.WriteLine("  expected " + expected);
            _failures++;
        }
    }

    public static int Main()
    {
        const string Threw = "threw InvalidOperationException boom";
        Check("finally", () => Finally(1), "finally, " + Threw + "1");
        Check("empty stack", () => EmptyStack(1), "finally, " + Threw + "1");
        Check("several values, several frames", () => Several(1), "finally 4, " + Threw + "9");
        Check("catch", () => Catch(2), "catch boom2, returned 8");
        Check("catch then finally", () => CatchThenFinally(2), "catch boom2, finally, returned 3");
        Check("filter accepts", () => Filtered(2, true), "filter inner, inner catch, finally, returned 3");
        Check("filter declines", () => Filtered(2, false), "filter inner, filter outer, finally, outer catch boom2, returned 4");
        Check("filter throws", () => FilterThrows(2), "next boom2, returned 5");
        Check("nested frames", () => Nested(2), "callee inner, callee outer, middle, outer, " + Threw + "2");
        Check("nested regions", () => Lexical(2), "1, 2, 3, " + Threw + "2");
        Check("references", () => References(new Node("n")), "finally n, " + Threw + "1");
        Check("structs", () => Structs(new Triple { A = 4, B = "s", C = 5 }), "4s5s583, " + Threw + "2");
        Check("byrefs", () => Byrefs(2, new[] { 0, 10 }), "7 15 5, " + Threw + "2");
        Check("compound assignment", () => Compound(2, new[] { 0, 10 }), "array 14, " + Threw + "2");
        Check("throw inside finally", () => ThrowInsideFinally(2), "in finally boom3, finally in finally, end, " + Threw + "2");
        Check("replaced", () => Replaced(2), "replacing, " + Threw + "3");
        Check("rethrow", () => Rethrow(2), "catch boom2, inner, outer, " + Threw + "2");
        Check("throw in catch", () => ThrowInCatch(2), "inner, outer, threw InvalidOperationException wrapped");
        Check("implicit", () => Implicit(2, 0, new int[1], null), "div, index, null, cast, returned 4");
        Check("lock", () => Lock(new object(), 2), Threw + "2");
        Check("using", () => Using(2), "dispose, " + Threw + "2");
        Check("fault", () => Fault(2), "iterator finally, " + Threw + "2");
        Check("loop", () => Loop(2), "returned 100");
        Check("initializer", () => Initializer(2), "boom6, finally, returned 3");
        Check("reflection", () => Reflection(2), "finally, threw TargetInvocationException Exception has been thrown by the target of an invocation.");
        Check("callback", () => Callback(2), "finally, " + Threw + "1");
        Check("leave", () => Leave(2), "leave finally, returned 2");
        return _failures == 0 ? 42 : 1;
    }
}
