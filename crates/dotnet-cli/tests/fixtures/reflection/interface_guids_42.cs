using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace GuidFixtures
{
    public interface IEmpty { }
    public interface IBase { long Base(string name); }
    public interface IDerived : IBase { }
    public interface IMethods
    {
        void A();
        int B(string name, ref int n, out bool done);
        T Ignored<T>(T value);
        [ComVisible(false)] void Hidden(double value);
        string C(int[] values, decimal amount);
    }
    public interface IParameters
    {
        void A([In] int value, [Out] out int result, int optional = 42);
    }
    public interface IUnicodeÉ
    {
        GuidFixtures.Outer.InnerÉ Method(GuidFixtures.Outer.InnerÉ value);
    }
    public interface IModifiers
    {
        ref readonly int Find(in int value);
    }
    public interface IProperties
    {
        int Value { get; set; }
        void After();
        string Name { get; }
        event Action Changed;
    }
    public interface IFields
    {
        const int One = 1;
        const string Text = "text";
        static readonly double Number = 2;
        [ComVisible(false)] const int Hidden = 3;
    }
    public interface IComplex<T>
    {
        Dictionary<string, T[]> Go(List<int> input, T[,] values);
    }
    public class Outer { public interface INested { int Value(); } public class InnerÉ { } }
    [Guid("01234567-89ab-cdef-0123-456789abcdef")]
    public interface IExplicit { void Method(); }
    [Guid("00000000-0000-0000-0000-000000000000")]
    public interface IZero { void Method(); }
    public class Class { }
}

public static class Program
{
    public static int Main()
    {
        Type[] types = {
            typeof(GuidFixtures.IEmpty), typeof(GuidFixtures.IBase), typeof(GuidFixtures.IDerived),
            typeof(GuidFixtures.IMethods), typeof(GuidFixtures.IParameters), typeof(GuidFixtures.IProperties),
            typeof(GuidFixtures.IFields), typeof(GuidFixtures.IUnicodeÉ), typeof(GuidFixtures.IModifiers), typeof(GuidFixtures.IComplex<>), typeof(GuidFixtures.IComplex<int>),
            typeof(GuidFixtures.Outer.INested), typeof(GuidFixtures.IExplicit), typeof(GuidFixtures.IZero), typeof(GuidFixtures.Class),
            typeof(int[]), typeof(GuidFixtures.IEmpty[]), typeof(int).MakeByRefType(),
        };
        foreach (Type type in types) Console.WriteLine(type.GUID);
        return 42;
    }
}
