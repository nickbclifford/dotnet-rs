// Main returns while other threads enter and leave native code, collect, and run finalizers that call native code.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pause();
    [DllImport("libc")] static extern int getpid();
    [DllImport("libc")] static extern int usleep(uint us);

    sealed class Tracked { ~Tracked() { getpid(); Interlocked.Increment(ref finalized); } }

    static int started, finalized;
    static object shared;

    static void Start(ThreadStart body) =>
        new Thread(() => { Interlocked.Increment(ref started); body(); }) { IsBackground = true }.Start();

    public static int Main() {
        Start(() => pause());
        for (int i = 0; i < 2; i++) Start(() => { while (true) usleep(20); });
        Start(() => { while (true) { shared = new byte[32]; getpid(); } });
        Start(() => { while (true) { new Tracked(); GC.Collect(); } });
        while (Volatile.Read(ref started) < 5 || Volatile.Read(ref finalized) == 0) Thread.Yield();
        return 42;
    }
}
