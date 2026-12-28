using System;
using System.Threading;

// Thread.Interrupt on a thread in each kind of wait.
static class Program
{
    static bool Interrupts(Action wait)
    {
        bool interrupted = false;
        var thread = new Thread(() =>
        {
            try { wait(); }
            catch (ThreadInterruptedException) { interrupted = true; }
        });
        thread.Start();
        while (thread.ThreadState != ThreadState.WaitSleepJoin) Thread.Sleep(1);
        thread.Interrupt();
        thread.Join();
        return interrupted;
    }

    static int Main()
    {
        if (!Interrupts(() => Thread.Sleep(Timeout.Infinite))) return 1;
        if (!Interrupts(() => Thread.Sleep(60_000))) return 2;
        var unset = new ManualResetEvent(false);
        var auto = new AutoResetEvent(false);
        if (!Interrupts(() => unset.WaitOne())) return 3;
        if (!Interrupts(() => WaitHandle.WaitAny(new WaitHandle[] { unset, auto }))) return 4;
        if (!Interrupts(() => WaitHandle.WaitAll(new WaitHandle[] { unset, auto }))) return 5;
        if (!Interrupts(() => new SemaphoreSlim(0).Wait())) return 6;

        // The interrupted waiter has left the queue: the next signal goes to someone else.
        if (!Interrupts(() => auto.WaitOne())) return 7;
        auto.Set();
        if (!auto.WaitOne(0)) return 8;

        var gate = new object();
        lock (gate)
        {
            if (!Interrupts(() => { lock (gate) { } })) return 10;
        }
        bool owned = false;
        if (!Interrupts(() =>
            {
                lock (gate)
                {
                    try { Monitor.Wait(gate); }
                    finally { owned = Monitor.IsEntered(gate); }
                }
            }) || !owned) return 11;
        if (!Monitor.TryEnter(gate)) return 12;
        Monitor.Exit(gate);

        // An interrupt before the thread starts reaches its first wait.
        bool early = false;
        var unstarted = new Thread(() =>
        {
            try { Thread.Sleep(1); }
            catch (ThreadInterruptedException) { early = true; }
        });
        unstarted.Interrupt();
        unstarted.Start();
        unstarted.Join();
        if (!early) return 20;
        unstarted.Interrupt();
        return 42;
    }
}
