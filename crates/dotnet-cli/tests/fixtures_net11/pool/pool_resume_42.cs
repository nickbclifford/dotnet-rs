using System.Linq;
using System.Threading;
using System.Threading.Tasks;

// Awaits completed by the thread pool and by timers: the method resumes on a different thread
// from the one that suspended it.
static class Program
{
    static async Task<int> Leaf(int x)
    {
        await Task.Yield();
        return x * 10;
    }

    static async Task<int> Loop(int count)
    {
        int sum = 0;
        for (int i = 0; i < count; i++)
        {
            sum += await Leaf(i);
            if (i % 3 == 0) await Task.Delay(1);
        }
        return sum;
    }

    static async Task<int> Hop()
    {
        int v = await Task.Run(async () =>
        {
            await Task.Delay(5);
            return 21;
        });
        var local = new[] { v, v };
        await Task.Delay(5).ConfigureAwait(false);
        return local[0] + local[1];
    }

    static async Task<bool> LeavesMainThread(int mainThread)
    {
        await Task.Delay(10).ConfigureAwait(false);
        return Environment.CurrentManagedThreadId != mainThread;
    }

    static async Task<int> ThrowsLate(int x)
    {
        await Task.Delay(2);
        throw new ArgumentException("late " + x);
    }

    static async Task<string> Timeout()
    {
        using var source = new CancellationTokenSource(20);
        try
        {
            await Task.Delay(System.Threading.Timeout.Infinite, source.Token);
            return "completed";
        }
        catch (OperationCanceledException)
        {
            return "cancelled";
        }
    }

    static async Task<int> Main()
    {
        int mainThread = Environment.CurrentManagedThreadId;
        Console.WriteLine("loop " + await Loop(10));
        Console.WriteLine("hop " + await Hop());
        Console.WriteLine("left main thread " + await LeavesMainThread(mainThread));

        var many = new Task<int>[50];
        for (int i = 0; i < many.Length; i++) many[i] = Loop(i % 7);
        int total = (await Task.WhenAll(many)).Sum();
        Console.WriteLine("whenall " + total);

        try
        {
            await ThrowsLate(9);
        }
        catch (ArgumentException e)
        {
            Console.WriteLine("caught " + e.Message);
        }

        Task<int> faulted = ThrowsLate(3);
        try
        {
            faulted.Wait();
        }
        catch (AggregateException e)
        {
            Console.WriteLine("wait " + e.InnerException.GetType().Name + " " + faulted.Status);
        }

        Console.WriteLine("timeout " + await Timeout());
        Task<int> first = await Task.WhenAny(Leaf(4), Task.Delay(5000).ContinueWith(_ => -1));
        Console.WriteLine("whenany " + first.Result);
        return await Hop();
    }
}
