using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Threading.Tasks;

// Every method of a suspended chain keeps its locals alive while the awaited operation is
// reachable. A chain whose operation is dropped is collected with all of them.
sealed class Payload
{
    public readonly byte[] Data = new byte[256];
    public Payload(byte value) => Data[0] = value;
}

static class Program
{
    static WeakReference Track(List<WeakReference> tracked, Payload payload)
    {
        var reference = new WeakReference(payload);
        tracked.Add(reference);
        return reference;
    }

    static async Task<int> Leaf(Task<int> gate, List<WeakReference> tracked)
    {
        var own = new Payload(1);
        Track(tracked, own);
        int value = await gate;
        return value + own.Data[0];
    }

    static async ValueTask<int> Mid(Task<int> gate, List<WeakReference> tracked)
    {
        var own = new Payload(2);
        Track(tracked, own);
        // The payload is only on the evaluation stack during the await.
        int result = Read(new Payload(4), Track, tracked, await Leaf(gate, tracked));
        return result + own.Data[0];
    }

    static int Read(Payload payload, Func<List<WeakReference>, Payload, WeakReference> track,
        List<WeakReference> tracked, int value)
    {
        track(tracked, payload);
        return payload.Data[0] + value;
    }

    static async Task<int> Top(Task<int> gate, List<WeakReference> tracked)
    {
        var own = new Payload(8);
        Track(tracked, own);
        try { return await Mid(gate, tracked) + own.Data[0]; }
        finally { own.Data[0] = 0; }
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Abandon(List<WeakReference> tracked)
    {
        var gate = new TaskCompletionSource<int>();
        tracked.Add(new WeakReference(Top(gate.Task, tracked)));
    }

    static void Collect()
    {
        for (int i = 0; i < 3; i++)
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
    }

    static int Alive(List<WeakReference> tracked)
    {
        int alive = 0;
        foreach (WeakReference reference in tracked) if (reference.IsAlive) alive++;
        return alive;
    }

    static int Main()
    {
        var abandoned = new List<WeakReference>();
        Abandon(abandoned);

        var kept = new List<WeakReference>();
        var gate = new TaskCompletionSource<int>();
        Task<int> task = Top(gate.Task, kept);

        Collect();
        int abandonedAlive = Alive(abandoned), keptAlive = Alive(kept);
        Console.WriteLine("abandoned " + abandoned.Count + ", alive " + abandonedAlive);
        Console.WriteLine("kept " + kept.Count + ", alive " + keptAlive);
        gate.SetResult(27);
        Console.WriteLine("result " + task.Result);
        return abandonedAlive == 0 && keptAlive == 3 && task.Result == 42 ? 42 : 1;
    }
}
