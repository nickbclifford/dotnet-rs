using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

// A filter runs while a `finally` of a runtime-async method is running, or calls runtime-async
// methods that suspend or change the contexts. The `finally` goes on when the filter has ended.
static class Program
{
    static readonly List<string> Events = new List<string>();

    // The handler leaves protected blocks of its own.
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>(change =>
    {
        if (!change.ThreadContextChanged) return;
        try { Boom(8); }
        catch (InvalidOperationException) { Note("local " + (change.CurrentValue ?? "null")); }
        finally { Note("local-finally"); }
    });
    static TaskCompletionSource _gate;
    static int _failures;

    static void Note(string text) => Events.Add(text);
    static int Boom(int d) => throw new InvalidOperationException("boom" + d);
    static async Task<int> Fail(int d) { await Task.CompletedTask; return Boom(d); }

    // ---- What a filter does.

    static bool Cleanup()
    {
        try { Note("f"); return true; }
        finally { Note("f-finally"); }
    }

    static async Task<bool> Completes()
    {
        try { await Task.CompletedTask; await Fail(71); }
        catch (InvalidOperationException e) { Note("f-catch " + e.Message); }
        finally { Note("f-finally"); }
        return true;
    }
    static bool CallsAsync() => Completes().GetAwaiter().GetResult();

    // Suspends while the frames that the filter suspended have a running `finally`.
    static async Task<bool> Suspends(Task gate)
    {
        try { await Awaits(gate); return true; }
        finally { Note("f-resumed"); }
    }
    static async Task Awaits(Task gate) { await gate; Note("f-awaited"); }
    static bool CallsSuspending()
    {
        var gate = new TaskCompletionSource();
        Task<bool> task = Suspends(gate.Task);
        Note("f-completed " + task.IsCompleted);
        gate.SetResult();
        return task.GetAwaiter().GetResult();
    }

    // Leaving this method restores the contexts, which calls the handler of `Local`.
    static async Task<bool> Changes(bool fail)
    {
        Local.Value = "changed";
        try { await Task.CompletedTask; if (fail) Boom(72); return true; }
        finally { Note("f-changed"); }
    }
    static bool CallsChanging() => Changes(false).GetAwaiter().GetResult();
    static bool CallsThrowing() => Changes(true).GetAwaiter().GetResult();

    // ---- Where the filter runs.

    static async Task FinallyAfterLeave(Func<bool> filter)
    {
        try { await Task.CompletedTask; }
        finally
        {
            try { await Fail(1); }
            catch (Exception e) when (filter()) { Note("handled " + e.Message); }
            Note("end");
        }
    }

    static async Task FinallyOfException(Func<bool> filter)
    {
        try { await Fail(1); }
        finally
        {
            try { await Fail(2); }
            catch (Exception e) when (filter()) { Note("handled " + e.Message); }
            await _gate.Task;
            Note("end");
        }
    }

    static async Task AfterSuspension(Func<bool> filter)
    {
        try { await _gate.Task; Boom(1); }
        finally
        {
            try { Boom(2); }
            catch (Exception e) when (filter()) { Note("handled " + e.Message); }
            Note("end");
        }
    }

    static async Task ThrowsInFinally()
    {
        try { Boom(1); }
        finally { SynchronousFinally(); await Task.CompletedTask; }
    }
    static void SynchronousFinally()
    {
        try
        {
            try { Boom(3); }
            finally { Boom(2); }
        }
        finally { Note("deep"); }
    }
    static async Task Suspended(Func<bool> filter)
    {
        try { await ThrowsInFinally(); }
        catch (Exception e) when (filter()) { Note("handled " + e.Message); }
        finally { Note("end"); }
    }

    // No runtime-async frame is below the filter, only a `finally` of a normal method above it.
    static void SuspendedSynchronous(Func<bool> filter)
    {
        try { SynchronousFinally(); }
        catch (Exception e) when (filter()) { Note("handled " + e.Message); }
        finally { Note("end"); }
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
        catch (InvalidOperationException e) { Note("threw " + e.Message); }
        string actual = string.Join(", ", Events);
        Console.WriteLine(name + ": " + actual);
        if (actual != expected)
        {
            Console.WriteLine("  expected " + expected);
            _failures++;
        }
    }

    // `*` stands for the events of the filter. It runs twice when a `finally` replaces the exception.
    static async Task CheckAll(string name, Func<Func<bool>, Task> place, string accepted, string declined)
    {
        await Check(name + " / cleanup", () => place(Cleanup), accepted.Replace("*", "f, f-finally"));
        await Check(name + " / async", () => place(CallsAsync), accepted.Replace("*", "f-catch boom71, f-finally"));
        await Check(name + " / suspending", () => place(CallsSuspending),
            accepted.Replace("*", "f-completed False, f-awaited, f-resumed"));
        await Check(name + " / changing", () => place(CallsChanging),
            accepted.Replace("*", "f-changed, local null, local-finally"));
        await Check(name + " / throwing", () => place(CallsThrowing),
            declined.Replace("*", "f-changed, local null, local-finally"));
    }

    static async Task<int> Main()
    {
        await CheckAll("finally after leave", FinallyAfterLeave, "*, handled boom1, end, returned", "*, threw boom1");
        await CheckAll("finally of exception", FinallyOfException, "*, handled boom2, end, threw boom1", "*, threw boom2");
        await CheckAll("after suspension", AfterSuspension, "*, handled boom2, end, threw boom1", "*, threw boom2");
        await CheckAll("suspended", Suspended, "*, *, deep, handled boom2, end, returned", "*, *, deep, end, threw boom2");
        await CheckAll("suspended synchronous", filter => { SuspendedSynchronous(filter); return Task.CompletedTask; },
            "*, *, deep, handled boom2, end, returned", "*, *, deep, end, threw boom2");
        return _failures == 0 ? 42 : 1;
    }
}
