using System.Threading;

public static class Program
{
    private static object? published;
    private static int ready;

    public static int Main()
    {
        var worker = new Thread(() =>
        {
            published = new object();
            Volatile.WriteBarrier();
            Volatile.Write(ref ready, 1);
        });
        worker.Start();
        worker.Join();
        Volatile.ReadBarrier();
        if (Volatile.Read(ref ready) != 1 || published is null) return 1;

        // Join provides the synchronization guarantee for this assertion; this is not a proof that
        // standalone barriers alone establish cross-thread ordering on every architecture.
        return 42;
    }
}
