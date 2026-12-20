using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Reflection;

[AttributeUsage(AttributeTargets.All)]
sealed class TypesAttribute : Attribute
{
    public TypesAttribute(Type type, Type[] types) { }
    public Type Named = null!;
    public Type[] More { get; set; } = null!;
}

sealed class LocalConverter : TypeConverter { }
sealed class Outer { public sealed class Inner { } }

[Types(typeof(Dictionary<string, List<Outer.Inner[,][]>[]>[]),
    new[] { typeof(int[]), typeof(Dictionary<,>), typeof(Uri), typeof(Outer.Inner), typeof(Environment.SpecialFolder) },
    Named = typeof(List<LocalConverter>), More = new[] { typeof(string[,]), typeof(Uri[]) })]
[TypeConverter(typeof(LocalConverter))]
sealed class Subject { }

static class Program
{
    static bool Same(object? actual, Type expected) => ReferenceEquals(actual, expected);
    static int Main()
    {
        var data = typeof(Subject).GetCustomAttributesData();
        CustomAttributeData? types = null, converter = null;
        foreach (var item in data)
        {
            if (item.AttributeType == typeof(TypesAttribute)) types = item;
            if (item.AttributeType == typeof(TypeConverterAttribute)) converter = item;
        }
        var values = (IList<CustomAttributeTypedArgument>)types!.ConstructorArguments[1].Value!;
        var namedArray = (IList<CustomAttributeTypedArgument>)types.NamedArguments[1].TypedValue.Value!;
        Console.WriteLine(Same(types.ConstructorArguments[0].Value, typeof(Dictionary<string, List<Outer.Inner[,][]>[]>[])));
        Console.WriteLine(Same(values[0].Value, typeof(int[])));
        Console.WriteLine(Same(values[1].Value, typeof(Dictionary<,>)));
        Console.WriteLine(Same(values[2].Value, typeof(Uri)));
        Console.WriteLine(Same(values[3].Value, typeof(Outer.Inner)));
        Console.WriteLine(Same(values[4].Value, typeof(Environment.SpecialFolder)));
        Console.WriteLine(Same(types.NamedArguments[0].TypedValue.Value, typeof(List<LocalConverter>)));
        Console.WriteLine(Same(namedArray[0].Value, typeof(string[,])));
        Console.WriteLine(Same(namedArray[1].Value, typeof(Uri[])));
        Console.WriteLine(Same(converter!.ConstructorArguments[0].Value, typeof(LocalConverter)));
        return 42;
    }
}
