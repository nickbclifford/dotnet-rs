using System.Threading;
using System.Threading.Tasks;

// An OperationCanceledException that leaves an async method ends its task as Canceled, before
// and after a suspension; any other exception faults it.
static class Program
{
    static async Task<int> ThrowsIfCancelled(Task gate, CancellationToken token)
    {
        await gate;
        token.ThrowIfCancellationRequested();
        return 2;
    }

    static async Task<int> AlreadyCancelled(CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        await Task.CompletedTask;
        return 3;
    }

    static async ValueTask<int> AwaitsCancelled(Task<int> cancelled)
    {
        return await cancelled;
    }

    static async Task<string> Observes(Task gate, CancellationToken token)
    {
        try
        {
            await ThrowsIfCancelled(gate, token);
            return "completed";
        }
        catch (OperationCanceledException e)
        {
            return "observed " + (e.CancellationToken == token);
        }
    }

    static int Main()
    {
        var source = new CancellationTokenSource();
        var first = new TaskCompletionSource();
        var second = new TaskCompletionSource();
        var third = new TaskCompletionSource();

        Task<int> notCancelled = ThrowsIfCancelled(first.Task, source.Token);
        first.SetResult();
        Console.WriteLine("before cancel " + notCancelled.Status + " " + notCancelled.Result);

        Task<int> throws = ThrowsIfCancelled(second.Task, source.Token);
        Task<string> observes = Observes(third.Task, source.Token);
        source.Cancel();
        Console.WriteLine("pending " + !throws.IsCompleted + " " + !observes.IsCompleted);
        second.SetResult();
        third.SetResult();
        Console.WriteLine("throws " + throws.Status);
        Console.WriteLine("observes " + observes.Result);

        Task<int> already = AlreadyCancelled(source.Token);
        Console.WriteLine("already " + already.Status);

        Task<int> awaits = AwaitsCancelled(Task.FromCanceled<int>(source.Token)).AsTask();
        Console.WriteLine("awaits " + awaits.Status);

        string kind = "none";
        try
        {
            throws.GetAwaiter().GetResult();
        }
        catch (OperationCanceledException e)
        {
            kind = e.GetType().Name + " " + (e.CancellationToken == source.Token);
        }
        Console.WriteLine("rethrown " + kind);

        bool ok = throws.IsCanceled && already.IsCanceled && awaits.IsCanceled
            && observes.Result == "observed True" && notCancelled.Result == 2;
        return ok ? 42 : 1;
    }
}
