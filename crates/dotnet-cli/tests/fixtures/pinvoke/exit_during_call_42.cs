// Main returns while background threads are in native calls that never return: one in pause(2), and one in a
// read(2) into an array that the main thread allocated.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pause();
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern nint read(int fd, byte* buffer, nint count);

    static int entered;

    static void Start(ThreadStart body) => new Thread(body) { IsBackground = true }.Start();

    public static int Main() {
        int* fds = stackalloc int[2];
        if (pipe(fds) != 0) return 1;
        int input = fds[0];
        var buffer = new byte[16];
        Start(() => { Interlocked.Increment(ref entered); pause(); });
        Start(() => {
            fixed (byte* p = buffer) {
                Interlocked.Increment(ref entered);
                read(input, p, 16);
            }
        });
        while (Volatile.Read(ref entered) < 2) Thread.Yield();
        GC.Collect();
        Console.WriteLine("returning");
        return 42;
    }
}
