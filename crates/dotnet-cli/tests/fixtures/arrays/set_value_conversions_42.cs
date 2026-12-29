using System;
using System.Collections.Generic;
using System.Linq;

public enum Small : int { One = 1, Two = 2 }
public enum Wide : long { Nine = 9 }

public struct Pair
{
    public string Text;
    public int Number;
    public Pair(string text, int number) { Text = text; Number = number; }
    public override string ToString() => Text + Number;
}

public class Animal { }
public class Dog : Animal, IDisposable { public void Dispose() { } }

// What Array.SetValue converts and what it refuses, by element type.
public static unsafe class Program
{
    private static int failures;

    // `expected` is the result as text, or the exception's type and, after a colon, its ParamName.
    private static void Check(string name, string expected, Func<object?> run)
    {
        string actual;
        try { actual = Show(run()); }
        catch (ArgumentException e) when (e.ParamName != null) { actual = e.GetType().Name + ":" + e.ParamName; }
        catch (Exception e) { actual = e.GetType().Name; }
        if (actual == expected) return;
        Console.WriteLine(name + ": " + actual + ", expected " + expected);
        failures++;
    }

    private static string Show(object? value) => value switch
    {
        null => "null",
        Array array => string.Join(",", array.Cast<object?>().Select(Show)),
        _ => value.ToString()!,
    };

    private static void Store<T>(string name, string expected, object? value) =>
        Check(name, expected, () =>
        {
            Array array = new T[1];
            array.SetValue(value, 0);
            return array;
        });

    public static int Main()
    {
        const string Cast = nameof(InvalidCastException);
        const string Narrow = nameof(ArgumentException);

        Store<long>("int to long", "-3", -3);
        Store<float>("int to float", "7", 7);
        Store<double>("float to double", "1.5", 1.5f);
        Store<int>("char to int", "97", 'a');
        Store<char>("ushort to char", "a", (ushort)97);
        Store<int>("long to int", Narrow, 5L);
        Store<int>("uint to int", Narrow, 5u);
        Store<int>("double to int", Narrow, 5.0);
        Store<int>("bool to int", Narrow, true);
        Store<int>("decimal to int", Cast, 5m);
        Store<int>("string to int", Cast, "5");
        Store<int>("array to int", Cast, new int[1]);

        Store<int>("enum to int", "2", Small.Two);
        Store<long>("enum to long", "2", Small.Two);
        Store<int>("wide enum to int", Narrow, Wide.Nine);
        Store<Small>("enum to itself", "Two", Small.Two);
        Store<Small>("int to enum", Cast, 1);
        Store<Small>("enum to other enum", Cast, Wide.Nine);

        Store<nint>("nint to itself", "7", (nint)7);
        Store<nint>("int to nint", Narrow, 1);
        Store<long>("nint to long", Narrow, (nint)1);
        Store<nuint>("nint to nuint", Narrow, (nint)1);

        Store<int?>("int to int?", "5", 5);
        Store<int?>("null to int?", "null", null);
        Store<int?>("long to int?", Cast, 5L);
        Store<Pair?>("struct to nullable", "a4", new Pair("a", 4));
        Store<Pair>("struct", "a4", new Pair("a", 4));
        Store<Pair>("null to struct", "0", null);
        Store<Pair>("int to struct", Cast, 1);
        Store<KeyValuePair<string, int>>("generic struct", "[k, 1]", new KeyValuePair<string, int>("k", 1));
        Store<KeyValuePair<string, int>>("other generic struct", Cast, new KeyValuePair<string, long>("k", 1));

        Store<Animal>("derived", "Dog", new Dog());
        Store<Dog>("base", Cast, new Animal());
        Store<IDisposable>("interface", "Dog", new Dog());
        Store<IDisposable>("missing interface", Cast, "s");
        Store<object[]>("covariant array", "p", new[] { "p" });
        Store<object[]>("value array", Cast, new int[1]);
        Store<int[]>("rank", Cast, new int[1, 1]);
        Check("covariant store", Cast, () =>
        {
            Array array = new string[1];
            ((object[])array).SetValue(1, 0);
            return array;
        });

        Check("get pointer", "NotSupportedException", () => new int*[1].GetValue(0));
        Check("get pointer out of range", "IndexOutOfRangeException", () => new int*[1].GetValue(1));
        Check("set pointer", "NotSupportedException", () =>
        {
            new int*[1].SetValue(null, 0);
            return null;
        });
        return failures == 0 ? 42 : 1;
    }
}
