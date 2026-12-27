using System;
using System.Threading;

// Mutex ownership, semaphore hand-off and blocking multi-waits across threads.
static class Program
{
    static int Main()
    {
        using var mutex = new Mutex(true);
        using var entered = new AutoResetEvent(false);
        using var release = new ManualResetEvent(false);
        int counter = 0;
        bool foreignRelease = false;

        var contender = new Thread(() =>
        {
            try { mutex.ReleaseMutex(); }
            catch (ApplicationException) { foreignRelease = true; }
            mutex.WaitOne();
            counter++;
            entered.Set();
            release.WaitOne();
            mutex.ReleaseMutex();
        });
        contender.Start();
        // The mutex is held here, so the contender cannot have entered.
        if (entered.WaitOne(50)) return 1;
        mutex.ReleaseMutex();
        if (!entered.WaitOne(10000) || counter != 1 || !foreignRelease) return 2;
        if (mutex.WaitOne(0)) return 3;
        // Blocks until the contender releases; SignalAndWait releases `release` first.
        if (!WaitHandle.SignalAndWait(release, mutex, 10000, false)) return 4;
        contender.Join();
        mutex.ReleaseMutex();

        // Each worker takes one permit; three permits admit exactly three of five.
        using var permits = new Semaphore(0, 5);
        using var done = new Semaphore(0, 5);
        int admitted = 0;
        var workers = new Thread[5];
        for (int i = 0; i < workers.Length; i++)
        {
            workers[i] = new Thread(() =>
            {
                permits.WaitOne();
                Interlocked.Increment(ref admitted);
                done.Release();
            });
            workers[i].Start();
        }
        if (permits.Release(3) != 0) return 10;
        for (int i = 0; i < 3; i++)
            if (!done.WaitOne(10000)) return 11;
        if (done.WaitOne(50) || Volatile.Read(ref admitted) != 3) return 12;
        permits.Release(2);
        foreach (var worker in workers) worker.Join();
        if (admitted != 5) return 13;

        // A blocked WaitAny wakes for whichever handle another thread signals, and a blocked
        // WaitAll only once both are available.
        using var a = new AutoResetEvent(false);
        using var b = new AutoResetEvent(false);
        using var ready = new AutoResetEvent(false);
        int any = -1;
        bool all = false;
        var waiter = new Thread(() =>
        {
            ready.Set();
            any = WaitHandle.WaitAny(new WaitHandle[] { a, b }, 10000);
            ready.Set();
            all = WaitHandle.WaitAll(new WaitHandle[] { a, b }, 10000);
        });
        waiter.Start();
        if (!ready.WaitOne(10000)) return 20;
        b.Set();
        if (!ready.WaitOne(10000) || any != 1) return 21;
        a.Set();
        if (waiter.Join(50)) return 22;
        b.Set();
        waiter.Join();
        if (!all || a.WaitOne(0) || b.WaitOne(0)) return 23;
        return 42;
    }
}
