using System.Runtime.CompilerServices;
using System.Threading;

sealed class Gate
{
    public int Value;
    public bool Overlap;
    int inside;

    [MethodImpl(MethodImplOptions.Synchronized)]
    public void Increment()
    {
        if (++inside != 1) Overlap = true;
        int value = Value;
        Thread.Sleep(0);
        Value = value + 1;
        inside--;
    }
}

static class Program
{
    static int Main()
    {
        var gate = new Gate();
        var threads = new Thread[4];
        for (int i = 0; i < threads.Length; i++)
        {
            threads[i] = new Thread(() =>
            {
                for (int j = 0; j < 250; j++) gate.Increment();
            });
            threads[i].Start();
        }
        foreach (var thread in threads) thread.Join();
        return gate.Value == 1000 && !gate.Overlap ? 0 : 1;
    }
}
