using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// A suspended method keeps its locals alive while the awaited operation is reachable, and is
// collected with them when the operation is dropped without completing.
sealed class Payload
{
    public int[] Data = new int[64];
    public string Text;
}

static class Program
{
    static async Task<int> Holds(Task<int> gate, Payload payload, int[] live)
    {
        var mine = new Payload { Text = "mine" };
        mine.Data[5] = 30;
        int n = await gate;
        live[0]++;
        return n + mine.Data[5] + payload.Data[0] + mine.Text.Length;
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static WeakReference Abandon(int[] live, out WeakReference task)
    {
        var gate = new TaskCompletionSource<int>();
        var payload = new Payload();
        task = new WeakReference(Holds(gate.Task, payload, live));
        return new WeakReference(payload);
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static Task<int> Keep(TaskCompletionSource<int> gate, int[] live, out WeakReference payloadRef)
    {
        var payload = new Payload();
        payload.Data[0] = 8;
        payloadRef = new WeakReference(payload);
        return Holds(gate.Task, payload, live);
    }

    static void Collect()
    {
        for (int i = 0; i < 3; i++)
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
    }

    static int Main()
    {
        var live = new int[1];

        WeakReference abandonedPayload = Abandon(live, out WeakReference abandonedTask);
        var gate = new TaskCompletionSource<int>();
        Task<int> kept = Keep(gate, live, out WeakReference keptPayload);

        Collect();
        Console.WriteLine("abandoned payload alive " + abandonedPayload.IsAlive);
        Console.WriteLine("abandoned task alive " + abandonedTask.IsAlive);
        // Once `kept` has completed, nothing holds its payload.
        bool payloadKept = keptPayload.IsAlive;
        Console.WriteLine("kept payload alive " + payloadKept);

        gate.SetResult(0);
        Console.WriteLine("kept " + kept.Result + " resumed " + live[0]);

        bool ok = !abandonedPayload.IsAlive && !abandonedTask.IsAlive && payloadKept
            && kept.Result == 42 && live[0] == 1;
        return ok ? 42 : 1;
    }
}
