using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

// A caller that awaits with ConfigureAwait(false) leaves a context or scheduler that is current where
// its callee finishes, for a pool thread.
sealed class PumpContext : SynchronizationContext
{
    public int Posts;
    public override void Post(SendOrPostCallback d, object state)
    {
        Posts++;
        base.Post(_ =>
        {
            SetSynchronizationContext(this);
            d(state);
            SetSynchronizationContext(null);
        }, null);
    }
}

sealed class InlineScheduler : TaskScheduler
{
    protected override void QueueTask(Task task) => TryExecuteTask(task);
    protected override bool TryExecuteTaskInline(Task task, bool taskWasPreviouslyQueued) =>
        TryExecuteTask(task);
    protected override IEnumerable<Task> GetScheduledTasks() => Array.Empty<Task>();
}

struct OnNewThread : INotifyCompletion
{
    readonly Action _before;
    public OnNewThread(Action before) => _before = before;
    public OnNewThread GetAwaiter() => this;
    public bool IsCompleted => false;
    public void OnCompleted(Action continuation)
    {
        Action before = _before;
        new Thread(() => { before?.Invoke(); continuation(); }).Start();
    }
    public void GetResult() { }
}

static class Program
{
    static readonly AsyncLocal<string> Local = new AsyncLocal<string>();
    static readonly List<string> Lines = new();

    static void State(string where) => Lines.Add(where + ": " + Local.Value
        + ", " + (SynchronizationContext.Current?.GetType().Name ?? "none")
        + ", " + TaskScheduler.Current.GetType().Name.Replace("ThreadPoolTaskScheduler", "default")
        + (Thread.CurrentThread.IsThreadPoolThread ? ", pool" : ", other thread"));

    // The callee returns on a new thread, with `left` current.
    static async Task<object> Leaf(SynchronizationContext left)
    {
        Local.Value = "leaf";
        await new OnNewThread(null);
        SynchronizationContext.SetSynchronizationContext(left);
        State("leaf");
        return new object();
    }

    static async ValueTask<object> ValueLeaf(SynchronizationContext left, bool fails)
    {
        Local.Value = "leaf";
        await new OnNewThread(null);
        SynchronizationContext.SetSynchronizationContext(left);
        State("value leaf");
        if (fails) throw new InvalidOperationException("value leaf");
        return new object();
    }

    static async Task<bool> Contexts(SynchronizationContext own, SynchronizationContext left)
    {
        Local.Value = "caller";
        SynchronizationContext.SetSynchronizationContext(own);
        object first = await Leaf(left).ConfigureAwait(false);
        State("after leaf");
        SynchronizationContext.SetSynchronizationContext(own);
        object second = await ValueLeaf(left, false).ConfigureAwait(false);
        State("after value leaf");
        SynchronizationContext.SetSynchronizationContext(own);
        try { await ValueLeaf(left, true).ConfigureAwait(false); }
        catch (InvalidOperationException e) { State("caught " + e.Message); }
        SynchronizationContext.SetSynchronizationContext(own);
        await Leaf(left).ConfigureAwait(true);
        State("after leaf, captured");
        return first != second;
    }

    // Everything runs on the scheduler until a caller leaves it.
    static async Task<int> SchedulerLeaf()
    {
        await Task.Yield();
        State("leaf");
        return 1;
    }

    static async ValueTask<int> SchedulerMid()
    {
        int result = await SchedulerLeaf().ConfigureAwait(false);
        State("mid");
        return result + 1;
    }

    static async Task<int> SchedulerTop(bool captured)
    {
        int result = captured
            ? await SchedulerMid().ConfigureAwait(true)
            : await SchedulerMid().ConfigureAwait(false);
        State("top");
        return result + 1;
    }

    static bool Print(string name, bool passed)
    {
        Console.WriteLine(name + " " + passed);
        foreach (string line in Lines) Console.WriteLine("  " + line);
        Lines.Clear();
        return passed;
    }

    static int Main()
    {
        Local.Value = "main";
        var own = new PumpContext();
        var left = new PumpContext();
        bool ok = Print("none left", Contexts(own, null).Result);
        Console.WriteLine("  posts " + own.Posts);
        ok &= Print("own left", Contexts(own, own).Result);
        Console.WriteLine("  posts " + own.Posts);
        ok &= Print("other left", Contexts(own, left).Result);
        Console.WriteLine("  posts " + own.Posts + ", " + left.Posts);
        foreach (bool captured in new[] { false, true })
        {
            int result = Task.Factory.StartNew(() => SchedulerTop(captured), CancellationToken.None,
                TaskCreationOptions.None, new InlineScheduler()).Unwrap().Result;
            ok &= Print("scheduler, captured " + captured, result == 3);
        }
        return ok ? 42 : 1;
    }
}
