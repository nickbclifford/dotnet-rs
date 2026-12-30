// One thread waits in read(2), and the main thread collects. The waiting thread's locals and its pinned buffer
// survive. An object that it no longer refers to is finalized meanwhile.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program {
    [DllImport("libc")] static extern int pipe(int* fds);
    [DllImport("libc")] static extern nint read(int fd, byte* buffer, nint count);
    [DllImport("libc")] static extern nint write(int fd, byte* buffer, nint count);

    sealed class Tracked { ~Tracked() => finalized = true; }

    static volatile bool finalized, entered, returned;
    static object shared;
    static int input, result;

    static void MakeGarbage() => new Tracked();

    static void Read() {
        var kept = new object[] { "kept", new int[] { 1, 2, 3 } };
        var buffer = new byte[16];
        MakeGarbage();
        nint count;
        entered = true;
        fixed (byte* p = buffer) count = read(input, p, 16);
        returned = true;
        if (count != 4 || buffer[0] != 10 || buffer[3] != 40 || buffer[4] != 0) result = 1;
        else if ((string)kept[0] != "kept" || ((int[])kept[1])[2] != 3) result = 2;
        else result = 42;
    }

    public static int Main() {
        int* fds = stackalloc int[2];
        if (pipe(fds) != 0) return 3;
        input = fds[0];
        var reader = new Thread(Read);
        reader.Start();
        while (!entered) Thread.Yield();

        // The reader cannot return before the write below.
        for (int i = 0; i < 5; i++) {
            for (int j = 0; j < 2000; j++) shared = new byte[64];
            GC.Collect();
        }
        for (int i = 0; i < 1000 && !finalized; i++) {
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
        if (!finalized) return 4;
        if (returned) return 5;

        byte* data = stackalloc byte[4] { 10, 20, 30, 40 };
        if (write(fds[1], data, 4) != 4) return 6;
        reader.Join();
        return result;
    }
}
