// Environment.Exit ends the process while a foreground thread and a pool thread are in pause(2).
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pause();

    static int entered;

    static void Block() {
        Interlocked.Increment(ref entered);
        pause();
    }

    public static int Main() {
        new Thread(Block).Start();
        ThreadPool.QueueUserWorkItem(_ => Block());
        while (Volatile.Read(ref entered) < 2) Thread.Yield();
        Console.WriteLine("exiting");
        Environment.Exit(42);
        return 1;
    }
}
