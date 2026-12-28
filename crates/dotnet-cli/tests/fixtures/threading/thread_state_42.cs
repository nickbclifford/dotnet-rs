using System;
using System.Threading;

// ThreadState, IsAlive and Priority of another thread through its life.
static class Program
{
    static bool Dead(Action action)
    {
        try { action(); return false; }
        catch (ThreadStateException) { return true; }
    }

    static bool Reaches(Thread thread, ThreadState state)
    {
        for (int i = 0; i < 5000; i++)
        {
            if (thread.ThreadState == state) return true;
            Thread.Sleep(1);
        }
        return false;
    }

    static bool Waits(Action wait, Action release)
    {
        var thread = new Thread(() => wait());
        thread.Start();
        bool waited = Reaches(thread, ThreadState.WaitSleepJoin) && thread.IsAlive;
        release();
        thread.Join();
        return waited && thread.ThreadState == ThreadState.Stopped && !thread.IsAlive;
    }

    static int Main()
    {
        var release = new ManualResetEvent(false);
        var thread = new Thread(() => release.WaitOne());
        if (thread.ThreadState != ThreadState.Unstarted || thread.IsAlive) return 1;
        thread.IsBackground = true;
        if (thread.ThreadState != (ThreadState.Unstarted | ThreadState.Background)) return 2;
        if (thread.Priority != ThreadPriority.Normal) return 3;
        thread.Priority = ThreadPriority.BelowNormal;
        thread.Start();
        if (!Reaches(thread, ThreadState.WaitSleepJoin | ThreadState.Background)) return 4;
        if (thread.Priority != ThreadPriority.BelowNormal) return 5;
        release.Set();
        thread.Join();
        if (thread.ThreadState != ThreadState.Stopped || thread.IsAlive) return 6;
        if (!Dead(() => _ = thread.Priority) || !Dead(() => thread.Priority = ThreadPriority.Normal)) return 7;
        if (!Dead(() => _ = thread.IsBackground) || !Dead(() => thread.IsBackground = true)) return 8;
        if (!Dead(() => _ = thread.IsThreadPoolThread)) return 9;

        var gate = new object();
        Monitor.Enter(gate);
        if (!Waits(() => { lock (gate) { } }, () => Monitor.Exit(gate))) return 10;
        if (!Waits(() => { lock (gate) Monitor.Wait(gate); },
            () => { lock (gate) Monitor.PulseAll(gate); })) return 11;
        var semaphore = new SemaphoreSlim(0);
        if (!Waits(() => semaphore.Wait(), () => semaphore.Release())) return 12;
        var other = new Thread(() => semaphore.Wait());
        other.Start();
        if (!Waits(() => other.Join(), () => semaphore.Release())) return 13;

        // A running thread is not reported as waiting.
        bool started = false, stop = false;
        var spinner = new Thread(() =>
        {
            Thread.Sleep(1);
            Volatile.Write(ref started, true);
            while (!Volatile.Read(ref stop)) { }
        });
        spinner.Start();
        while (!Volatile.Read(ref started)) Thread.Sleep(1);
        if (spinner.ThreadState != ThreadState.Running) return 14;
        Volatile.Write(ref stop, true);
        spinner.Join();
        return 42;
    }
}
