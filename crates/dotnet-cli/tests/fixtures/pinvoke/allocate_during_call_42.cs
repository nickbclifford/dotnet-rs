// The main thread allocates enough for the VM to collect on its own while another thread waits in read(2).
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pipe(int[] fds);
    [DllImport("libc")] static extern nint read(int fd, byte[] buffer, nint count);
    [DllImport("libc")] static extern nint write(int fd, byte[] buffer, nint count);

    static volatile bool entered, returned;
    static object shared;

    static WeakReference Garbage() => new WeakReference(new byte[64]);

    public static int Main() {
        var fds = new int[2];
        if (pipe(fds) != 0) return 1;
        var buffer = new byte[4];
        var reader = new Thread(() => {
            entered = true;
            read(fds[0], buffer, 4);
            returned = true;
        });
        reader.Start();
        while (!entered) Thread.Yield();

        var garbage = Garbage();
        for (int i = 0; i < 100_000 && garbage.IsAlive; i++) shared = new byte[4096];
        if (garbage.IsAlive) return 2;
        if (returned) return 3;

        if (write(fds[1], new byte[] { 1, 2, 3, 4 }, 4) != 4) return 4;
        reader.Join();
        return buffer[3] == 4 ? 42 : 5;
    }
}
