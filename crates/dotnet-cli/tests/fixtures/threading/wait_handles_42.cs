using System;
using System.Threading;

// WaitAny, WaitAll, SignalAndWait, Mutex and Semaphore on one thread.
static class Program
{
    static int Main()
    {
        using var unset = new ManualResetEvent(false);
        using var set = new ManualResetEvent(true);
        using var auto = new AutoResetEvent(true);

        // WaitAny reports the lowest ready handle and consumes only that one.
        if (WaitHandle.WaitAny(new WaitHandle[] { unset, set, auto }, 0) != 1) return 1;
        if (WaitHandle.WaitAny(new WaitHandle[] { unset, auto, set }, 0) != 1) return 2;
        if (auto.WaitOne(0)) return 3;
        if (WaitHandle.WaitAny(new WaitHandle[] { unset, auto }, 5) != WaitHandle.WaitTimeout) return 4;

        // WaitAll takes nothing unless it can take everything.
        auto.Set();
        if (WaitHandle.WaitAll(new WaitHandle[] { auto, unset }, 5)) return 5;
        if (!auto.WaitOne(0)) return 6;
        auto.Set();
        if (!WaitHandle.WaitAll(new WaitHandle[] { set, auto }, 0) || auto.WaitOne(0)) return 7;
        try { WaitHandle.WaitAll(new WaitHandle[] { set, set }, 0); return 8; }
        catch (DuplicateWaitObjectException) { }
        try { WaitHandle.WaitAny(new WaitHandle[0], 0); return 9; }
        catch (ArgumentException) { }

        // SignalAndWait signals the first handle whatever its kind.
        using var first = new AutoResetEvent(false);
        if (WaitHandle.SignalAndWait(first, unset, 5, false) || !first.WaitOne(0)) return 10;
        if (!WaitHandle.SignalAndWait(first, set, 0, false) || !first.WaitOne(0)) return 11;

        using var mutex = new Mutex();
        if (!mutex.WaitOne(0) || !mutex.WaitOne(0)) return 20;
        mutex.ReleaseMutex();
        if (!WaitHandle.SignalAndWait(mutex, set)) return 21;
        try { mutex.ReleaseMutex(); return 22; }
        catch (ApplicationException) { }
        try { WaitHandle.SignalAndWait(mutex, set); return 23; }
        catch (ApplicationException) { }
        using var owned = new Mutex(true, null, out bool createdNew);
        if (!createdNew) return 24;
        owned.ReleaseMutex();
        try { owned.ReleaseMutex(); return 25; }
        catch (ApplicationException) { }

        using var semaphore = new Semaphore(1, 2);
        if (!semaphore.WaitOne(0) || semaphore.WaitOne(0)) return 30;
        if (semaphore.Release(2) != 0) return 31;
        try { semaphore.Release(); return 32; }
        catch (SemaphoreFullException) { }
        try { WaitHandle.SignalAndWait(semaphore, set); return 33; }
        catch (InvalidOperationException) { }
        if (!semaphore.WaitOne(0) || semaphore.Release() != 1) return 34;
        try { semaphore.Release(0); return 35; }
        catch (ArgumentOutOfRangeException) { }
        try { _ = new Semaphore(3, 2); return 36; }
        catch (ArgumentException) { }
        try { _ = new Semaphore(-1, 2); return 37; }
        catch (ArgumentOutOfRangeException) { }
        try { _ = new Semaphore(0, 1, "named"); return 38; }
        catch (PlatformNotSupportedException) { }

        // Mixed kinds in one wait: the semaphore is empty, the mutex is free.
        using var empty = new Semaphore(0, 1);
        if (WaitHandle.WaitAny(new WaitHandle[] { unset, empty, mutex }, 0) != 2) return 40;
        if (!WaitHandle.WaitAll(new WaitHandle[] { set, semaphore, mutex }, 0)) return 41;
        mutex.ReleaseMutex();
        mutex.ReleaseMutex();
        if (semaphore.Release() != 1) return 43;

        var disposed = new Mutex();
        disposed.Dispose();
        try { disposed.ReleaseMutex(); return 50; }
        catch (ObjectDisposedException) { }
        try { disposed.WaitOne(0); return 51; }
        catch (ObjectDisposedException) { }
        return 42;
    }
}
