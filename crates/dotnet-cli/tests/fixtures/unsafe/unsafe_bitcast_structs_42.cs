using System;
using System.Runtime.CompilerServices;

public static class Program
{
    struct FourLongs { public long A, B, C, D; }
    struct EightInts { public int A, B, C, D, E, F, G, H; }
    struct TwoInts { public int Lo, Hi; }
    struct Holder { public object Ref; public long Tag; }
    struct OtherHolder { public object Value; public long Id; }

    public static int Main()
    {
        // A 32-byte struct to another struct of the same size.
        var longs = new FourLongs { A = 1L | (2L << 32), B = 3L | (4L << 32), C = 5, D = -1 };
        EightInts ints = Unsafe.BitCast<FourLongs, EightInts>(longs);
        if (ints.A != 1 || ints.B != 2 || ints.C != 3 || ints.D != 4
            || ints.E != 5 || ints.F != 0 || ints.G != -1 || ints.H != -1)
        {
            return 1;
        }

        // A struct to a scalar and back.
        long packed = Unsafe.BitCast<TwoInts, long>(new TwoInts { Lo = 7, Hi = 9 });
        if (packed != (7L | (9L << 32)))
        {
            return 2;
        }
        TwoInts unpacked = Unsafe.BitCast<long, TwoInts>(packed);
        if (unpacked.Lo != 7 || unpacked.Hi != 9)
        {
            return 3;
        }

        // A reference survives the cast and a collection.
        var holder = new Holder { Ref = new string('x', 3), Tag = 11 };
        OtherHolder other = Unsafe.BitCast<Holder, OtherHolder>(holder);
        holder = default;
        GC.Collect();
        if (!(other.Value is string text && text == "xxx") || other.Id != 11)
        {
            return 4;
        }

        // Types of different sizes are rejected.
        try
        {
            Unsafe.BitCast<TwoInts, int>(unpacked);
            return 5;
        }
        catch (NotSupportedException)
        {
        }

        return 42;
    }
}
