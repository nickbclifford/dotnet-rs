using System.Threading;

public static class WorkerJoinBenchmark
{
    private static int result;

    public static int Main()
    {
        for (var i = 0; i < 8; i++)
        {
            result = 0;
            var worker = new Thread(() =>
            {
                Thread.Sleep(1);
                result = 42;
            });
            worker.Start();
            if (!worker.Join(5000) || result != 42) return 1;
        }
        return 0;
    }
}
