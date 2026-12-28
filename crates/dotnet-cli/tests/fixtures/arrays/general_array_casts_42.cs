using System;
using System.Collections;
using System.Collections.Generic;

public class Holder<T> { public static int Count; }

public class Base
{
    public virtual int Pick(int[,] a) => 2;
    public virtual int Pick(int[,,] a) => 3;
}

public class Derived : Base
{
    public override int Pick(int[,,] a) => 30;
}

public class Program
{
    public static bool Is<T>(object o) => o is T;

    private static bool IsAs(Type type, object o) =>
        (bool)typeof(Program).GetMethod("Is")!.MakeGenericMethod(type).Invoke(null, new[] { o })!;

    private static bool CastToVectorFails(object o)
    {
        try { return ((int[])o).Length < 0; }
        catch (InvalidCastException) { return true; }
    }

    private static bool CastToEnumerableFails(object o)
    {
        try { return ((IEnumerable<int>)o) == null; }
        catch (InvalidCastException) { return true; }
    }

    public static int Main()
    {
        // Rank takes part in identity.
        object a = new int[2, 3];
        if (!(a is int[,]) || a is int[] || a is int[,,]) return 1;
        if (!CastToVectorFails(a) || ((int[,])a).Length != 6) return 2;
        object vector = new int[6];
        if (vector is int[,] || !(vector is int[])) return 3;

        // Both kinds are a `System.Array`; only a vector has the generic interfaces.
        if (!(a is Array) || !(a is IList) || !(a is ICloneable) || !(a is IStructuralEquatable)) return 4;
        if (a is IList<int> || a is IEnumerable<int> || a is IReadOnlyList<int>) return 5;
        if (!CastToEnumerableFails(a)) return 6;
        if (!(vector is IList<int>) || !(vector is IEnumerable<int>)) return 7;

        // Covariance needs equal ranks and compatible elements.
        object strings = new string[2, 2];
        if (!(strings is object[,]) || strings is object[] || strings is object[,,]) return 8;
        if (!(strings is IComparable[,]) || strings is int[,]) return 9;
        if (!(a is uint[,]) || a is long[,] || a is object[,]) return 10;
        object days = new DayOfWeek[1, 1];
        if (!(days is int[,]) || days is Enum[,]) return 11;

        // It nests, for either kind on either level.
        object nested = new string[1][,];
        if (!(nested is object[][,]) || nested is object[][] || nested is string[][,,]) return 12;
        if (!(nested is Array[]) || !(nested is object[])) return 13;
        object reversed = new string[1, 1][];
        if (!(reversed is object[,][]) || !(reversed is Array[,]) || reversed is object[][,]) return 14;
        if (!(reversed is IEnumerable<object>[,])) return 15;
        object jagged = new string[1][];
        if (!(jagged is object[][]) || jagged is object[][,]) return 16;

        // `T[*]` accepts a vector and is not one.
        Type star = typeof(int).MakeArrayType(1);
        if (!IsAs(star, vector) || IsAs(star, a)) return 17;

        // Rank separates signatures and generic instantiations, however the type was named.
        Base picker = new Derived();
        if (picker.Pick(new int[1, 1]) != 2 || picker.Pick(new int[1, 1, 1]) != 30) return 18;
        Holder<int[,]>.Count = 5;
        Type made = typeof(Holder<>).MakeGenericType(typeof(int).MakeArrayType(2));
        if ((int)made.GetField("Count")!.GetValue(null)! != 5 || Holder<int[,,]>.Count != 0) return 19;
        object holder = Activator.CreateInstance(made)!;
        if (!(holder is Holder<int[,]>) || holder is Holder<int[,,]> || holder is Holder<int[]>) return 20;
        return 42;
    }
}
