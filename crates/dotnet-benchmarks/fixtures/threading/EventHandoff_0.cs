using System.Threading;

public static class EventHandoffBenchmark
{
    public static int Main()
    {
        for (var i = 0; i < 4; i++)
        {
            using var waiting = new ManualResetEvent(false);
            using var release = new AutoResetEvent(false);
            using var done = new AutoResetEvent(false);
            var worker = new Thread(() =>
            {
                waiting.Set();
                if (!release.WaitOne(5000)) return;
                done.Set();
            });
            worker.Start();
            if (!waiting.WaitOne(5000)) return 1;
            Thread.Sleep(1);
            release.Set();
            if (!done.WaitOne(5000) || !worker.Join(5000)) return 2;
        }
        return 0;
    }
}
