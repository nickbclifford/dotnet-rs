using System;
using System.Collections;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.CompilerServices;

public interface IBase { }
public interface IDerived : IBase { }
public class Item : IDerived { }
public struct Value : IBase { }
public enum Letter { A }

// Type.IsAssignableFrom, IsInstanceOfType and the cast instructions agree, for arrays and variance too.
public static class Program
{
    private static int failures;

    private static void Yes<TTarget, TSource>(TSource instance, [CallerLineNumber] int line = 0) => Check<TTarget>(true, typeof(TSource), instance, line);
    private static void No<TTarget, TSource>(TSource instance, [CallerLineNumber] int line = 0) => Check<TTarget>(false, typeof(TSource), instance, line);

    private static void Check<TTarget>(bool expected, Type source, object instance, int line)
    {
        var target = typeof(TTarget);
        var actual = (target.IsAssignableFrom(source), target.IsInstanceOfType(instance), instance is TTarget);
        if (actual == (expected, expected, expected)) return;
        Console.WriteLine($"line {line}: {target} from {source}: {actual}, expected {expected}");
        failures++;
    }

    private static void Same(bool expected, Type target, Type source, [CallerLineNumber] int line = 0)
    {
        if (target.IsAssignableFrom(source) == expected) return;
        Console.WriteLine($"line {line}: {target} from {source}, expected {expected}");
        failures++;
    }

    public static int Main()
    {
        Yes<object, Item>(new Item());
        Yes<IBase, Item>(new Item());
        Yes<IBase, Value>(new Value());
        Yes<ValueType, Letter>(Letter.A);
        Yes<Enum, Letter>(Letter.A);
        No<int, Letter>(Letter.A);
        No<IDerived, Value>(new Value());

        Yes<object[], string[]>(new string[1]);
        Yes<IBase[], Item[]>(new Item[1]);
        Yes<int[], uint[]>(new uint[1]);
        Yes<int[], Letter[]>(new Letter[1]);
        Yes<object[,], string[,]>(new string[1, 1]);
        Yes<object[][], string[][]>(new string[1][]);
        Yes<Array, int[,]>(new int[1, 1]);
        Yes<IList, int[,]>(new int[1, 1]);
        No<object[], int[]>(new int[1]);
        No<IBase[], Value[]>(new Value[1]);
        No<object[], string[,]>(new string[1, 1]);
        No<string[], object[]>(new object[1]);

        Yes<IEnumerable<int>, int[]>(new int[1]);
        Yes<IEnumerable<object>, string[]>(new string[1]);
        Yes<IReadOnlyList<IBase>, Item[]>(new Item[1]);
        No<IEnumerable<int>, int[,]>(new int[1, 1]);
        No<IEnumerable<object>, int[]>(new int[1]);

        // Variance converts references only.
        Yes<IEnumerable<object>, List<string>>(new List<string>());
        No<IEnumerable<object>, List<int>>(new List<int>());
        No<IEnumerable<IBase>, List<Value>>(new List<Value>());
        Yes<Func<object>, Func<string>>(() => "");
        No<Func<object>, Func<int>>(() => 1);
        Yes<Action<string>, Action<object>>(_ => { });
        No<Action<int>, Action<object>>(_ => { });

        // Cast<object> must box: the sequence is not already one of objects.
        if (string.Join(";", new List<int> { 1, 2 }.Cast<object>().Select(o => o.ToString())) != "1;2") failures++;

        Same(true, typeof(int?), typeof(int));
        Same(false, typeof(int), typeof(int?));
        Same(true, typeof(ValueType), typeof(Enum));
        Same(true, typeof(object), typeof(List<>));
        Same(false, typeof(IEnumerable<>), typeof(List<int>));
        Same(true, typeof(int).MakeByRefType(), typeof(int).MakeByRefType());
        Same(false, typeof(object), typeof(int).MakeByRefType());
        return failures == 0 ? 42 : 1;
    }
}
