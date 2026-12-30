using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

#pragma warning disable CS1998 // Most methods here never suspend.

// Calls whose task something other than an await sees, of methods that return without suspending:
// which object each return kind gives, and what the caller finds of the callee's contexts.
sealed class NamedContext(string name) : SynchronizationContext
{
    public override string ToString() => name;
}

struct Counter
{
    public int Count;
    public async Task<int> Increment() { Count++; return Count; }
    public async ValueTask IncrementVoid() { Count += 10; }
}

class Generic<T>
{
    public async Task<T> Echo(T value) => value;
    public virtual async ValueTask<(T, U)> Pair<U>(T first, U second) => (first, second);
}

sealed class Derived : Generic<string>
{
    public override async ValueTask<(string, U)> Pair<U>(string first, U second)
    {
        await Task.CompletedTask;
        return ("derived " + first, second);
    }
}

static class Program
{
    static readonly AsyncLocal<int> Local = new(change => Console.WriteLine(
        $"  {change.PreviousValue}->{change.CurrentValue} {change.ThreadContextChanged}"));

    static string Context => SynchronizationContext.Current?.ToString() ?? "none";

    static async Task Void() { }
    static async ValueTask ValueVoid() { }
    static async Task<T> Echo<T>(T value) => value;
    static async ValueTask<T> ValueEcho<T>(T value) => value;

    static void Change(int value)
    {
        Local.Value = value;
        SynchronizationContext.SetSynchronizationContext(new NamedContext("callee"));
    }

    static async Task Changes(int value) => Change(value);
    static async Task<int> ChangesOf(int value) { Change(value); return value; }
    static async ValueTask ValueChanges(int value) => Change(value);
    static async ValueTask<int> ValueChangesOf(int value) { Change(value); return value; }

    static async Task<int> OnlyExecution(int value) { Local.Value = value; return value; }
    static async Task<int> OnlySynchronization()
    {
        SynchronizationContext.SetSynchronizationContext(null);
        return 1;
    }

    static async Task<int> Suppresses() { ExecutionContext.SuppressFlow(); return 1; }

    // The frame of the call is gone when `finally` and the caller's code go on.
    static async Task<int> ReturnsFromTry(int value)
    {
        try { return value; }
        finally { Local.Value = value + 1; }
    }

    static async Task<int> Collects(string text)
    {
        object kept = text + "!";
        Local.Value = 90;
        for (int i = 0; i < 3; i++)
        {
            GC.Collect();
            Task<string> inner = Echo(kept + i.ToString());
            GC.Collect();
            text = inner.Result;
        }
        return text.Length;
    }

    static void Show(string name, object result) =>
        Console.WriteLine($"{name}: {result}, local {Local.Value}, context {Context}");

    static void Identity()
    {
        Console.WriteLine("completed " + ReferenceEquals(Void(), Task.CompletedTask));
        Console.WriteLine("value void " + (ValueVoid() == default));
        foreach (int value in new[] { -2, -1, 0, 8, 9 })
        {
            Console.WriteLine(value + " " + ReferenceEquals(Echo(value), Task.FromResult(value))
                + " " + (ValueEcho(value) == new ValueTask<int>(value)));
        }
        Console.WriteLine(ReferenceEquals(Echo(true), Task.FromResult(true))
            + " " + ReferenceEquals(Echo<string>(null), Task.FromResult<string>(null))
            + " " + ReferenceEquals(Echo("a"), Echo("a"))
            + " " + ReferenceEquals(Echo(0L), Task.FromResult(0L))
            + " " + ReferenceEquals(Echo(Guid.Empty), Task.FromResult(Guid.Empty)));
        foreach (Task task in new[] { Void(), Echo(5), Echo("a"), ValueVoid().AsTask() })
            Console.WriteLine($"{task.GetType().Name} {task.Status} {task.CreationOptions} {task.AsyncState}");
    }

    static void Contexts()
    {
        Show("void", Changes(2).Status);
        Show("int", ChangesOf(3).Result);
        Show("value void", ValueChanges(4).IsCompletedSuccessfully);
        Show("value int", ValueChangesOf(5).Result);
        Show("execution", OnlyExecution(6).Result);
        Show("synchronization", OnlySynchronization().Result);
        Show("suppresses", Suppresses().Result);
        Console.WriteLine("suppressed " + ExecutionContext.IsFlowSuppressed());
        using (ExecutionContext.SuppressFlow())
        {
            Show("suppressed", ChangesOf(7).Result);
            Console.WriteLine("suppressed " + ExecutionContext.IsFlowSuppressed());
        }
        Show("try", ReturnsFromTry(8).Result);
        Show("collects", Collects("text").Result);
    }

    static async Task<string> Awaits()
    {
        Local.Value = 20;
        Task<int> changed = ChangesOf(21);
        ValueTask<int> valueChanged = ValueChangesOf(22);
        Show("before the awaits", changed.Status);
        int sum = await changed + await valueChanged;
        Show("after the awaits", sum);
        return "awaited " + sum;
    }

    static void Dispatch()
    {
        var counter = new Counter();
        Console.WriteLine(counter.Increment().Result + " " + counter.IncrementVoid().IsCompleted
            + " " + counter.Count);
        Generic<string> generic = new Derived();
        Console.WriteLine(generic.Echo("echo").Result + " " + generic.Pair("a", 1).Result);
        Func<int, Task<int>> each = ChangesOf;
        each += OnlyExecution;
        Show("multicast", each(30).Result);
        var method = typeof(Program).GetMethod(nameof(ValueChangesOf),
            System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static);
        Show("reflection", ((ValueTask<int>)method.Invoke(null, new object[] { 31 })).Result);
    }

    static int Main()
    {
        SynchronizationContext.SetSynchronizationContext(new NamedContext("main"));
        Local.Value = 1;
        Identity();
        Contexts();
        Show("awaits", Awaits().Result);
        Dispatch();
        return 42;
    }
}
