using System;

[Flags]
enum Access : int
{
    None = 0,
    Read = 1,
    Write = 2,
    ReadWrite = Read | Write,
    Execute = 4
}

[Flags]
enum WideFlags : ulong
{
    None = 0,
    Low = 1,
    Middle = 0x100,
    High = 0x8000000000000000
}

enum EnumInfoCacheProbe : ushort
{
    Last = 20,
    First = 1,
    Middle = 5
}

[Flags]
enum SignedStorage : sbyte
{
    Negative = -1,
    Zero = 0,
    Positive = 1,
    HighBit = -128
}

enum Aliased
{
    A = 1,
    AliasA = 1,
    AliasAgain = 1,
    B = 2,
    C = 3
}

[Flags]
enum SignedAliases : sbyte
{
    None = 0,
    A = 1,
    AliasA = 1,
    B = 2,
    C = 4,
    Neg = -128
}

enum ManyWithAliases
{
    M0 = 0,
    M1 = 1,
    M2 = 2,
    M3 = 3,
    M4 = 4,
    M5 = 5,
    M6 = 6,
    M7 = 7,
    M8 = 8,
    M9 = 9,
    M10 = 10,
    M11 = 11,
    M12 = 12,
    M13 = 13,
    M14 = 14,
    M15 = 15,
    M16 = 16,
    M17 = 17,
    M18 = 18,
    M19 = 19,
    M20 = 20,
    M21 = 21,
    M22 = 22,
    M23 = 23,
    M24 = 24,
    M25 = 25,
    M26 = 26,
    M27 = 27,
    M28 = 28,
    M29 = 29,
    M30 = 30,
    Ten = 10,
    TenAgain = 10,
    TenOnceMore = 10,
    Big = 100
}

enum Reversed
{
    R0 = 20,
    R1 = 19,
    R2 = 18,
    R3 = 17,
    R4 = 16,
    R5 = 15,
    R6 = 14,
    R7 = 13,
    R8 = 12,
    R9 = 11,
    R10 = 10,
    R11 = 9,
    R12 = 8,
    R13 = 7,
    R14 = 6,
    R15 = 5,
    R16 = 4,
    R17 = 3,
    R18 = 2,
    R19 = 1,
    R20 = 0,
    RA = 5,
    RB = 5
}

[Flags]
enum ZeroAliases : byte
{
    None = 0,
    Empty = 0,
    One = 1,
    Four = 4
}

[Flags]
enum NoZero : ulong
{
    One = 1,
    Two = 2
}

enum Sequential : short
{
    Zero,
    One,
    Two
}

public class Program
{
    private const int WarmupIterations = 25_000;
    private const int TimedIterations = 500_000;

    private static int RunToStringWorkload()
    {
        Access value = Access.Write;
        int sink = 0;
        for (int i = 0; i < WarmupIterations; i++)
            sink += value.ToString().Length;
        for (int i = 0; i < TimedIterations; i++)
            sink += value.ToString().Length;

        // The caller takes repeated process timings; the hot loop deliberately performs no I/O.
        Console.WriteLine(sink);
        return sink == 2_625_000 ? 42 : 1;
    }

    public static int Main()
    {
        if (Environment.GetEnvironmentVariable("DOTNET_RS_ENUM_BENCH") == "1")
            return RunToStringWorkload();

        if (Access.Write.ToString() != "Write")
            return 1;
        if ((Access.Read | Access.Write).ToString("G") != "ReadWrite")
            return 17;
        if ((Access.Write | Access.Execute).ToString("G") != "Write, Execute")
            return 2;
        if ((Access.Write | Access.Execute).ToString("F") != "Write, Execute")
            return 3;
        if (Enum.Parse<Access>("read, write", ignoreCase: true) != (Access.Read | Access.Write))
            return 4;
        if (!Enum.TryParse("Write", out Access parsed) || parsed != Access.Write)
            return 5;
        if (!(Access.Read | Access.Execute).HasFlag(Access.Execute))
            return 6;
        if ((Access.Read | Access.Execute).HasFlag(Access.Write))
            return 7;

        Access undefined = (Access)8;
        if (undefined.ToString("G") != "8" || undefined.ToString("D") != "8")
            return 8;
        if (undefined.ToString("X") != "00000008")
            return 9;
        if (Access.Write.ToString("D") != "2" || Access.Write.ToString("X") != "00000002")
            return 10;

        WideFlags wide = WideFlags.Low | WideFlags.High;
        if (wide.ToString("F") != "Low, High")
            return 11;
        if (Enum.GetValues<WideFlags>()[0] != WideFlags.None
            || Enum.GetValues<WideFlags>()[^1] != WideFlags.High)
            return 12;

        // Populate the values-only entry before asking for names. The second lookup must fill names.
        _ = Enum.GetValues<EnumInfoCacheProbe>();
        string[] names = Enum.GetNames<EnumInfoCacheProbe>();
        if (string.Join(',', names) != "First,Middle,Last")
            return 13;

        if (SignedStorage.Negative.ToString() != "Negative")
            return 15;
        if (string.Join(',', Enum.GetNames<SignedStorage>()) != "Zero,Positive,HighBit,Negative")
            return 16;

        foreach (var value in new[] { Access.None, Access.ReadWrite, Access.Write | Access.Execute, undefined })
            if (value.ToString() != value.ToString("G")) return 18;
        var signedCombined = SignedStorage.HighBit | SignedStorage.Positive;
        if (signedCombined.ToString() != "Positive, HighBit" || signedCombined.ToString("G") != "Positive, HighBit")
            return 19;
        var signedUndefined = (SignedStorage)(-2);
        if (signedUndefined.ToString() != "-2" || signedUndefined.ToString("G") != "-2")
            return 20;

        // Duplicate-valued members: "G" and ToString() take the first sorted name; "F" builds
        // the flag string from the highest matching index, so it takes the last alias.
        if (Aliased.A.ToString() != "A" || Aliased.AliasAgain.ToString() != "A")
            return 21;
        if (Aliased.A.ToString("G") != "A" || Aliased.A.ToString("F") != "AliasAgain")
            return 22;
        if (Enum.GetName(Aliased.AliasA) != "A" || $"{Aliased.AliasAgain}" != "A")
            return 23;
        if (string.Join(',', Enum.GetNames<Aliased>()) != "A,AliasA,AliasAgain,B,C")
            return 24;
        foreach (var value in new[] { (SignedAliases)0, (SignedAliases)1, (SignedAliases)3, (SignedAliases)8, (SignedAliases)(-2), (SignedAliases)(-128), (SignedAliases)(-127) })
            Console.WriteLine($"{value}/{value:G}/{value:F}/{value:D}/{value:X}");

        // Enum.ToString() and "G" choose the same member on each search path: sequential indexing,
        // IndexOf up to 32 values, binary search beyond that, and the [Flags] scans.
        foreach (var value in new[] { ManyWithAliases.M9, ManyWithAliases.Ten, ManyWithAliases.TenOnceMore, ManyWithAliases.M30, ManyWithAliases.Big, (ManyWithAliases)50, (ManyWithAliases)(-1) })
        {
            if (value.ToString() != value.ToString("G")) return 35;
            Console.WriteLine($"{value}|{value:F}");
        }
        // More than 16 unsorted members are ordered by an unstable sort, which decides the alias.
        Console.WriteLine(string.Join(',', Enum.GetNames<ManyWithAliases>()));
        Console.WriteLine(string.Join(',', Enum.GetNames<Reversed>()));
        foreach (var value in new[] { Reversed.R15, Reversed.R0, Reversed.R20 })
        {
            if (value.ToString() != value.ToString("G")) return 40;
            Console.WriteLine($"{value}|{value:F}|{Enum.GetName(value)}");
        }
        foreach (var value in new[] { (ZeroAliases)0, (ZeroAliases)1, (ZeroAliases)5, (ZeroAliases)3, (ZeroAliases)255 })
        {
            if (value.ToString() != value.ToString("G")) return 36;
            Console.WriteLine($"{value}|{value:F}");
        }
        foreach (var value in new[] { (NoZero)0, (NoZero)3, (NoZero)4, (NoZero)ulong.MaxValue })
        {
            if (value.ToString() != value.ToString("G")) return 37;
            Console.WriteLine($"{value}|{value:F}");
        }
        foreach (var value in new[] { Sequential.Zero, Sequential.Two, (Sequential)3, (Sequential)(-1) })
        {
            if (value.ToString() != value.ToString("G")) return 38;
            Console.WriteLine($"{value}|{value:F}");
        }
        foreach (var value in new[] { (SignedAliases)0, (SignedAliases)1, (SignedAliases)3, (SignedAliases)8, (SignedAliases)(-2), (SignedAliases)(-128), (SignedAliases)(-127) })
            if (value.ToString() != value.ToString("G")) return 39;

        // The non-generic overloads validate the Type argument and box the parsed value from it.
        Type accessType = typeof(Access);
        if (!Enum.Parse(accessType, "Read, Execute").Equals(Access.Read | Access.Execute))
            return 25;
        if (!Enum.Parse(accessType, "write", ignoreCase: true).Equals(Access.Write))
            return 26;
        if (!Enum.Parse(accessType, "6").Equals(Access.Write | Access.Execute))
            return 27;
        if (!Enum.TryParse(accessType, "Execute", out object? parsedObject) || !parsedObject!.Equals(Access.Execute))
            return 28;
        if (Enum.TryParse(accessType, "Missing", out object? missing) || missing is not null)
            return 29;
        try
        {
            Enum.Parse(accessType, "Missing");
            return 30;
        }
        catch (ArgumentException)
        {
        }
        try
        {
            Enum.Parse(typeof(int), "1");
            return 31;
        }
        catch (ArgumentException)
        {
        }
        object signedParsed = Enum.Parse(typeof(SignedStorage), "-2");
        if (signedParsed is not SignedStorage || signedParsed.ToString() != "-2")
            return 32;
        if (!Enum.Parse(typeof(WideFlags), "High, Low").Equals(WideFlags.Low | WideFlags.High))
            return 33;
        if (!Enum.ToObject(accessType, 3).Equals(Access.ReadWrite) || Enum.ToObject(typeof(SignedStorage), -128).ToString() != "HighBit")
            return 34;
        Console.WriteLine($"{Enum.Parse(typeof(Aliased), "AliasAgain")}|{Enum.ToObject(typeof(WideFlags), 0x101UL)}|{Enum.Format(accessType, Access.Write | Access.Execute, "D")}");

        var previousCulture = System.Globalization.CultureInfo.CurrentCulture;
        try
        {
            var culture = (System.Globalization.CultureInfo)System.Globalization.CultureInfo.InvariantCulture.Clone();
            culture.NumberFormat.NegativeSign = "NEG";
            System.Globalization.CultureInfo.CurrentCulture = culture;
            var unnamed = (DayOfWeek)(-2);
            Console.WriteLine(unnamed.ToString());
            if (unnamed.ToString() != "NEG2" || unnamed.ToString() != unnamed.ToString("D"))
                return 41;
        }
        finally
        {
            System.Globalization.CultureInfo.CurrentCulture = previousCulture;
        }
        return 42;
    }
}
