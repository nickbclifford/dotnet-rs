using System;
using System.Collections.Generic;
using System.Reflection;
using System.Runtime.CompilerServices;

// A native method (MethodInfo.Invoke and its relatives) that lets an exception through is over
// before a handler of its caller starts, also if the exception comes from the initializer that ran
// before the target. Each case needs a type of its own, because an initializer runs once.
public class Program
{
    static readonly List<string> Events = new List<string>();
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static bool Noted(string name, bool answer) { Note("filter " + name); return answer; }
    public static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static string Text(Exception e)
    {
        string text = e.GetType().Name + (e is InvalidOperationException ? " " + e.Message : "");
        return e.InnerException == null ? text : text + " < " + Text(e.InnerException);
    }

    class Bad<T>
    {
        static readonly int Value;
        static Bad() { Note("cctor"); Value = Boom(6); }
        public Bad() { Note("constructor"); }
        public Bad(int d) { Note("constructor " + d); }
        public static int Get() => Value;
        public static int Add(int d) => Value + d;
    }
    class A { } class B { } class C { } class D { } class E { } class F { } class G { } class H { }
    class I { } class J { } class K { } class L { } class M { } class N { } class O { } class P { }

    const BindingFlags Raw = BindingFlags.DoNotWrapExceptions;

    static object Invoke<T>(BindingFlags flags) =>
        typeof(Bad<T>).GetMethod("Get")!.Invoke(null, flags, null, null, null);

    static void InFinally(MethodInfo method, BindingFlags flags)
    {
        try { method.Invoke(null, flags, null, null, null); Note("wrong"); }
        finally { Note("finally"); }
    }
    static MethodInfo Get<T>() => typeof(Bad<T>).GetMethod("Get")!;

    static void InCatch(MethodInfo method, BindingFlags flags)
    {
        try { method.Invoke(null, flags, null, null, null); Note("wrong"); }
        catch (Exception e) { Note("caught " + Text(e)); }
    }

    static void InCatchAndFinally(MethodInfo method, BindingFlags flags)
    {
        try
        {
            try { method.Invoke(null, flags, null, null, null); Note("wrong"); }
            finally { Note("inner"); GC.Collect(); }
        }
        catch (Exception e) when (Noted("no", false)) { Note("wrong " + Text(e)); }
        catch (Exception e) when (Noted("yes", true)) { Note("caught " + Text(e)); }
        finally { Note("outer"); }
    }

    static int Operands(MethodInfo method, int d)
    {
        try { return d + (d * (int)method.Invoke(null, Raw, null, new object[] { d }, null)!); }
        finally { Note("finally " + Math.Max(d, 3)); }
    }

    // The handler calls the same native method again.
    static void InvokeInFinally(MethodInfo method)
    {
        try { method.Invoke(null, Raw, null, null, null); Note("wrong"); }
        finally
        {
            try { method.Invoke(null, Raw, null, null, null); Note("wrong"); }
            catch (Exception e) { Note("again " + Text(e)); }
            finally { Note("inner"); }
            typeof(Program).GetMethod("PublicNote")!.Invoke(null, Raw, null, new object[] { "end" }, null);
        }
    }
    public static void PublicNote(string text) => Note(text);

    static void Construct(ConstructorInfo constructor, BindingFlags flags, params object[] arguments)
    {
        try { constructor.Invoke(flags, null, arguments, null); Note("wrong"); }
        finally { Note("finally"); }
    }

    static void Activate(Type type, BindingFlags flags)
    {
        const BindingFlags Public = BindingFlags.Instance | BindingFlags.Public;
        try { Activator.CreateInstance(type, Public | flags, null, new object[] { 3 }, null); Note("wrong"); }
        finally { Note("finally"); }
    }

    static void Delegate(Func<int> function)
    {
        try { function(); Note("wrong"); }
        finally { Note("finally"); }
    }

    static void DynamicInvoke(Delegate function)
    {
        try { function.DynamicInvoke(); Note("wrong"); }
        finally { Note("finally"); }
    }

    static void RunConstructor(Type type)
    {
        try { RuntimeHelpers.RunClassConstructor(type.TypeHandle); Note("wrong"); }
        finally { Note("finally"); }
    }

    static bool ThrowingFilter(MethodInfo method)
    {
        try { return (int)method.Invoke(null, Raw, null, null, null)! == 0; }
        finally { Note("in filter"); }
    }
    static void InFilter(MethodInfo method)
    {
        try { Boom(1); }
        catch (Exception) when (ThrowingFilter(method)) { Note("wrong"); }
        catch (Exception) when ((int)method.Invoke(null, Raw, null, null, null)! == 0) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static IEnumerable<int> Iterator(MethodInfo method)
    {
        try
        {
            yield return 1;
            yield return (int)method.Invoke(null, Raw, null, null, null)!;
        }
        finally { Note("iterator finally"); }
    }
    static void Fault(MethodInfo method) { foreach (int i in Iterator(method)) Note("item " + i); }

    static void Lock(MethodInfo method, object gate)
    {
        try { lock (gate) { method.Invoke(null, Raw, null, null, null); Note("wrong"); } }
        finally { Note("held " + System.Threading.Monitor.IsEntered(gate)); }
    }

    static void Check(string name, Action run, string expected)
    {
        Events.Clear();
        try { run(); Note("returned"); }
        catch (Exception e) { Note("threw " + Text(e)); }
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
        const string Failed = "TypeInitializationException < InvalidOperationException boom6";
        const string Wrapped = "TargetInvocationException < " + Failed;
        const BindingFlags Wrap = BindingFlags.Default;
        var boom = typeof(Program).GetMethod("Boom")!;

        Check("finally", () => InFinally(Get<A>(), Raw), "cctor, finally, threw " + Failed);
        Check("finally, failed before", () => InFinally(Get<A>(), Raw), "finally, threw " + Failed);
        Check("finally, wrapped", () => InFinally(Get<B>(), Wrap), "cctor, finally, threw " + Wrapped);
        Check("catch", () => InCatch(Get<C>(), Raw), "cctor, caught " + Failed + ", returned");
        Check("catch, wrapped", () => InCatch(Get<D>(), Wrap), "cctor, caught " + Wrapped + ", returned");
        Check("catch and finally", () => InCatchAndFinally(Get<E>(), Raw),
            "cctor, filter no, filter yes, inner, caught " + Failed + ", outer, returned");
        Check("catch and finally, wrapped", () => InCatchAndFinally(Get<F>(), Wrap),
            "cctor, filter no, filter yes, inner, caught " + Wrapped + ", outer, returned");
        Check("operands", () => Operands(typeof(Bad<G>).GetMethod("Add")!, 2), "cctor, finally 3, threw " + Failed);
        Check("target throws", () => Operands(boom, 2), "finally 3, threw InvalidOperationException boom2");
        Check("invoke in finally", () => InvokeInFinally(Get<H>()),
            "cctor, again " + Failed + ", inner, end, threw " + Failed);
        Check("constructor", () => Construct(typeof(Bad<I>).GetConstructor(Type.EmptyTypes)!, Raw), "cctor, finally, threw " + Failed);
        Check("constructor, wrapped", () => Construct(typeof(Bad<J>).GetConstructor(new[] { typeof(int) })!, Wrap, 1),
            "cctor, finally, threw " + Wrapped);
        Check("activator", () => Activate(typeof(Bad<K>), Raw), "cctor, finally, threw " + Failed);
        Check("delegate", () => Delegate(Bad<L>.Get), "cctor, finally, threw " + Failed);
        Check("created delegate", () => Delegate(Get<M>().CreateDelegate<Func<int>>()), "cctor, finally, threw " + Failed);
        Check("multicast delegate", () => Delegate((Func<int>)(() => { Note("first"); return 1; }) + Bad<N>.Get + (() => Boom(9))),
            "first, cctor, finally, threw " + Failed);
        Check("dynamic invoke", () => DynamicInvoke((Func<int>)Bad<O>.Get), "cctor, finally, threw " + Wrapped);
        Check("run class constructor", () => RunConstructor(typeof(Bad<P>)), "cctor, finally, threw " + Failed);
        Check("filter", () => InFilter(Get<int>()), "cctor, in filter, finally, threw InvalidOperationException boom1");
        Check("fault", () => Fault(Get<long>()), "item 1, cctor, iterator finally, threw " + Failed);
        Check("lock", () => Lock(Get<byte>(), new object()), "cctor, held False, threw " + Failed);
        Check("one frame up", () => { try { Invoke<short>(Raw); } finally { Note("finally"); } }, "cctor, finally, threw " + Failed);
        return _failures == 0 ? 42 : 1;
    }
}
