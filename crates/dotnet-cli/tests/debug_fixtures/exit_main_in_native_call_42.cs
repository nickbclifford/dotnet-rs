// Environment.Exit on another thread while the main thread is in a read(2) that never returns. The process ends with
// the exit code. ProcessExit handlers run. The main thread's finally block and unflushed writers do not.
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pause();
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern nint read(int fd, byte* buffer, nint count);

    static volatile bool entered;

    static void End() {
        while (!entered) Thread.Yield();
        for (int i = 0; i < 3; i++) GC.Collect();
        Console.WriteLine("exiting");
        Environment.Exit(42);
    }

    public static int Main() {
        AppDomain.CurrentDomain.ProcessExit += (_, _) => Console.WriteLine($"ProcessExit {Environment.ExitCode}");
        var unflushed = new StreamWriter(Console.OpenStandardOutput());
        unflushed.Write("lost");
        int* fds = stackalloc int[2];
        if (pipe(fds) != 0) return 1;
        new Thread(() => pause()) { IsBackground = true }.Start();
        new Thread(() => { while (true) Thread.Sleep(1); }).Start();
        new Thread(End).Start();
        try {
            fixed (byte* buffer = new byte[16]) {
                entered = true;
                read(fds[0], buffer, 16);
            }
        } finally {
            Console.WriteLine("finally");
        }
        GC.KeepAlive(unflushed);
        return 2;
    }
}
