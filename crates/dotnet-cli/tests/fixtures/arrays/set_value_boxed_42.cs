using System;

public struct Sample
{
    public string Text;
    public int Number;
    public Sample(string text, int number) { Text = text; Number = number; }
}

public enum Number : short { Nine = 9 }
public enum OtherNumber : short { Nine = 9 }

public static class Program
{
    private static void Store(Array array, object? value)
    {
        try { array.SetValue(value, 0); Console.WriteLine("ok"); }
        catch (Exception error) { Console.WriteLine(error.GetType().Name); }
    }

    public static int Main()
    {
        var numbers = new int[1];
        Store(numbers, 42);
        Console.WriteLine(numbers[0]);
        Store(numbers, (short)3);
        Console.WriteLine(numbers[0]);
        Store(numbers, null);
        Console.WriteLine(numbers[0]);
        Store(numbers, "bad");
        Store(numbers, numbers);
        Store(numbers, new int[1]);
        Store(numbers, Number.Nine);
        Console.WriteLine(numbers[0]);
        var enums = new Number[1];
        Store(enums, Number.Nine);
        Store(enums, (short)0);
        Store(enums, OtherNumber.Nine);
        Console.WriteLine((short)enums[0]);
        var values = new Sample[1];
        Store(values, new Sample("a", 9));
        Console.WriteLine(values[0].Text + ":" + values[0].Number);
        return 42;
    }
}
