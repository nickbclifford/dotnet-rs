// Environment.Exit on another thread while the main thread enters and leaves native code and others collect.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int getpid();
    [DllImport("libc")] static extern int usleep(uint us);

    static int calls;

    public static int Main() {
        // Without the pause, the main thread of `dotnet` can wait seconds to return from one native call.
        new Thread(() => { while (true) { GC.Collect(); usleep(100); } }) { IsBackground = true }.Start();
        new Thread(() => {
            while (Volatile.Read(ref calls) < 20) Thread.Yield();
            Environment.Exit(42);
        }).Start();
        while (true) {
            getpid();
            usleep(20);
            Interlocked.Increment(ref calls);
        }
    }
}
