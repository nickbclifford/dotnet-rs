using System.Collections.Generic;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

// Calls whose task something other than an await sees, of methods that suspend: alone, with
// callees they await directly, and below another such call.
struct Pending : ICriticalNotifyCompletion
{
    static readonly Queue<Action> Continuations = new();

    public Pending GetAwaiter() => this;
    public bool IsCompleted => false;
    public void GetResult() { }
    public void OnCompleted(Action continuation) => Continuations.Enqueue(continuation);
    public void UnsafeOnCompleted(Action continuation) => Continuations.Enqueue(continuation);

    public static void Complete()
    {
        for (int count = Continuations.Count; count > 0; count--) Continuations.Dequeue()();
    }
}

// Completes while the continuation is being registered.
struct Inline : ICriticalNotifyCompletion
{
    public Inline GetAwaiter() => this;
    public bool IsCompleted => false;
    public void GetResult() { }
    public void OnCompleted(Action continuation) => continuation();
    public void UnsafeOnCompleted(Action continuation) => continuation();
}

sealed class NamedContext(string name) : SynchronizationContext
{
    public override string ToString() => name;
    public override void Post(SendOrPostCallback callback, object state)
    {
        Console.WriteLine("  post to " + name);
        callback(state);
    }
}

struct Counter
{
    public int Count;
    public async Task<int> Increment()
    {
        Count++;
        await new Pending();
        Count++;
        return Count;
    }
}

class Generic<T>
{
    public async Task<(T, U)> Pair<U>(T first, U second)
    {
        await new Pending();
        return (first, second);
    }
}

static class Program
{
    static readonly AsyncLocal<int> Local = new(change =>
        Log($"{change.PreviousValue}->{change.CurrentValue}"));

    static void Log(string text) => Console.WriteLine("  " + text);

    static string Context => SynchronizationContext.Current?.ToString() ?? "none";

    static async Task Void(int[] cell)
    {
        await new Pending();
        cell[0]++;
    }

    static async Task<int> Leaf(int value)
    {
        Local.Value = value;
        SynchronizationContext.SetSynchronizationContext(new NamedContext("leaf"));
        await new Pending();
        Log($"leaf sees {Local.Value} {Context}");
        return value;
    }

    static async ValueTask ValueVoid(int[] cell)
    {
        await new Pending();
        cell[0]++;
    }

    static async ValueTask<int> ValueLeaf(int value)
    {
        await new Pending();
        return value;
    }

    static async Task<int> Chain(int value)
    {
        Local.Value = value;
        int result = await Leaf(value + 1);
        Log($"chain sees {Local.Value} {Context}");
        return result + await ValueLeaf(100);
    }

    // Two calls that need a task, one below the other.
    static async Task<int> Stored(int value)
    {
        Local.Value = value;
        Task<int> inner = Chain(value + 1);
        Log($"stored sees {inner.Status} {Local.Value} {Context}");
        int before = Local.Value;
        return before + await inner;
    }

    static async Task<string> InTry(string text)
    {
        try
        {
            await new Pending();
            text += " resumed";
        }
        finally
        {
            Log("finally after " + text);
        }
        return text;
    }

    static async Task<string> InCatch()
    {
        try { throw new FormatException("caught"); }
        catch (FormatException e)
        {
            await new Pending();
            return e.Message + " " + await Leaf(30);
        }
        finally { await new Pending(); }
    }

    static async Task<int> ThrowsLate(int value)
    {
        Local.Value = value;
        try
        {
            await new Pending();
            throw new InvalidOperationException("late " + value);
        }
        finally { Log("late finally sees " + Local.Value); }
    }

    static async Task<int> PassesLate(int value) => await ThrowsLate(value) + 1;

    static async Task<int> ThrowsBefore(int value)
    {
        Task<int> pending = ThrowsLate(value);
        Pending.Complete();
        return await pending;
    }

    static async Task CancelsLate(CancellationToken token)
    {
        await new Pending();
        token.ThrowIfCancellationRequested();
    }

    static async Task<int> CompletesInline(int value)
    {
        Local.Value = value;
        await new Inline();
        Log("inline sees " + Local.Value);
        return value;
    }

    static async Task<int> Suppresses(int value)
    {
        Local.Value = value;
        ExecutionContext.SuppressFlow();
        await new Pending();
        Log("unflowed sees " + Local.Value);
        return value;
    }

    static async Task<int> Recurses(int depth)
    {
        if (depth == 0)
        {
            await new Pending();
            return 0;
        }
        Task<int> below = Recurses(depth - 1);
        GC.KeepAlive(below);
        return await below + 1;
    }

    static async Task<int> Collected(string text)
    {
        var kept = new List<string> { text + 1, text + 2 };
        GC.Collect();
        await new Pending();
        GC.Collect();
        kept.Add(await Echo(text + 3));
        return kept.Sum(item => item.Length);
    }

    static async ValueTask<string> Echo(string text)
    {
        await new Pending();
        return text;
    }

    static void Run(string name, Func<Task> call)
    {
        Console.WriteLine(name);
        Task task = call();
        Log($"returned {task.Status}, local {Local.Value}, context {Context}");
        while (!task.IsCompleted)
        {
            GC.Collect();
            Pending.Complete();
            Log($"completed, local {Local.Value}, context {Context}");
        }
        object result = task.IsCompletedSuccessfully
            ? task.GetType().GetProperty("Result")?.GetValue(task) ?? "no result"
            : task.Exception?.InnerException.Message;
        Log($"{task.Status} {(result?.ToString() == "System.Threading.Tasks.VoidTaskResult" ? "no result" : result)}");
    }

    static bool InFilter()
    {
        Task<int> task = Chain(40);
        Log("filter " + task.Status);
        Pending.Complete();
        Pending.Complete();
        Log("filter " + task.Result);
        return true;
    }

    static int Main()
    {
        SynchronizationContext.SetSynchronizationContext(new NamedContext("main"));
        Local.Value = 1;
        var cell = new int[1];
        Run("void", () => Void(cell));
        Run("value void", () => ValueVoid(cell).AsTask());
        Log("cell " + cell[0]);
        Run("leaf", () => Leaf(2));
        Run("value leaf", () => ValueLeaf(3).AsTask());
        Run("chain", () => Chain(4));
        Run("stored", () => Stored(6));
        Run("in try", () => InTry("text"));
        Run("in catch", InCatch);
        Run("throws late", () => ThrowsLate(9));
        Run("passes late", () => PassesLate(10));
        Run("throws before", () => ThrowsBefore(11));
        using (var source = new CancellationTokenSource())
        {
            source.Cancel();
            Run("cancels late", () => CancelsLate(source.Token));
        }
        Run("inline", () => CompletesInline(12));
        Run("suppresses", () => Suppresses(13));
        Log("suppressed " + ExecutionContext.IsFlowSuppressed());
        Run("recurses", () => Recurses(100));
        Run("collected", () => Collected("text"));

        var counter = new Counter();
        Run("struct", () => { Task<int> task = counter.Increment(); return task; });
        Run("generic", () => new Generic<string>().Pair("a", (1, 2L)));
        Func<int, Task<int>> each = Leaf;
        each += ThrowsLate;
        Run("multicast", () => each(20));
        Run("reflection", () => (Task)typeof(Program).GetMethod(nameof(Chain),
            System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static)
            .Invoke(null, new object[] { 22 }));
        Run("all", () => Task.WhenAll(Leaf(24), ThrowsLate(25), Chain(26)));

        try
        {
            try { throw new FormatException("outer"); }
            finally { Run("in a finally", () => Chain(50)); }
        }
        catch (FormatException) when (InFilter())
        {
            Log($"after the filter, local {Local.Value}, context {Context}");
        }
        return 42;
    }
}
