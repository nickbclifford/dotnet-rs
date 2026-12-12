using System;
using System.Threading;

public static class EventReadyBenchmark
{
    public static int Main()
    {
        var completed = 0;
        for (var i = 0; i < 128; i++)
        {
            using var signal = new AutoResetEvent(true);
            if (!signal.WaitOne(0)) return 1;
            signal.Set();
            if (!signal.WaitOne(0)) return 2;
            completed++;
        }
        return completed == 128 ? 0 : 3;
    }
}
