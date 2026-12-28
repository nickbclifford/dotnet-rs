using System.Text;
using System.Threading;
using System.Threading.Tasks;

// SemaphoreSlim.WaitAsync suspends inside CoreLib and its waiters are completed from the pool.
static class Program
{
    static async Task<int> Acquire(SemaphoreSlim semaphore, int id, int[] inside, int[] peak)
    {
        await semaphore.WaitAsync();
        try
        {
            int now = Interlocked.Increment(ref inside[0]);
            if (now > peak[0]) peak[0] = now;
            await Task.Delay(2);
            return id;
        }
        finally
        {
            Interlocked.Decrement(ref inside[0]);
            semaphore.Release();
        }
    }

    static async Task<string> TimesOut(SemaphoreSlim semaphore)
    {
        bool entered = await semaphore.WaitAsync(20);
        return "entered " + entered;
    }

    static async Task<string> Cancelled(SemaphoreSlim semaphore)
    {
        using var source = new CancellationTokenSource(20);
        try
        {
            await semaphore.WaitAsync(source.Token);
            return "entered";
        }
        catch (OperationCanceledException)
        {
            return "cancelled";
        }
    }

    static async Task<int> Main()
    {
        var semaphore = new SemaphoreSlim(1);
        var inside = new int[1];
        var peak = new int[1];
        var waiters = new Task<int>[12];
        for (int i = 0; i < waiters.Length; i++) waiters[i] = Acquire(semaphore, i, inside, peak);
        int sum = 0;
        foreach (int id in await Task.WhenAll(waiters)) sum += id;
        Console.WriteLine("sum " + sum + " peak " + peak[0] + " free " + semaphore.CurrentCount);

        var held = new SemaphoreSlim(0);
        Console.WriteLine(await TimesOut(held));
        Console.WriteLine(await Cancelled(held));
        Task<string> late = TimesOut(held);
        held.Release();
        Console.WriteLine(await late);

        return sum == 66 && peak[0] == 1 && semaphore.CurrentCount == 1 ? 42 : 1;
    }
}
