// Environment.Exit on another thread while the main thread enters and leaves native code and others collect.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int getpid();
    [DllImport("libc")] static extern int usleep(uint us);

    static int calls;

    public static int Main() {
        new Thread(() => { while (true) GC.Collect(); }) { IsBackground = true }.Start();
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
