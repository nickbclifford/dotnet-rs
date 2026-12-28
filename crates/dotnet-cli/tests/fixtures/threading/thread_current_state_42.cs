using System;
using System.Threading;

// ThreadState, Priority and Interrupt on the calling thread.
static class Program
{
    static bool Interrupted(Action action)
    {
        try { action(); return false; }
        catch (ThreadInterruptedException) { return true; }
    }

    static int Main()
    {
        Thread self = Thread.CurrentThread;
        if (self.ThreadState != ThreadState.Running || !self.IsAlive) return 1;
        self.IsBackground = true;
        if (self.ThreadState != ThreadState.Background) return 2;
        self.IsBackground = false;

        if (self.Priority != ThreadPriority.Normal) return 10;
        self.Priority = ThreadPriority.Highest;
        if (self.Priority != ThreadPriority.Highest) return 11;
        try { self.Priority = (ThreadPriority)5; return 12; }
        catch (ArgumentOutOfRangeException) { }
        if (self.Priority != ThreadPriority.Highest) return 13;

        // An interrupt stays pending until the next wait, which receives it once.
        self.Interrupt();
        self.Interrupt();
        if (!Interrupted(() => Thread.Sleep(1))) return 20;
        if (Interrupted(() => Thread.Sleep(1))) return 21;
        self.Interrupt();
        if (!Interrupted(() => Thread.Sleep(0))) return 22;

        // A wait that could end at once receives it too, and leaves the event as it was.
        using var signaled = new AutoResetEvent(true);
        self.Interrupt();
        if (!Interrupted(() => signaled.WaitOne())) return 23;
        if (!signaled.WaitOne(0)) return 24;

        // An uncontended lock and Yield do not wait.
        self.Interrupt();
        if (Interrupted(() => { lock (self) { } Thread.Yield(); })) return 25;
        if (!Interrupted(() => signaled.WaitOne(0))) return 26;

        // Monitor.Wait owns the monitor again when it throws.
        var gate = new object();
        self.Interrupt();
        lock (gate)
        {
            bool owned = false;
            if (!Interrupted(() =>
                {
                    try { Monitor.Wait(gate, 1000); }
                    finally { owned = Monitor.IsEntered(gate); }
                })) return 27;
            if (!owned) return 28;
        }
        return Monitor.IsEntered(gate) ? 29 : 42;
    }
}
