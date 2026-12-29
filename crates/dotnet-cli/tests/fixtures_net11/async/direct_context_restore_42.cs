using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

#pragma warning disable CS1998 // The callees never suspend.

// A method that is awaited at once and never suspends runs on its caller's stack. Filters see
// what it changed; afterwards its execution and synchronization contexts are the caller's again.
sealed class NamedContext : SynchronizationContext
{
    public readonly string Name;
    public NamedContext(string name) => Name = name;
}

static class LateType
{
    public static readonly string Seen;
    static LateType()
    {
        Program.Log("initializer sees " + Program.Local.Value);
        Seen = Program.Local.Value;
    }
    public static async Task<string> First(string value)
    {
        Program.Local.Value = value;
        return Seen;
    }
}

static class Program
{
    public static readonly AsyncLocal<string> Local = new AsyncLocal<string>();
    static readonly AsyncLocal<int> Notified = new AsyncLocal<int>(Changed);
    static bool _throwInHandler;

    public static void Log(string text) => Console.WriteLine(text);

    static string SyncName => (SynchronizationContext.Current as NamedContext)?.Name ?? "none";

    // Runs while the runtime restores a context. What it does inside must not disturb the
    // return or the exception that is under way.
    static void Changed(AsyncLocalValueChangedArgs<int> change)
    {
        string text = change.PreviousValue + "->" + change.CurrentValue
            + (change.ThreadContextChanged ? " restored" : " set");
        if (_throwInHandler)
        {
            try
            {
                try { throw new FormatException("handler"); }
                finally { text += " finally"; }
            }
            catch (FormatException e) when (e.Message == "handler") { text += " caught"; }
        }
        Log("  notified " + text);
    }

    static async Task<int> SetsAll(string local, int notified, string sync)
    {
        Local.Value = local;
        Notified.Value = notified;
        SynchronizationContext.SetSynchronizationContext(new NamedContext(sync));
        return notified;
    }

    static async Task SetsAndThrows(string local, int notified, string sync, string trace)
    {
        Local.Value = local;
        Notified.Value = notified;
        SynchronizationContext.SetSynchronizationContext(new NamedContext(sync));
        try { throw new InvalidOperationException(trace); }
        finally { Log(trace + " callee finally sees " + Local.Value); }
    }

    static async ValueTask OnlySync(string sync) =>
        SynchronizationContext.SetSynchronizationContext(new NamedContext(sync));

    static async ValueTask<string> Unchanged() => Local.Value + "/" + SyncName;

    static bool Filter(string where)
    {
        Log(where + " filter sees " + Local.Value + " " + Notified.Value + " " + SyncName);
        return true;
    }

    static void State(string where) =>
        Log(where + ": " + Local.Value + " " + Notified.Value + " " + SyncName);

    static async Task Returns()
    {
        Local.Value = "caller";
        Notified.Value = 1;
        State("before");
        Log("result " + await SetsAll("callee", 7, "callee"));
        State("after a return");
        await OnlySync("callee");
        State("after only the synchronization context changed");
        Log("unchanged " + await Unchanged());
        _throwInHandler = true;
        Log("result " + await SetsAll("callee", 8, "callee"));
        _throwInHandler = false;
        State("after a return with a throwing handler");
    }

    static async Task Throws()
    {
        Local.Value = "caller";
        Notified.Value = 2;
        try
        {
            try { await SetsAndThrows("callee", 9, "callee", "one"); }
            finally { State("caller finally"); }
        }
        catch (InvalidOperationException) when (Filter("one"))
        {
            State("caller catch");
        }
        State("after a throw");

        _throwInHandler = true;
        try
        {
            try { await SetsAndThrows("callee", 10, "callee", "two"); }
            finally { State("caller finally"); }
        }
        catch (InvalidOperationException e) { State("caller catch " + e.Message); }
        _throwInHandler = false;

        // The exception leaves an async caller with no handler and is stored in its task.
        Task faulted = PassesThrough();
        State("after the call " + faulted.Status);
    }

    static async Task PassesThrough()
    {
        Local.Value = "middle";
        await SetsAndThrows("callee", 11, "callee", "three");
    }

    static async Task<string> CatchesInside(string where)
    {
        Local.Value = where;
        try { await SetsAndThrows("inside " + where, 12, "inside", where); return "no exception"; }
        catch (InvalidOperationException e) { return e.Message + " " + Local.Value; }
    }

    static async Task LetsThrough(string where)
    {
        Local.Value = where;
        try { await SetsAndThrows("through " + where, 13, "through", where); }
        finally { State(where + " finally"); }
    }

    static void LetsThroughNow(string where) => LetsThrough(where).GetAwaiter().GetResult();

    // While these filters run, the exception they judge is still being dispatched.
    static bool FilterThatCatches(string where)
    {
        Log("filter result " + CatchesInside(where).Result);
        State("in the filter");
        return true;
    }

    static bool FilterThatThrows(string where)
    {
        LetsThroughNow(where);
        return true;
    }

    static async Task NestedFilters()
    {
        Local.Value = "caller";
        Notified.Value = 3;
        try { await SetsAndThrows("callee", 14, "callee", "outer"); }
        catch (InvalidOperationException) when (FilterThatThrows("lost")) { Log("not reached"); }
        catch (InvalidOperationException) when (FilterThatCatches("nested")) { State("catch"); }
        State("after nested filters");
    }

    static async Task InsideFinally()
    {
        Local.Value = "caller";
        try
        {
            try { throw new FormatException(); }
            finally
            {
                // The await is after the handler in IL; the call below runs inside the handler.
                Log("finally " + CatchesInside("in finally").Result);
                State("in finally");
            }
        }
        catch (FormatException) { State("catch after finally"); }
    }

    static async Task Initializer()
    {
        Local.Value = "caller";
        Log("first " + await LateType.First("callee"));
        Log("second " + await LateType.First("callee"));
        State("after the initializer");
    }

    static async Task SuppressedFlow()
    {
        Local.Value = "caller";
        ExecutionContext.SuppressFlow();
        await SetsAll("callee", 15, "callee");
        Log("suppressed " + ExecutionContext.IsFlowSuppressed());
        State("after a suppressed call");
        ExecutionContext.RestoreFlow();
    }

    static int Main()
    {
        SynchronizationContext.SetSynchronizationContext(new NamedContext("main"));
        Local.Value = "main";
        var steps = new (string, Func<Task>)[]
        {
            ("returns", Returns), ("throws", Throws), ("nested filters", NestedFilters),
            ("inside finally", InsideFinally), ("initializer", Initializer),
            ("suppressed flow", SuppressedFlow),
        };
        bool ok = true;
        foreach (var (name, step) in steps)
        {
            Log("== " + name);
            Task task = step();
            State("back in main " + task.Status);
            ok &= task.IsCompletedSuccessfully && Local.Value == "main" && Notified.Value == 0
                && SyncName == "main";
        }
        return ok ? 42 : 1;
    }
}
