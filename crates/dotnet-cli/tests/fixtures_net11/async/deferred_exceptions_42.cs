using System.Collections.Generic;
using System.Diagnostics;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.ExceptionServices;
using System.Threading;
using System.Threading.Tasks;

#pragma warning disable CS1998 // The methods throw before they could suspend.

// Calls whose task something other than an await sees, of methods that throw without suspending.
// The exception ends at the call: no handler or filter of the caller sees it, and an unwind,
// filter or AsyncLocal handler that made the call goes on.
class FailingType
{
    static FailingType() => throw new FormatException("initializer");
    public static async Task<int> Call() => 1;
}

class Instance
{
    public async Task<int> Call() => 1;
}

sealed class NamedContext(string name) : SynchronizationContext
{
    public override string ToString() => name;
}

static class Program
{
    static bool _callInHandler;
    static readonly AsyncLocal<int> Local = new(Changed);

    static void Log(string text) => Console.WriteLine("  " + text);

    static string Context => SynchronizationContext.Current?.ToString() ?? "none";

    static void Changed(AsyncLocalValueChangedArgs<int> change)
    {
        Log($"{change.PreviousValue}->{change.CurrentValue}");
        if (!_callInHandler) return;
        _callInHandler = false;
        Log("handler " + Plain("from a handler").Status);
        try { throw new FormatException("own"); }
        catch (FormatException) { Log("handler caught its own"); }
    }

    static bool Filter(string text)
    {
        Log($"filter {text} sees {Local.Value} {Context}");
        return true;
    }

    static async Task Void(string message) => throw new InvalidOperationException(message);
    static async Task<int> Plain(string message) => throw new InvalidOperationException(message);
    static async ValueTask ValueVoid(string message) => throw new InvalidOperationException(message);
    static async ValueTask<int> ValueOf(string message) => throw new InvalidOperationException(message);

    static async Task<int> Changes(int value)
    {
        Local.Value = value;
        SynchronizationContext.SetSynchronizationContext(new NamedContext("callee"));
        try { throw new InvalidOperationException("changed " + value); }
        finally { Log($"finally sees {Local.Value} {Context}"); }
    }

    // A direct callee of a method that owes a task.
    static async Task<int> Nested(int value)
    {
        Local.Value = value;
        try { return await Changes(value + 1); }
        finally { Log($"outer finally sees {Local.Value} {Context}"); }
    }

    static async Task<int> Catches(int value)
    {
        try { return await Changes(value); }
        catch (InvalidOperationException e) when (Filter("own")) { Log("caught " + e.Message); }
        return value;
    }

    static async Task<int> Rethrows()
    {
        try { return await Plain("rethrown"); }
        catch (InvalidOperationException) { throw; }
    }

    static async Task<int> Replaces()
    {
        try { throw new FormatException("first"); }
        finally { throw new InvalidOperationException("second"); }
    }

    static async Task<int> FilterThrows()
    {
        try { throw new FormatException("kept"); }
        catch (FormatException) when (ThrowingFilter()) { return 1; }
    }

    static bool ThrowingFilter()
    {
        Log("in a filter " + Plain("in a filter").Status);
        throw new InvalidOperationException("from the filter");
    }

    static async Task<int> CallsInFinally()
    {
        try { return 3; }
        finally { Log("in a finally " + Changes(60).Status); }
    }

    static async Task CancelsVoid(CancellationToken token) => token.ThrowIfCancellationRequested();
    static async Task<int> Cancels(CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        throw new TaskCanceledException("no token");
    }
    static async ValueTask ValueCancelsVoid() => throw new OperationCanceledException("value");

    static async Task<int> Same(Exception exception) => throw exception;

    static async Task<int> Dispatches()
    {
        ExceptionDispatchInfo info = null;
        try { await Plain("dispatched"); }
        catch (InvalidOperationException e) { info = ExceptionDispatchInfo.Capture(e); }
        info.Throw();
        return 0;
    }

    static string Text(Exception e) =>
        new StackTrace(e, false).ToString().ReplaceLineEndings("\n").TrimEnd();

    static void Show(string name, Task task)
    {
        Exception e = task.Exception?.InnerException;
        Console.WriteLine($"{name}: {task.Status} {e?.GetType().Name} {e?.Message}, "
            + $"local {Local.Value}, context {Context}");
        if (e == null) return;
        Console.WriteLine(task.GetType().Name + " " + task.Exception.InnerExceptions.Count
            + " " + e.TargetSite.Name);
        Console.WriteLine(Text(e));
    }

    static void Call(string name, Func<Task> call)
    {
        Task task;
        try { task = call(); }
        catch (Exception e) when (Filter(name)) { Log("thrown " + e.GetType().Name); return; }
        finally { Log("caller finally"); }
        Show(name, task);
    }

    static string Thrown(Task task)
    {
        try { task.GetAwaiter().GetResult(); return "nothing"; }
        catch (Exception e) { return e.GetType().Name + " " + e.Message + "\n" + Text(e); }
    }

    static void Handlers()
    {
        Call("changes", () => Changes(2));
        Call("nested", () => Nested(3));
        Call("catches", () => Catches(5));
        Call("rethrows", Rethrows);
        Call("replaces", Replaces);
        Call("filter throws", FilterThrows);
        Call("calls in finally", CallsInFinally);
        try
        {
            try { throw new FormatException("outer"); }
            finally { Show("in a running finally", Changes(6)); }
        }
        catch (FormatException e) when (Plain("in a filter").IsFaulted)
        {
            Show("in a catch", Plain("in a catch"));
            Log("caught " + e.Message);
        }
        _callInHandler = true;
        Show("handler", Changes(7));
        _callInHandler = true;
        Show("handler, nested", Nested(8));
    }

    static void Kinds()
    {
        Show("void", Void("void"));
        Show("int", Plain("int"));
        Show("value void", ValueVoid("value void").AsTask());
        ValueTask<int> value = ValueOf("value int");
        Console.WriteLine($"{value.IsFaulted} {value.IsCompleted} {value.IsCanceled}");
        Show("value int", value.AsTask());
    }

    static void Cancellation()
    {
        var source = new CancellationTokenSource();
        source.Cancel();
        foreach (Task task in new[] {
            CancelsVoid(source.Token), Cancels(source.Token), Cancels(default),
            ValueCancelsVoid().AsTask() })
        {
            string own = "none";
            try { task.GetAwaiter().GetResult(); }
            catch (OperationCanceledException e)
            {
                own = $"{e.GetType().Name} {e.CancellationToken == source.Token}";
                if (e.CancellationToken == default) own += " " + e.Message;
            }
            Console.WriteLine($"{task.Status} {task.Exception == null} {own}");
        }
    }

    static void Traces()
    {
        Task<int> task = Nested(9);
        Console.WriteLine(Text(task.Exception.InnerException));
        Console.WriteLine(Thrown(task));
        Console.WriteLine(Thrown(task));
        Console.WriteLine(Thrown(Dispatches()));
        var shared = new InvalidOperationException("shared");
        Same(shared);
        Console.WriteLine(ReferenceEquals(Same(shared).Exception.InnerException, shared)
            + "\n" + Text(shared));
    }

    static void Callers()
    {
        for (int i = 0; i < 2; i++) Call("initializer", FailingType.Call);
        Instance none = null;
        Call("null", () => none.Call());
        MethodInfo method = typeof(Program).GetMethod(nameof(Changes),
            BindingFlags.NonPublic | BindingFlags.Static);
        Show("reflection", (Task)method.Invoke(null, new object[] { 10 }));
        Func<string, Task<int>> each = Plain;
        each += Plain;
        Show("multicast", each("multicast"));
        Show("all", Task.WhenAll(Plain("a"), Changes(11), Task.FromResult(1)));
        object gate = new();
        lock (gate) Log("locked " + Plain("locked").Status);
        Log("still locked " + Monitor.IsEntered(gate));
    }

    static int Main()
    {
        SynchronizationContext.SetSynchronizationContext(new NamedContext("main"));
        Local.Value = 1;
        Kinds();
        Handlers();
        Cancellation();
        Traces();
        Callers();
        return 42;
    }
}
