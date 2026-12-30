using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

// Suspended chains whose callers await with ConfigureAwait(bool). A caller that said `false` goes on
// where its callee finished if no context or scheduler is current there, whatever it had before. The
// places where one is current need a thread pool: see pool/configure_await_leaves_context_42.cs.
sealed class NamedContext : SynchronizationContext
{
    public readonly string Name;
    readonly Queue<(SendOrPostCallback, object)> _posted = new();
    static readonly List<NamedContext> All = new();

    public NamedContext(string name)
    {
        Name = name;
        All.Add(this);
    }

    public override void Post(SendOrPostCallback d, object state)
    {
        Program.Log("  post to " + Name);
        _posted.Enqueue((d, state));
    }

    public static void Drain()
    {
        while (All.FirstOrDefault(context => context._posted.Count > 0) is { } context)
        {
            var (callback, state) = context._posted.Dequeue();
            Program.Log("  run on " + context.Name);
            SynchronizationContext before = Current;
            // The callback does not find the context current, so that a caller which can go on
            // anywhere does.
            SetSynchronizationContext(null);
            callback(state);
            SetSynchronizationContext(before);
        }
    }
}

sealed class QueueScheduler : TaskScheduler
{
    readonly Queue<Task> _tasks = new();

    protected override void QueueTask(Task task)
    {
        Program.Log("  queued");
        _tasks.Enqueue(task);
    }

    protected override bool TryExecuteTaskInline(Task task, bool taskWasPreviouslyQueued)
    {
        Program.Log("  asked to inline");
        return false;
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
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();
    static readonly AsyncLocal<int> Notified = new AsyncLocal<int>(change =>
        Log("  notified " + change.PreviousValue + "->" + change.CurrentValue));

    static TaskCompletionSource _gate;

    public static void Log(string text) => Console.WriteLine(text);

    static void State(string where) => Log("  " + where + ": " + Local.Value
        + ", " + ((SynchronizationContext.Current as NamedContext)?.Name ?? "none")
        + (TaskScheduler.Current == TaskScheduler.Default ? "" : ", scheduler")
        + (ExecutionContext.IsFlowSuppressed() ? ", suppressed" : ""));

    // Each method has a context of its own when it awaits.

    static async ValueTask<int> Leaf(SynchronizationContext own, bool fails)
    {
        SynchronizationContext.SetSynchronizationContext(own);
        Local.Value = "leaf";
        Notified.Value = 3;
        await _gate.Task.ConfigureAwait(false);
        State("leaf resumed");
        Notified.Value = 103;
        if (fails) throw new InvalidOperationException("leaf");
        return 1;
    }

    static async Task<int> MidAnywhere(SynchronizationContext own, SynchronizationContext leaf, bool fails)
    {
        SynchronizationContext.SetSynchronizationContext(own);
        Local.Value = "mid";
        Notified.Value = 2;
        int result = await Leaf(leaf, fails).ConfigureAwait(false);
        State("mid resumed");
        return result + 1;
    }

    static async ValueTask<int> MidCaptured(SynchronizationContext own, SynchronizationContext leaf, bool fails)
    {
        SynchronizationContext.SetSynchronizationContext(own);
        Local.Value = "mid";
        int result = await Leaf(leaf, fails).ConfigureAwait(true);
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> Top(NamedContext mid, NamedContext leaf, bool midAnywhere, bool anywhere, bool fails)
    {
        Local.Value = "top";
        Notified.Value = 1;
        int result = 0;
        try
        {
            if (midAnywhere && anywhere) result = await MidAnywhere(mid, leaf, fails).ConfigureAwait(false);
            else if (midAnywhere) result = await MidAnywhere(mid, leaf, fails).ConfigureAwait(true);
            else if (anywhere) result = await MidCaptured(mid, leaf, fails).ConfigureAwait(false);
            else result = await MidCaptured(mid, leaf, fails).ConfigureAwait(true);
        }
        catch (InvalidOperationException e) { State("top caught " + e.Message); }
        State("top resumed");
        return result;
    }

    // One chain after another from the same caller, which gets back to its context in between only
    // where it asks for it.
    static async Task<int> Repeated(NamedContext own)
    {
        SynchronizationContext.SetSynchronizationContext(own);
        int sum = 0;
        for (int i = 0; i < 2; i++)
        {
            ValueTask<int> task = Leaf(null, false);
            int result = await task.ConfigureAwait(true);
            State("captured");
            sum += result + task.Result * 100;
            SynchronizationContext.SetSynchronizationContext(own);
            _gate = new TaskCompletionSource();
            Opened.Add(_gate);
            sum += await Leaf(null, false).ConfigureAwait(false) * 10;
            State("anywhere");
            SynchronizationContext.SetSynchronizationContext(own);
        }
        return sum;
    }
    static readonly List<TaskCompletionSource> Opened = new();

    // Task schedulers.

    static async Task<int> SchedulerLeaf()
    {
        await _gate.Task.ConfigureAwait(false);
        State("leaf resumed");
        return 1;
    }

    static async ValueTask<int> SchedulerMid()
    {
        int result = await SchedulerLeaf().ConfigureAwait(false);
        State("mid resumed");
        return result + 1;
    }

    static async Task<int> SchedulerTop(bool anywhere)
    {
        State("top starts");
        int result = anywhere
            ? await SchedulerMid().ConfigureAwait(false)
            : await SchedulerMid().ConfigureAwait(true);
        State("top resumed");
        return result + 1;
    }

    static async Task<int> Suppressing()
    {
        Local.Value = "caller";
        ExecutionContext.SuppressFlow();
        int result = await SetsAndRestoresFlow().ConfigureAwait(false);
        State("caller resumed");
        return result;
    }

    static async ValueTask<int> SetsAndRestoresFlow()
    {
        Local.Value = "leaf";
        ExecutionContext.RestoreFlow();
        await _gate.Task.ConfigureAwait(false);
        State("leaf resumed");
        Local.Value = "leaf again";
        return 1;
    }

    static bool Run(string name, Func<Task<int>> start, SynchronizationContext starts, int expected,
        Action drain = null)
    {
        Log(name);
        _gate = new TaskCompletionSource();
        Local.Value = "main";
        SynchronizationContext.SetSynchronizationContext(starts);
        Task<int> task = start();
        State("main after the call");
        SynchronizationContext.SetSynchronizationContext(null);
        Local.Value = "opener";
        _gate.SetResult();
        State("main after the gate");
        drain?.Invoke();
        NamedContext.Drain();
        while (Opened.Count > 0)
        {
            TaskCompletionSource next = Opened[0];
            Opened.RemoveAt(0);
            next.SetResult();
            NamedContext.Drain();
        }
        if (!task.Wait(10000)) Log("  not completed");
        Log("  " + task.Result);
        return task.Result == expected;
    }

    static int Main()
    {
        var a = new NamedContext("A");
        var b = new NamedContext("B");
        var c = new NamedContext("C");
        bool ok = true;
        foreach (bool fails in new[] { false, true })
            foreach (bool midAnywhere in new[] { false, true })
                foreach (bool anywhere in new[] { false, true })
                    ok &= Run("fails " + fails + ", mid anywhere " + midAnywhere + ", top anywhere " + anywhere,
                        () => Top(b, c, midAnywhere, anywhere, fails), a, fails ? 0 : 2);
        ok &= Run("repeated", () => Repeated(b), a, 22);

        foreach (bool anywhere in new[] { false, true })
        {
            var scheduler = new QueueScheduler();
            ok &= Run("scheduler, top anywhere " + anywhere, () =>
            {
                var started = Task.Factory.StartNew(() => SchedulerTop(anywhere),
                    CancellationToken.None, TaskCreationOptions.None, scheduler);
                scheduler.Drain();
                return started.Unwrap();
            }, null, 3, scheduler.Drain);
        }

        ExecutionContext.Run(ExecutionContext.Capture(),
            _ => ok &= Run("suppressed", Suppressing, null, 1), null);
        return ok ? 42 : 1;
    }
}
