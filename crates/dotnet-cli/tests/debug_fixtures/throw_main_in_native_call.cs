// An exception is unhandled on another thread while the main thread is in pause(2). The process ends and reports it.
// No finally block and no ProcessExit handler runs.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pause();

    static volatile bool entered;

    static void Throw() {
        while (!entered) Thread.Yield();
        GC.Collect();
        Console.WriteLine("throwing");
        throw new InvalidOperationException("boom");
    }

    public static int Main() {
        AppDomain.CurrentDomain.ProcessExit += (_, _) => Console.WriteLine("ProcessExit");
        new Thread(Throw).Start();
        try {
            entered = true;
            pause();
        } finally {
            Console.WriteLine("finally");
        }
        return 2;
    }
}
