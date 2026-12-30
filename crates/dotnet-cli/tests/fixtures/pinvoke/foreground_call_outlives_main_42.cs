// A foreground thread is in a native call when Main returns. The process waits for the call and for the code after
// it, although a background thread is in a call that never returns.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Program {
    [DllImport("libc")] static extern int pause();
    [DllImport("libc")] static extern int usleep(uint us);

    static volatile bool entered;

    public static int Main() {
        new Thread(() => pause()) { IsBackground = true }.Start();
        new Thread(() => {
            entered = true;
            usleep(100_000);
            GC.Collect();
            Environment.ExitCode = 42;
        }).Start();
        while (!entered) Thread.Yield();
        return 1;
    }
}
