// Interlocked and Volatile on native memory: C#'s `ref *p` passes an unmanaged
// address where the intrinsic declares a byref, and a null address raises
// NullReferenceException as it does on the CLR.
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static unsafe class Program
{
    public static int Main()
    {
        byte* block = (byte*)NativeMemory.AlignedAlloc(64, 16);
        try
        {
            return Run(block);
        }
        finally
        {
            NativeMemory.AlignedFree(block);
        }
    }

    static int Run(byte* block)
    {
        new Span<byte>(block, 64).Clear();
        int* i32 = (int*)block;
        long* i64 = (long*)(block + 8);
        nint* word = (nint*)(block + 16);
        short* i16 = (short*)(block + 24);
        byte* u8 = block + 26;

        if (Interlocked.Increment(ref *i32) != 1) return 1;
        if (Interlocked.Decrement(ref *i32) != 0) return 2;
        if (Interlocked.CompareExchange(ref *i32, 5, 0) != 0 || *i32 != 5) return 3;
        if (Interlocked.CompareExchange(ref *i32, 9, 0) != 5 || *i32 != 5) return 4;
        if (Interlocked.Exchange(ref *i32, 7) != 5 || *i32 != 7) return 5;
        if (Interlocked.Add(ref *i32, 3) != 10) return 6;

        if (Interlocked.Exchange(ref *i64, 1L << 40) != 0) return 7;
        if (Interlocked.Add(ref *i64, 2) != (1L << 40) + 2) return 8;
        if (Interlocked.CompareExchange(ref *i64, 4, (1L << 40) + 2) != (1L << 40) + 2 || *i64 != 4) return 9;

        if (Interlocked.Exchange(ref *word, (nint)11) != 0) return 10;
        if (Interlocked.CompareExchange(ref *word, (nint)12, (nint)11) != 11 || *word != 12) return 11;

        if (Interlocked.Exchange(ref *i16, (short)-3) != 0 || *i16 != -3) return 12;
        if (Interlocked.CompareExchange(ref *u8, (byte)200, (byte)0) != 0 || *u8 != 200) return 13;

        Volatile.Write(ref *i32, 21);
        if (Volatile.Read(ref *i32) != 21) return 14;
        Volatile.Write(ref *i64, -8L);
        if (Volatile.Read(ref *i64) != -8L) return 15;
        Volatile.Write(ref *i16, (short)300);
        if (Volatile.Read(ref *i16) != 300) return 16;
        Volatile.Write(ref *u8, (byte)9);
        if (Volatile.Read(ref *u8) != 9) return 17;

        // The same locations, addressed through a native integer.
        nint address = (nint)i32;
        if (Interlocked.Increment(ref *(int*)address) != 22) return 18;
        if (Volatile.Read(ref *(int*)address) != 22) return 19;

        int* nothing = null;
        try
        {
            Interlocked.Increment(ref *nothing);
            return 20;
        }
        catch (NullReferenceException)
        {
        }
        try
        {
            Volatile.Read(ref *nothing);
            return 21;
        }
        catch (NullReferenceException)
        {
        }
        try
        {
            Volatile.Write(ref *nothing, 1);
            return 22;
        }
        catch (NullReferenceException)
        {
        }

        return 42;
    }
}
