using System.Collections.Generic;

public enum SignedStorage : long
{
    Min = long.MinValue,
    One = 1,
    Two = 2
}

public enum UnsignedStorage : ulong
{
    High = 0x8000000000000000UL,
    Max = ulong.MaxValue,
    Other = 1
}

public enum SignedByteStorage : sbyte
{
    Negative = -1,
    Positive = 1
}

public enum UnsignedByteStorage : byte
{
    Max = byte.MaxValue,
    Other = 1
}

public static class Program
{
    public static int Main()
    {
        var signed = EqualityComparer<SignedStorage>.Default;
        var unsigned = EqualityComparer<UnsignedStorage>.Default;
        var signedByte = EqualityComparer<SignedByteStorage>.Default;
        var unsignedByte = EqualityComparer<UnsignedByteStorage>.Default;
        bool ok = signed.Equals(SignedStorage.Min, SignedStorage.Min)
            && !signed.Equals(SignedStorage.Min, SignedStorage.One)
            && signed.Equals(SignedStorage.One, SignedStorage.One)
            && unsigned.Equals(UnsignedStorage.High, UnsignedStorage.High)
            && !unsigned.Equals(UnsignedStorage.High, UnsignedStorage.Max)
            && unsigned.Equals(UnsignedStorage.Max, UnsignedStorage.Max)
            && signedByte.Equals(SignedByteStorage.Negative, SignedByteStorage.Negative)
            && !signedByte.Equals(SignedByteStorage.Negative, SignedByteStorage.Positive)
            && unsignedByte.Equals(UnsignedByteStorage.Max, UnsignedByteStorage.Max)
            && !unsignedByte.Equals(UnsignedByteStorage.Max, UnsignedByteStorage.Other);
        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
