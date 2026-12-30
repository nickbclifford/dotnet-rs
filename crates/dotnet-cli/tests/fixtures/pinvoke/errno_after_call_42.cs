// A second P/Invoke reads the errno that the first one left, which is what LibraryImport stubs do.
using System;
using System.Runtime.InteropServices;

public static class Program {
    [DllImport("libc")] static extern int close(int fd);
    [DllImport("libc")] static extern int chdir(byte[] path);
    [DllImport("libSystem.Native", EntryPoint = "SystemNative_GetErrNo")] static extern int GetErrNo();
    [DllImport("libSystem.Native", EntryPoint = "SystemNative_SetErrNo")] static extern void SetErrNo(int error);

    public static int Main() {
        var missing = new byte[] { (byte)'/', (byte)'n', (byte)'o', (byte)'n', (byte)'e', 0 };
        // The first pass loads the libraries, which can change errno between two calls.
        for (int pass = 0; pass < 2; pass++) {
            int closed = close(-1), closeError = GetErrNo();
            int changed = chdir(missing), chdirError = GetErrNo(), again = Marshal.GetLastSystemError();
            SetErrNo(0);
            int cleared = GetErrNo();
            if (pass == 0) continue;
            if (closed != -1 || closeError != 9) return 1;
            if (changed != -1 || chdirError != 2 || again != 2) return 2;
            if (cleared != 0) return 3;
        }
        return 42;
    }
}
