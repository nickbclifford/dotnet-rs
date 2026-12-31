// Environment.Exit on another thread while the main thread waits for a line that never comes.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern int dup2(int from, int to);

    public static int Main() {
        int* fds = stackalloc int[2];
        if (pipe(fds) != 0 || dup2(fds[0], 0) != 0) return 1;
        ThreadPool.QueueUserWorkItem(_ => {
            Thread.Sleep(100);
            Console.WriteLine("exiting");
            Environment.Exit(42);
        });
        Console.WriteLine("line: " + Console.ReadLine());
        return 2;
    }
}
