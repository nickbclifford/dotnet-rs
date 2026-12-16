using System;
using System.Runtime.CompilerServices;

public static class Program
{
    private struct ReferenceValue
    {
        public object Reference;
        public int Number;
    }

    public static int Main()
    {
        object boxed = 12;
        ref int unboxed = ref Unsafe.Unbox<int>(boxed);
        unboxed = 42;
        if ((int)boxed != 42) return 1;

        try
        {
            _ = Unsafe.Unbox<int>((object)12L);
            return 2;
        }
        catch (InvalidCastException)
        {
        }

        try
        {
            _ = Unsafe.Unbox<int>(null!);
            return 3;
        }
        catch (NullReferenceException)
        {
        }

        int source = 17;
        int destination = 0;
        unsafe
        {
            void* destinationPointer = Unsafe.AsPointer(ref destination);
            Unsafe.Copy(destinationPointer, ref source);
            if (destination != 17) return 4;

            destination = 0;
            void* sourcePointer = Unsafe.AsPointer(ref source);
            Unsafe.Copy(ref destination, sourcePointer);
        }
        if (destination != 17) return 5;

        var referenceSource = new ReferenceValue { Reference = new object(), Number = 42 };
        ReferenceValue referenceCopy = default;
        unsafe
        {
            void* sourcePointer = Unsafe.AsPointer(ref referenceSource);
            Unsafe.Copy(ref referenceCopy, sourcePointer);
        }
        GC.Collect();
        if (!ReferenceEquals(referenceCopy.Reference, referenceSource.Reference)
            || referenceCopy.Number != 42)
        {
            return 6;
        }

        var referenceDestination = new ReferenceValue { Reference = new object(), Number = 1 };
        unsafe
        {
            void* destinationPointer = Unsafe.AsPointer(ref referenceDestination);
            Unsafe.Copy(destinationPointer, ref referenceCopy);
        }
        GC.Collect();
        if (!ReferenceEquals(referenceDestination.Reference, referenceCopy.Reference)
            || referenceDestination.Number != 42)
        {
            return 7;
        }

        return 42;
    }
}
