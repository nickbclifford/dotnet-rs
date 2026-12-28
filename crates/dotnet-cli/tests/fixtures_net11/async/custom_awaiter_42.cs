using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// Awaiters that are not tasks: one implements INotifyCompletion only (AsyncHelpers.AwaitAwaiter),
// one implements ICriticalNotifyCompletion (AsyncHelpers.UnsafeAwaitAwaiter), one is a struct.
sealed class Notify : INotifyCompletion
{
    Action _continuation;
    bool _done;
    int _result;
    public string Calls = "";

    public Notify GetAwaiter() => this;
    public bool IsCompleted => _done;
    public int GetResult() => _result;

    public void OnCompleted(Action continuation)
    {
        Calls += "OnCompleted;";
        _continuation = continuation;
    }

    public void Complete(int result)
    {
        _done = true;
        _result = result;
        Action continuation = _continuation;
        _continuation = null;
        continuation?.Invoke();
    }
}

sealed class Critical : ICriticalNotifyCompletion
{
    Action _continuation;
    bool _done;
    string _result;
    public string Calls = "";

    public Critical GetAwaiter() => this;
    public bool IsCompleted => _done;
    public string GetResult() => _result;

    public void OnCompleted(Action continuation)
    {
        Calls += "OnCompleted;";
        _continuation = continuation;
    }

    public void UnsafeOnCompleted(Action continuation)
    {
        Calls += "UnsafeOnCompleted;";
        _continuation = continuation;
    }

    public void Complete(string result)
    {
        _done = true;
        _result = result;
        Action continuation = _continuation;
        _continuation = null;
        continuation?.Invoke();
    }
}

sealed class Slot
{
    public Action Continuation;
    public bool Done;
    public long Value;
}

readonly struct SlotAwaitable
{
    readonly Slot _slot;
    public SlotAwaitable(Slot slot) => _slot = slot;
    public SlotAwaiter GetAwaiter() => new SlotAwaiter(_slot);
}

readonly struct SlotAwaiter : ICriticalNotifyCompletion
{
    readonly Slot _slot;
    public SlotAwaiter(Slot slot) => _slot = slot;
    public bool IsCompleted => _slot.Done;
    public long GetResult() => _slot.Value;
    public void OnCompleted(Action continuation) => _slot.Continuation = continuation;
    public void UnsafeOnCompleted(Action continuation) => _slot.Continuation = continuation;
}

static class Program
{
    static async Task<int> AwaitsNotify(Notify awaitable)
    {
        int first = await awaitable;
        return first + 1;
    }

    static async Task<string> AwaitsCritical(Critical awaitable)
    {
        return "<" + await awaitable + ">";
    }

    static async Task<long> AwaitsStruct(Slot slot)
    {
        long before = slot.Value;
        long after = await new SlotAwaitable(slot);
        return before * 1000 + after;
    }

    static async Task<int> AwaitsCompleted(Notify awaitable)
    {
        return await awaitable + await awaitable;
    }

    static int Main()
    {
        var notify = new Notify();
        Task<int> a = AwaitsNotify(notify);
        Console.WriteLine("notify pending " + !a.IsCompleted + " " + notify.Calls);
        notify.Complete(41);
        Console.WriteLine("notify " + a.Result);

        var critical = new Critical();
        Task<string> b = AwaitsCritical(critical);
        Console.WriteLine("critical pending " + !b.IsCompleted + " " + critical.Calls);
        critical.Complete("done");
        Console.WriteLine("critical " + b.Result);

        var slot = new Slot { Value = 7 };
        Task<long> c = AwaitsStruct(slot);
        Console.WriteLine("struct pending " + !c.IsCompleted);
        slot.Value = 8;
        slot.Done = true;
        slot.Continuation();
        Console.WriteLine("struct " + c.Result);

        Task<int> d = AwaitsCompleted(notify);
        Console.WriteLine("completed " + d.Status + " " + d.Result + " " + notify.Calls);

        bool ok = a.Result == 42 && b.Result == "<done>" && c.Result == 7008 && d.Result == 82
            && notify.Calls == "OnCompleted;" && critical.Calls == "UnsafeOnCompleted;";
        return ok ? 42 : 1;
    }
}
