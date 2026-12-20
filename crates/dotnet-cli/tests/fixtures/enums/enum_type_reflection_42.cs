using System;

enum Signed : sbyte { Negative = -1, High = -128, Zero = 0, One = 1 }
enum Wide : ulong { High = 0x8000000000000000, Last = ulong.MaxValue, One = 1, Zero = 0 }
enum Other : sbyte { One = 1 }

public static class Program
{
    static string Error(Action action)
    {
        try { action(); return "none"; }
        catch (Exception ex) { return ex.GetType().Name; }
    }
    static void Inspect(Type type, object value, object underlying)
    {
        Console.WriteLine(type.GetEnumUnderlyingType().Name);
        Console.WriteLine(string.Join(",", type.GetEnumNames()));
        Console.WriteLine(string.Join(",", Enum.GetNames(type)));
        Console.WriteLine(string.Join(",", Enum.GetValues(type).GetType().GetElementType()!.Name, type.GetEnumValues().Length));
        if (type == typeof(Signed))
        {
            var values = (Signed[])Enum.GetValues(type);
            Console.WriteLine($"{values[0]},{values[1]},{values[2]},{values[3]}");
        }
        else
        {
            var values = (Wide[])Enum.GetValues(type);
            Console.WriteLine($"{values[0]},{values[1]},{values[2]},{values[3]}");
        }
        var raw = type.GetEnumValuesAsUnderlyingType();
        Console.WriteLine(raw.GetType().GetElementType()!.Name + ":" + string.Join(",", ToStrings(raw)));
        Console.WriteLine(type.GetEnumName(value) + ":" + Enum.GetName(type, underlying));
        Console.WriteLine(type.IsEnumDefined(value) + ":" + Enum.IsDefined(type, underlying) + ":" + type.IsEnumDefined("Zero"));
        Console.WriteLine(type.IsEnumDefined("missing") + ":" + (type.GetEnumName(42) == null));
        var first = type.GetEnumNames(); first[0] = "mutated";
        var array = type.GetEnumValuesAsUnderlyingType();
        if (array is sbyte[] small) small[0] = 99;
        else ((ulong[])array)[0] = 99;
        Console.WriteLine((type.GetEnumNames()[0] != "mutated") + ":" +
            (type == typeof(Signed) ? ((sbyte[])type.GetEnumValuesAsUnderlyingType())[0] == 0 : ((ulong[])type.GetEnumValuesAsUnderlyingType())[0] == 0));
    }
    static string[] ToStrings(Array values)
    {
        var strings = new string[values.Length];
        for (int i = 0; i < values.Length; i++) strings[i] = values is sbyte[] small ? small[i].ToString() : ((ulong[])values)[i].ToString();
        return strings;
    }
    public static int Main()
    {
        Inspect(typeof(Signed), Signed.Negative, (sbyte)-1);
        Inspect(typeof(Wide), Wide.High, 0x8000000000000000UL);
        Console.WriteLine(Error(() => typeof(int).GetEnumNames()));
        Console.WriteLine(Error(() => typeof(Signed).IsEnumDefined(1)));
        Console.WriteLine(Error(() => typeof(Signed).IsEnumDefined(Other.One)));
        Console.WriteLine(Error(() => typeof(Signed).GetEnumName("Zero")));
        Console.WriteLine(Error(() => typeof(Signed).IsEnumDefined(null!)));
        return 42;
    }
}
