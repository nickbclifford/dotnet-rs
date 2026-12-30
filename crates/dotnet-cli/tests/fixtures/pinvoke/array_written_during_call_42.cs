// A thread waits in read(2) with an array of the main thread as its buffer. The main thread writes to that
// array first, and only then to the pipe.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pipe(int[] fds);
    [DllImport("libc")] static extern nint read(int fd, byte[] buffer, nint count);
    [DllImport("libc", EntryPoint = "read")] static extern nint ReadRef(int fd, ref byte buffer, nint count);
    [DllImport("libc")] static extern nint write(int fd, byte[] buffer, nint count);
    [DllImport("libc")] static extern int close(int fd);

    static bool Run(Func<int, byte[], nint> readInto, byte[] expected) {
        var fds = new int[2];
        if (pipe(fds) != 0) return false;
        var buffer = new byte[12];
        nint count = 0;
        using var ready = new ManualResetEventSlim();
        var reader = new Thread(() => {
            ready.Set();
            count = readInto(fds[0], buffer);
        });
        reader.Start();
        ready.Wait();
        // Long enough for the reader to enter read(2). The result is the same if it has not.
        Thread.Sleep(100);
        buffer[8] = 7;
        if (write(fds[1], new byte[] { 10, 20, 30, 40 }, 4) != 4) return false;
        reader.Join();
        return count == 4 && buffer.AsSpan().SequenceEqual(expected) && close(fds[0]) == 0 && close(fds[1]) == 0;
    }

    public static int Main() {
        if (!Run((fd, buffer) => read(fd, buffer, 4), new byte[] { 10, 20, 30, 40, 0, 0, 0, 0, 7, 0, 0, 0 })) return 1;
        // Native code writes four bytes from the referenced element on.
        if (!Run((fd, buffer) => ReadRef(fd, ref buffer[2], 4), new byte[] { 0, 0, 10, 20, 30, 40, 0, 0, 7, 0, 0, 0 })) return 2;
        return 42;
    }
}
