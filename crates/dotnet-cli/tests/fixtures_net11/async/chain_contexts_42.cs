using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

// Where each caller of a suspended chain goes on, and which contexts it sees there. The gate is
// opened by Main with contexts of its own, so that a caller that needs another place shows it.
sealed class NamedContext : SynchronizationContext
{
    public readonly string Name;
    readonly bool _installs;
    readonly Queue<(SendOrPostCallback, object)> _posted = new();
    static readonly List<NamedContext> All = new();

    // `installs`: whether the context is current while it runs a callback.
    public NamedContext(string name, bool installs = true)
    {
        Name = name;
        _installs = installs;
        All.Add(this);
    }

    public override void Post(SendOrPostCallback d, object state)
    {
        Program.Log("  post to " + Name + " with " + Program.Local.Value);
        _posted.Enqueue((d, state));
    }

    public static void Drain()
    {
        while (All.FirstOrDefault(context => context._posted.Count > 0) is { } context)
        {
            var (callback, state) = context._posted.Dequeue();
            Program.Log("  run on " + context.Name);
            SynchronizationContext before = Current;
            if (context._installs) SetSynchronizationContext(context);
            callback(state);
            SetSynchronizationContext(before);
        }
    }
}

sealed class QueueScheduler : TaskScheduler
{
    readonly Queue<Task> _tasks = new();
    readonly bool _inline;
    public QueueScheduler(bool inline) => _inline = inline;

    protected override void QueueTask(Task task)
    {
        Program.Log("  queued");
        _tasks.Enqueue(task);
    }

    protected override bool TryExecuteTaskInline(Task task, bool taskWasPreviouslyQueued)
    {
        Program.Log("  asked to inline");
        return _inline && !taskWasPreviouslyQueued && TryExecuteTask(task);
    }

    protected override IEnumerable<Task> GetScheduledTasks() => _tasks;

    public void Drain()
    {
        while (_tasks.TryDequeue(out Task task))
        {
            Program.Log("  dequeued");
            TryExecuteTask(task);
        }
    }
}

static class Program
{
    public static readonly AsyncLocal<string> Local = new AsyncLocal<string>();
    static readonly AsyncLocal<int> Notified = new AsyncLocal<int>(change => Log("  notified "
        + change.PreviousValue + "->" + change.CurrentValue
        + (change.ThreadContextChanged ? " restored" : " set")));

    static TaskCompletionSource _gate;

    public static void Log(string text) => Console.WriteLine(text);

    static string Sync => SynchronizationContext.Current switch
    {
        NamedContext named => named.Name,
        null => "none",
        var other => other.GetType().Name,
    };

    static void State(string where) => Log("  " + where + ": " + Local.Value + ", " + Sync
        + (TaskScheduler.Current == TaskScheduler.Default ? "" : ", scheduler")
        + (ExecutionContext.IsFlowSuppressed() ? ", suppressed" : ""));

    // Values and notifications.

    static async Task<int> SetsLeaf()
    {
        Local.Value = "leaf";
        Notified.Value = 7;
        await _gate.Task;
        State("leaf resumed");
        Local.Value = "leaf again";
        Notified.Value = 107;
        return 1;
    }

    static async ValueTask<int> SetsMid()
    {
        Local.Value = "mid";
        Notified.Value = 3;
        int result = await SetsLeaf();
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> SetsTop()
    {
        Local.Value = "top";
        Notified.Value = 1;
        int result = await SetsMid();
        State("top resumed");
        result += await SetsQuietly();
        State("top after another call");
        return result;
    }

    static async Task<int> SetsQuietly()
    {
        Local.Value = "quiet";
        Notified.Value = 9;
        return 1;
    }

    // Synchronization contexts. Each method installs `inner` before it awaits.

    static async Task<int> SyncLeaf(SynchronizationContext inner, bool configured, bool fails)
    {
        SynchronizationContext.SetSynchronizationContext(inner);
        Local.Value = "leaf";
        if (configured) await _gate.Task.ConfigureAwait(false);
        else await _gate.Task;
        State("leaf resumed");
        if (fails) throw new InvalidOperationException("leaf");
        return 1;
    }

    static async Task<int> SyncMid(
        SynchronizationContext own, SynchronizationContext inner, bool configured, bool fails)
    {
        SynchronizationContext.SetSynchronizationContext(own);
        Local.Value = "mid";
        int result = await SyncLeaf(inner, configured, fails);
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> SyncTop(
        SynchronizationContext mid, SynchronizationContext inner, bool configured, bool fails)
    {
        Local.Value = "top";
        int result;
        try { result = await SyncMid(mid, inner, configured, fails); }
        catch (InvalidOperationException e) { State("top caught " + e.Message); result = -1; }
        State("top resumed");
        return result;
    }

    // A caller whose callee changes the context after it was resumed.
    static async Task<int> LeavesOther(SynchronizationContext other)
    {
        await _gate.Task;
        SynchronizationContext.SetSynchronizationContext(other);
        return 5;
    }

    static async Task<int> AfterOther(SynchronizationContext other)
    {
        int result = await LeavesOther(other);
        State("caller resumed");
        return result;
    }

    // Task schedulers.

    static async Task<int> SchedulerLeaf(bool configured)
    {
        State("leaf starts");
        if (configured) await _gate.Task.ConfigureAwait(false);
        else await _gate.Task;
        State("leaf resumed");
        return 1;
    }

    static async Task<int> SchedulerMid(bool configured)
    {
        int result = await SchedulerLeaf(configured);
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> SchedulerTop(bool configured)
    {
        int result = await SchedulerMid(configured);
        State("top resumed");
        return result + 1;
    }

    // Suppressed flow.

    static async Task<int> SuppressingLeaf()
    {
        Local.Value = "leaf";
        ExecutionContext.SuppressFlow();
        await _gate.Task;
        State("leaf resumed");
        Local.Value = "leaf again";
        return 1;
    }

    static async Task<int> SuppressedMid()
    {
        Local.Value = "mid";
        ExecutionContext.SuppressFlow();
        int result = await SetsLocalLeaf();
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> SetsLocalLeaf()
    {
        Local.Value = "leaf";
        ExecutionContext.RestoreFlow();
        await _gate.Task;
        State("leaf resumed");
        Local.Value = "leaf again";
        return 1;
    }

    static async Task<int> SuppressTop(bool leaf)
    {
        Local.Value = "top";
        int result = leaf ? await SuppressingLeaf() : 0;
        if (!leaf) result = await SuppressedMid();
        State("top resumed");
        return result;
    }

    static bool Run(string name, Func<Task<int>> start, SynchronizationContext starts,
        SynchronizationContext opens, int expected, Action drain = null)
    {
        Log(name);
        _gate = new TaskCompletionSource();
        Local.Value = "main";
        SynchronizationContext.SetSynchronizationContext(starts);
        Task<int> task = start();
        State("main after the call");
        Local.Value = "opener";
        SynchronizationContext.SetSynchronizationContext(opens);
        _gate.SetResult();
        State("main after the gate");
        SynchronizationContext.SetSynchronizationContext(null);
        drain?.Invoke();
        NamedContext.Drain();
        if (!task.Wait(10000)) Log("  not completed");
        Log("  " + task.Result);
        return task.Result == expected;
    }

    static int Main()
    {
        bool ok = Run("values", SetsTop, null, null, 3);

        var a = new NamedContext("A");
        var b = new NamedContext("B");
        var c = new NamedContext("C");
        var plain = new SynchronizationContext();
        ok &= Run("one context", () => SyncTop(a, a, false, false), a, null, 2);
        ok &= Run("one context, opened on it", () => SyncTop(a, a, false, false), a, a, 2);
        ok &= Run("three contexts", () => SyncTop(b, c, false, false), a, null, 2);
        ok &= Run("three contexts, leaf anywhere", () => SyncTop(b, c, true, false), a, null, 2);
        ok &= Run("exception skips a context", () => SyncTop(b, c, true, true), a, null, -1);
        ok &= Run("exception skips the current one", () => SyncTop(b, a, false, true), a, null, -1);
        ok &= Run("base context counts as none", () => SyncTop(plain, plain, false, false), plain, null, 2);
        var bare = new NamedContext("bare", installs: false);
        ok &= Run("context that is not current in its callbacks",
            () => SyncTop(bare, bare, false, false), bare, null, 2);
        ok &= Run("callee leaves the caller's context", () => AfterOther(b), a, a, 5);
        ok &= Run("callee enters the caller's context", () => AfterOther(a), a, a, 5);

        foreach (bool inline in new[] { false, true })
        {
            foreach (bool configured in new[] { false, true })
            {
                var scheduler = new QueueScheduler(inline);
                ok &= Run("scheduler, inline " + inline + ", leaf anywhere " + configured,
                    () =>
                    {
                        var started = Task.Factory.StartNew(() => SchedulerTop(configured),
                            CancellationToken.None, TaskCreationOptions.None, scheduler);
                        scheduler.Drain();
                        return started.Unwrap();
                    }, null, null, 3, scheduler.Drain);
            }
        }

        ok &= Run("leaf suppresses", () => SuppressTop(true), null, null, 1);
        ExecutionContext.Run(ExecutionContext.Capture(),
            _ => ok &= Run("caller suppressed", () => SuppressTop(false), null, null, 2), null);
        return ok ? 42 : 1;
    }
}
