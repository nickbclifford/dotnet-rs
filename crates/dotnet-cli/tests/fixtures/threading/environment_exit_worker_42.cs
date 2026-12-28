using System;
using System.Threading;

// Environment.Exit on a worker ends the process while other threads are blocked.
static class Program
{
    static readonly object Gate = new object();

    static int Main()
    {
        var held = new ManualResetEvent(false);
        var holder = new Thread(() =>
        {
            lock (Gate)
            {
                held.Set();
                try { Thread.Sleep(Timeout.Infinite); }
                finally { Environment.ExitCode = 1; }
            }
        });
        holder.Start();
        held.WaitOne();
        new Thread(() => { lock (Gate) { } }).Start();
        new Thread(() => Environment.Exit(42)).Start();
        try { Thread.Sleep(Timeout.Infinite); }
        finally { Environment.ExitCode = 2; }
        return 3;
    }
}
