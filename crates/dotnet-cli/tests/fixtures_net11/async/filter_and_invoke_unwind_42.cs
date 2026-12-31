using System.Collections.Generic;
using System.Reflection;
using System.Threading;
using System.Threading.Tasks;

// Exceptions that leave a filter, or a native call whose target could not be initialized, inside
// runtime-async methods. The `finally` blocks around them run once.
static class Program
{
    static readonly List<string> Events = new List<string>();
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>(change =>
    {
        if (change.ThreadContextChanged) Note("local " + (change.CurrentValue ?? "null"));
    });
    static TaskCompletionSource _gate;
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);

    static async Task<int> Fail(int d) { await Task.CompletedTask; return Boom(d); }
    static async Task<int> FailLater(int d) { await _gate.Task; return Boom(d); }

    static async Task Direct()
    {
        try { await Fail(1); }
        catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static async Task AfterSuspension()
    {
        try { await FailLater(1); }
        catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static async Task AwaitInFinally()
    {
        try { await Fail(1); }
        catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        finally { await _gate.Task; Note("finally"); }
    }

    static async Task Frames()
    {
        try { await Direct(); }
        catch (Exception) when (Boom(3) == 0) { Note("wrong"); }
        finally { Note("outer"); }
    }

    // The filter calls a runtime-async method. The exception leaves that method's frame, whose
    // contexts are restored, before it leaves the filter.
    static async Task<bool> Changing()
    {
        Local.Value = "changed";
        try { await Task.CompletedTask; return Boom(4) == 0; }
        finally { Note("changing"); }
    }
    static bool Blocking() => Changing().GetAwaiter().GetResult();
    static async Task AsyncInFilter()
    {
        try { await Fail(1); }
        catch (Exception) when (Blocking()) { Note("wrong"); }
        finally { Note("finally"); }
    }

    static async Task Using()
    {
        await using (new Resource())
        {
            try { await Fail(1); }
            catch (Exception) when (Boom(2) == 0) { Note("wrong"); }
        }
    }
    sealed class Resource : IAsyncDisposable
    {
        public async ValueTask DisposeAsync() { await Task.CompletedTask; Note("dispose"); }
    }

    class Bad<T>
    {
        static readonly int Value;
        static Bad() { Value = Boom(6); }
        public static async Task<int> Get() { await Task.CompletedTask; return Value; }
    }
    static async Task Invoke(Type type, BindingFlags flags)
    {
        try { await (Task<int>)type.GetMethod("Get")!.Invoke(null, flags, null, null, null)!; Note("wrong"); }
        finally { Note("finally"); }
    }
    static async Task InvokeCaught(Type type, BindingFlags flags)
    {
        try
        {
            try { await (Task<int>)type.GetMethod("Get")!.Invoke(null, flags, null, null, null)!; Note("wrong"); }
            finally { Note("inner"); }
        }
        catch (Exception e) { await _gate.Task; Note("caught " + e.GetType().Name); }
        finally { Note("outer"); }
    }

    static async Task Check(string name, Func<Task> run, string expected)
    {
        Events.Clear();
        _gate = new TaskCompletionSource();
        try
        {
            Task task = run();
            _gate.SetResult();
            await task;
            Note("returned");
        }
        catch (Exception e) { Note("threw " + e.GetType().Name + (e is InvalidOperationException ? " " + e.Message : "")); }
        string actual = string.Join(", ", Events);
        Console.WriteLine(name + ": " + actual);
        if (actual != expected)
        {
            Console.WriteLine("  expected " + expected);
            _failures++;
        }
    }

    static async Task<int> Main()
    {
        const string Threw = "threw InvalidOperationException boom1";
        const BindingFlags Raw = BindingFlags.DoNotWrapExceptions, Wrap = BindingFlags.Default;
        await Check("direct", Direct, "finally, " + Threw);
        await Check("after a suspension", AfterSuspension, "finally, " + Threw);
        await Check("await in finally", AwaitInFinally, "finally, " + Threw);
        await Check("frames", Frames, "finally, outer, " + Threw);
        await Check("async in filter", AsyncInFilter, "changing, local null, finally, " + Threw);
        await Check("using", Using, "dispose, " + Threw);
        await Check("invoke", () => Invoke(typeof(Bad<int>), Raw), "finally, threw TypeInitializationException");
        await Check("invoke, wrapped", () => Invoke(typeof(Bad<long>), Wrap), "finally, threw TargetInvocationException");
        await Check("invoke, caught", () => InvokeCaught(typeof(Bad<byte>), Raw), "inner, caught TypeInitializationException, outer, returned");
        return _failures == 0 ? 42 : 1;
    }
}
