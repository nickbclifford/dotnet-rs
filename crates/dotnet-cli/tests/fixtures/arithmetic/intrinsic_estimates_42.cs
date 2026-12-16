using System;
using System.Numerics;

public static class Program
{
    // CoreLib's estimate APIs may use architecture-specific instructions. These tolerances accept
    // the expected approximation error (2e-5 relative for double, 5e-4 for float) without requiring
    // bit-identical results from different CLR hosts.
    private static bool Close(double actual, double expected, double relativeTolerance)
    {
        if (double.IsNaN(expected)) return double.IsNaN(actual);
        if (double.IsInfinity(expected)) return actual == expected;
        return double.IsFinite(actual)
            && Math.Abs(actual - expected) <= Math.Max(1.0, Math.Abs(expected)) * relativeTolerance;
    }

    public static int Main()
    {
        if (!Close(double.ReciprocalEstimate(3.0), 1.0 / 3.0, 2e-5)) return 1;
        if (!Close(double.ReciprocalSqrtEstimate(9.0), 1.0 / 3.0, 2e-5)) return 2;
        if (!Close(double.MultiplyAddEstimate(1.25, 3.0, -0.5), 3.25, 2e-5)) return 3;
        if (!Close(float.ReciprocalEstimate(3.0f), 1.0f / 3.0f, 5e-4)) return 4;
        if (!Close(float.ReciprocalSqrtEstimate(9.0f), 1.0f / 3.0f, 5e-4)) return 5;
        if (!Close(float.MultiplyAddEstimate(1.25f, 3.0f, -0.5f), 3.25f, 5e-4)) return 6;

        if (double.ReciprocalEstimate(double.PositiveInfinity) != 0.0) return 7;
        if (!double.IsPositiveInfinity(double.ReciprocalEstimate(0.0))) return 8;
        if (!double.IsNaN(double.ReciprocalSqrtEstimate(-1.0))) return 9;
        if (float.ReciprocalEstimate(float.PositiveInfinity) != 0.0f) return 10;
        if (!float.IsPositiveInfinity(float.ReciprocalEstimate(0.0f))) return 11;
        if (!float.IsNaN(float.ReciprocalSqrtEstimate(-1.0f))) return 12;

        // Primitive out-of-range behavior is platform-dependent; stick to in-range inputs.
        if (double.ConvertToIntegerNative<sbyte>(42.9) != 42) return 13;
        if (double.ConvertToIntegerNative<byte>(42.9) != 42) return 14;
        if (double.ConvertToIntegerNative<short>(-42.9) != -42) return 15;
        if (double.ConvertToIntegerNative<ushort>(42.9) != 42) return 16;
        if (double.ConvertToIntegerNative<int>(-42.9) != -42) return 17;
        if (double.ConvertToIntegerNative<uint>(42.9) != 42) return 18;
        if (double.ConvertToIntegerNative<long>(-42.9) != -42) return 19;
        if (double.ConvertToIntegerNative<ulong>(42.9) != 42) return 20;
        if (double.ConvertToIntegerNative<nint>(-42.9) != -42) return 21;
        if (double.ConvertToIntegerNative<nuint>(42.9) != 42) return 22;
        if (float.ConvertToIntegerNative<sbyte>(42.9f) != 42) return 23;
        if (float.ConvertToIntegerNative<byte>(42.9f) != 42) return 24;
        if (float.ConvertToIntegerNative<short>(-42.9f) != -42) return 25;
        if (float.ConvertToIntegerNative<ushort>(42.9f) != 42) return 26;
        if (float.ConvertToIntegerNative<int>(-42.9f) != -42) return 27;
        if (float.ConvertToIntegerNative<uint>(42.9f) != 42) return 28;
        if (float.ConvertToIntegerNative<long>(-42.9f) != -42) return 29;
        if (float.ConvertToIntegerNative<ulong>(42.9f) != 42) return 30;
        if (float.ConvertToIntegerNative<nint>(-42.9f) != -42) return 31;
        if (float.ConvertToIntegerNative<nuint>(42.9f) != 42) return 32;

        if (double.ConvertToIntegerNative<Int128>(-42.9) != (Int128)(-42)) return 33;
        if (double.ConvertToIntegerNative<UInt128>(42.9) != (UInt128)42) return 34;
        if (float.ConvertToIntegerNative<Int128>(-42.9f) != (Int128)(-42)) return 35;
        if (float.ConvertToIntegerNative<UInt128>(42.9f) != (UInt128)42) return 36;
        if (double.ConvertToIntegerNative<BigInteger>(-42.9) != new BigInteger(-42)) return 37;
        if (double.ConvertToIntegerNative<BigInteger>(42.9) != new BigInteger(42)) return 38;
        if (float.ConvertToIntegerNative<BigInteger>(-42.9f) != new BigInteger(-42)) return 39;
        if (float.ConvertToIntegerNative<BigInteger>(42.9f) != new BigInteger(42)) return 40;

        // Non-primitive destinations use CoreLib's saturating fallback, even for Native.
        if (double.ConvertToIntegerNative<Int128>(double.PositiveInfinity) != Int128.MaxValue) return 41;
        if (float.ConvertToIntegerNative<UInt128>(float.NegativeInfinity) != UInt128.Zero) return 43;
        if (double.ConvertToIntegerNative<UInt128>(-1.0) != UInt128.Zero) return 44;
        try
        {
            _ = float.ConvertToIntegerNative<BigInteger>(float.PositiveInfinity);
            return 45;
        }
        catch (OverflowException) { }

        return 42;
    }
}
