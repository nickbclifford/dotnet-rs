using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

// ConfigureAwait(false) skips the captured SynchronizationContext; a plain await posts to it.
sealed class RecordingContext : SynchronizationContext
{
    public readonly Queue<(SendOrPostCallback, object)> Posted = new();

    public override void Post(SendOrPostCallback d, object state) => Posted.Enqueue((d, state));

    public int Drain()
    {
        int ran = 0;
        while (Posted.Count > 0)
        {
            var (callback, state) = Posted.Dequeue();
            callback(state);
            ran++;
        }
        return ran;
    }
}

static class Program
{
    static async Task<string> Captures(Task<int> gate)
    {
        int value = await gate;
        return "captured " + value;
    }

    static async Task<string> Skips(Task<int> gate)
    {
        int value = await gate.ConfigureAwait(false);
        return "skipped " + value;
    }

    static async Task<string> SkipsValueTask(Task<int> gate)
    {
        int value = await new ValueTask<int>(gate).ConfigureAwait(false);
        return "skipped valuetask " + value;
    }

    static async Task<string> SkipsUntyped(Task gate)
    {
        await gate.ConfigureAwait(ConfigureAwaitOptions.None);
        return "skipped untyped";
    }

    static int Main()
    {
        var context = new RecordingContext();
        SynchronizationContext.SetSynchronizationContext(context);

        var gates = new TaskCompletionSource<int>[4];
        for (int i = 0; i < gates.Length; i++) gates[i] = new TaskCompletionSource<int>();
        Task<string> captures = Captures(gates[0].Task);
        Task<string> skips = Skips(gates[1].Task);
        Task<string> skipsValueTask = SkipsValueTask(gates[2].Task);
        Task<string> skipsUntyped = SkipsUntyped(gates[3].Task);

        // A continuation that captured the context runs inline when the completing thread has
        // that same context current, so complete the gates with none.
        SynchronizationContext.SetSynchronizationContext(null);
        foreach (var gate in gates) gate.SetResult(9);
        Console.WriteLine("skips done " + skips.IsCompleted + " " + skipsValueTask.IsCompleted
            + " " + skipsUntyped.IsCompleted);
        Console.WriteLine("captures done before drain " + captures.IsCompleted);
        int posted = context.Posted.Count;
        int ran = context.Drain();
        Console.WriteLine("posted " + posted + " ran " + ran);
        Console.WriteLine(captures.Result);
        Console.WriteLine(skips.Result);
        Console.WriteLine(skipsValueTask.Result);
        Console.WriteLine(skipsUntyped.Result);

        bool ok = posted == 1 && ran == 1 && captures.Result == "captured 9" && skips.Result == "skipped 9";
        return ok ? 42 : 1;
    }
}
