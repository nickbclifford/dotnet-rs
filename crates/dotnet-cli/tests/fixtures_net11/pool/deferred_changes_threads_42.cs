using System.Linq;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;

// Calls whose task something other than an await sees, of methods that the thread pool resumes,
// some of them before the call has returned the task.
struct OnPool : ICriticalNotifyCompletion
{
    public OnPool GetAwaiter() => this;
    public bool IsCompleted => false;
    public void GetResult() { }
    public void OnCompleted(Action continuation) => UnsafeOnCompleted(continuation);

    // The method has probably been resumed, and may have finished, when this returns.
    public void UnsafeOnCompleted(Action continuation)
    {
        using var started = new ManualResetEventSlim();
        ThreadPool.UnsafeQueueUserWorkItem(_ =>
        {
            started.Set();
            continuation();
        }, null);
        started.Wait();
    }
}

static class Program
{
    static readonly AsyncLocal<int> Local = new();

    static async Task<int> Yields(int value)
    {
        Local.Value = value;
        await Task.Yield();
        if (Local.Value != value) throw new Exception("local was lost");
        return value;
    }

    static async Task Delays(int[] cell)
    {
        await Task.Delay(1);
        Interlocked.Increment(ref cell[0]);
    }

    static async ValueTask<int> Races(int value)
    {
        Local.Value = value;
        await new OnPool();
        return Local.Value;
    }

    static async Task<int> RacesBelow(int value) => await Races(value) + 1;

    static async Task<int> RacesAndThrows(int value)
    {
        await new OnPool();
        throw new FormatException("raced " + value);
    }

    static int Main()
    {
        Local.Value = 7;
        Console.WriteLine("yields " + Task.WhenAll(Enumerable.Range(0, 50).Select(Yields)).Result.Sum());

        var cell = new int[1];
        Task.WaitAll(Enumerable.Range(0, 20).Select(_ => Delays(cell)).ToArray());
        Console.WriteLine("delays " + cell[0]);

        int sum = 0;
        for (int i = 0; i < 100; i++)
        {
            Task<int> task = RacesBelow(i);
            if (Local.Value != 7) throw new Exception("the caller's local changed");
            sum += task.Result;
            if (i % 20 == 0) GC.Collect();
        }
        Console.WriteLine("races " + sum);

        int faults = 0;
        for (int i = 0; i < 50; i++)
        {
            try { RacesAndThrows(i).GetAwaiter().GetResult(); }
            catch (FormatException e) when (e.Message == "raced " + i) { faults++; }
        }
        Console.WriteLine("faults " + faults);
        return 42;
    }
}
