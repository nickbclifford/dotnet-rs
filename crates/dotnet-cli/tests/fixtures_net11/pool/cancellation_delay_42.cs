using System.Threading;
using System.Threading.Tasks;

// Cancellation that arrives while a method is suspended on Task.Delay: the pool resumes the
// method with an OperationCanceledException.
static class Program
{
    static async Task<int> WaitsForever(CancellationToken token)
    {
        await Task.Delay(Timeout.Infinite, token);
        return 1;
    }

    static async Task<string> Observes(CancellationToken token)
    {
        try
        {
            await WaitsForever(token);
            return "completed";
        }
        catch (OperationCanceledException e)
        {
            return "observed " + (e.CancellationToken == token);
        }
        finally
        {
            await Task.Yield();
        }
    }

    static async Task<int> Main()
    {
        var source = new CancellationTokenSource();
        Task<int> forever = WaitsForever(source.Token);
        Task<string> observes = Observes(source.Token);
        Console.WriteLine("pending " + !forever.IsCompleted + " " + !observes.IsCompleted);

        source.Cancel();
        Console.WriteLine("observes " + await observes);

        string kind = "none";
        try
        {
            await forever;
        }
        catch (TaskCanceledException e)
        {
            kind = "TaskCanceledException " + (e.Task != null);
        }
        Console.WriteLine("forever " + forever.Status + " " + kind);

        using var timed = new CancellationTokenSource(20);
        Console.WriteLine("timed " + await Observes(timed.Token));

        return forever.IsCanceled && observes.Result == "observed True" ? 42 : 1;
    }
}
