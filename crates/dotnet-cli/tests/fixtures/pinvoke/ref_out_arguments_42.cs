// `ref` and `out` arguments give native code the address of the variable they refer to.
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

public static class Program {
    [DllImport("libc")] static extern long time(out long now);
    [DllImport("libc", EntryPoint = "time")] static extern long TimeRef(ref long now);
    [DllImport("libm.so.6")] static extern double frexp(double value, out int exponent);
    [DllImport("libm.so.6")] static extern double modf(double value, ref double whole);
    [DllImport("libc")] static extern int pipe(ref int fds);
    [DllImport("libc")] static extern nint write(int fd, ref byte buffer, nint count);
    [DllImport("libc")] static extern nint read(int fd, ref byte buffer, nint count);
    [DllImport("libc")] static extern int close(int fd);

    struct Pair { public int Before; public int Exponent; public int After; }
    sealed class Box { public double Before = 1; public double Whole; public double After = 3; }

    static double whole;

    public static int Main() {
        long result = time(out long now);
        if (result <= 0 || now != result) return 1;
        if (TimeRef(ref Unsafe.NullRef<long>()) <= 0) return 2;

        // The neighbours of a 4-byte target keep their values.
        var pair = new Pair { Before = 5, After = 6 };
        if (frexp(48, out pair.Exponent) != 0.75) return 3;
        if (pair.Before != 5 || pair.Exponent != 6 || pair.After != 6) return 4;

        var box = new Box();
        if (modf(2.5, ref box.Whole) != 0.5 || box.Whole != 2 || box.Before != 1 || box.After != 3) return 5;
        if (modf(7.25, ref whole) != 0.25 || whole != 7) return 6;

        // Native code indexes past the element that the argument refers to.
        var fds = new int[2];
        if (pipe(ref fds[0]) != 0 || fds[1] <= fds[0]) return 7;
        var sent = new byte[] { 0, 10, 20, 30, 40 };
        var received = new byte[8];
        if (write(fds[1], ref sent[1], 4) != 4 || read(fds[0], ref received[2], 4) != 4) return 8;
        if (!received.AsSpan().SequenceEqual(new byte[] { 0, 0, 10, 20, 30, 40, 0, 0 })) return 9;
        return close(fds[0]) == 0 && close(fds[1]) == 0 ? 42 : 10;
    }
}
