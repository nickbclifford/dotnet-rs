// A float argument has four bytes, although it is a wider floating-point value on the evaluation stack.
using System;
using System.Runtime.InteropServices;

public static class Program {
    [DllImport("libm.so.6")] static extern float sqrtf(float value);
    [DllImport("libm.so.6")] static extern float powf(float value, float exponent);
    [DllImport("libm.so.6")] static extern double pow(double value, double exponent);
    [DllImport("libm.so.6")] static extern float ldexpf(float value, int exponent);

    public static int Main() {
        if (sqrtf(16) != 4) return 1;
        if (powf(2, 3) != 8 || pow(2, 3) != 8) return 2;
        if (ldexpf(0.1f, 1) != 0.2f) return 3;
        if (!float.IsNaN(sqrtf(-1)) || sqrtf(float.PositiveInfinity) != float.PositiveInfinity) return 4;
        return (int)sqrtf(42 * 42);
    }
}
