using System;
using System.Collections.Generic;
using System.Globalization;
using System.Reflection;
using System.Runtime.InteropServices;

[assembly: Mark(Kind.High, new int[] { 7, 8 }, Text = "assembly")]

public enum Kind : short { High = -2, Other = 9 }

public interface IMarker { }

[AttributeUsage(AttributeTargets.All, AllowMultiple = true)]
public sealed class MarkAttribute : Attribute, IMarker
{
    public static int Constructions;
    public readonly Kind Kind;
    public readonly int[] Numbers;
    public string? Text { get; set; }
    public Kind Flag;
    public MarkAttribute(Kind kind, int[] numbers)
    {
        Constructions++;
        Kind = kind;
        Numbers = numbers;
    }
}

[Mark(Kind.High, new int[] { 1, 2 }, Text = "type", Flag = Kind.Other)]
public class Sample
{
    [Mark(Kind.Other, new int[] { 3 }, Text = "field")]
    public int Field;
    [Mark(Kind.High, new int[] { 4 }, Text = "property")]
    public int Property { get; set; }
    [Mark(Kind.Other, new int[] { 5 }, Text = "event")]
    public event Action Event { add { } remove { } }
    [Mark(Kind.High, new int[] { 6 }, Text = "constructor")]
    public Sample([Mark(Kind.Other, new int[] { 9 }, Text = "parameter")] params int[] numbers) { }
    [Mark(Kind.High, new int[] { 10 }, Text = "method")]
    [return: Mark(Kind.Other, new int[] { 11 }, Text = "return")]
    public int Method([Mark(Kind.High, new int[] { 12 }, Text = "argument")] int value) => value;
    public void Defaults(int number = 42, string text = "default", Kind kind = Kind.Other) { }
    public void Pseudo([In, Out, Optional, Mark(Kind.High, new int[] { 13 })] int value) { }
}

public class GenericSample<[Mark(Kind.High, new int[] { 14 }, Text = "type generic")] T>
{
    public void Method<[Mark(Kind.Other, new int[] { 15 }, Text = "method generic")] U>() { }
}

[AttributeUsage(AttributeTargets.Class)]
public sealed class TypeMarkerAttribute : Attribute
{
    public TypeMarkerAttribute(Type value) { }
}
[TypeMarker(typeof(int))] public class IntegerTypeMarker { }
[TypeMarker(typeof(string))] public class StringTypeMarker { }

public abstract class BaseNamedAttribute : Attribute
{
    public int Field;
    public int Property { get; set; }
}

public sealed class InheritedNamedAttribute : BaseNamedAttribute { }

public sealed class GenericArgumentAttribute<T> : Attribute
{
    public GenericArgumentAttribute(T value) { }
}

[InheritedNamed(Field = 21, Property = 22)]
[GenericArgument<int>(23)]
public class AdditionalAttributes { }

public class ParamsTarget
{
    public int Count;
    public ParamsTarget(string prefix, params int[] values) => Count = values.Length;
}

public static class Program
{
    private static string Arg(CustomAttributeTypedArgument arg)
    {
        if (arg.Value is IList<CustomAttributeTypedArgument> values)
        {
            var items = new string[values.Count];
            for (var i = 0; i < values.Count; i++) items[i] = Arg(values[i]);
            return arg.ArgumentType.Name + "[" + string.Join(",", items) + "]";
        }
        return arg.ArgumentType.Name + ":" + (arg.Value ?? "null");
    }

    private static void Report(string name, IList<CustomAttributeData> list)
    {
        foreach (var data in list)
        {
            if (data.AttributeType != typeof(MarkAttribute)) continue;
            Console.WriteLine(name + ":" + data.Constructor.DeclaringType!.Name);
            foreach (var arg in data.ConstructorArguments) Console.WriteLine("  " + Arg(arg));
            foreach (var arg in data.NamedArguments) Console.WriteLine("  " + arg.MemberName + "=" + Arg(arg.TypedValue));
        }
    }

    public static int Main()
    {
        var type = typeof(Sample);
        var constructor = type.GetConstructors()[0];
        var method = type.GetMethod(nameof(Sample.Method))!;
        var parameter = constructor.GetParameters()[0];
        Report("assembly", type.Assembly.GetCustomAttributesData());
        Report("type", type.GetCustomAttributesData());
        Report("field", type.GetField(nameof(Sample.Field))!.GetCustomAttributesData());
        Report("property", type.GetProperty(nameof(Sample.Property))!.GetCustomAttributesData());
        Report("event", type.GetEvent(nameof(Sample.Event))!.GetCustomAttributesData());
        Report("constructor", constructor.GetCustomAttributesData());
        Report("method", method.GetCustomAttributesData());
        Report("return", method.ReturnParameter.GetCustomAttributesData());
        Report("parameter", parameter.GetCustomAttributesData());
        Report("argument", method.GetParameters()[0].GetCustomAttributesData());
        var generic = typeof(GenericSample<>);
        Report("type generic", generic.GetGenericArguments()[0].GetCustomAttributesData());
        Report("method generic", generic.GetMethod("Method")!.GetGenericArguments()[0].GetCustomAttributesData());
        var intType = (Type)typeof(IntegerTypeMarker).GetCustomAttributesData()[0].ConstructorArguments[0].Value!;
        var stringType = (Type)typeof(StringTypeMarker).GetCustomAttributesData()[0].ConstructorArguments[0].Value!;
        Console.WriteLine("type identity:" + ReferenceEquals(intType, typeof(int)) + ":" + ReferenceEquals(stringType, typeof(string)));
        var implementation = typeof(int).GetType();
        var instanceLookup = BindingFlags.Public | BindingFlags.Instance;
        var staticLookup = BindingFlags.Public | BindingFlags.Static | BindingFlags.DeclaredOnly;
        Console.WriteLine("runtime method lookup:" +
            (implementation.GetMethod("GetCustomAttributesData", instanceLookup) != null) + ":" +
            (implementation.GetMethod("GetCustomAttributesData", staticLookup) == null));
        foreach (var data in typeof(AdditionalAttributes).GetCustomAttributesData())
        {
            if (data.AttributeType == typeof(InheritedNamedAttribute))
                foreach (var named in data.NamedArguments)
                    Console.WriteLine("inherited named:" + named.MemberInfo.DeclaringType!.Name + ":" + named.MemberName + ":" + Arg(named.TypedValue));
            if (data.AttributeType == typeof(GenericArgumentAttribute<int>))
                Console.WriteLine("generic attribute:" + Arg(data.ConstructorArguments[0]));
        }
        Console.WriteLine("constructed by data:" + MarkAttribute.Constructions);
        Console.WriteLine("params:" + parameter.IsDefined(typeof(ParamArrayAttribute), false));
        foreach (var optional in type.GetMethod(nameof(Sample.Defaults))!.GetParameters())
            Console.WriteLine("default:" + optional.IsOptional + ":" + optional.HasDefaultValue + ":" + optional.DefaultValue);
        var pseudo = type.GetMethod(nameof(Sample.Pseudo))!.GetParameters()[0];
        foreach (var data in pseudo.GetCustomAttributesData()) Console.WriteLine("pseudo data:" + data.AttributeType.Name);
        foreach (var value in pseudo.GetCustomAttributes(false)) Console.WriteLine("pseudo instance:" + value.GetType().Name);
        Console.WriteLine("pseudo defined:" + pseudo.IsDefined(typeof(OptionalAttribute), false));
        var marked = (MarkAttribute)parameter.GetCustomAttributes(typeof(MarkAttribute), false)[0];
        Console.WriteLine("instance:" + marked.Kind + ":" + string.Join(",", marked.Numbers) + ":" + marked.Text);
        Console.WriteLine("typed array:" + parameter.GetCustomAttributes(typeof(MarkAttribute), false).GetType().Name);
        Console.WriteLine("unrelated filter:" + parameter.GetCustomAttributes(typeof(int), false).GetType().Name + ":" + parameter.IsDefined(typeof(int), false));
        Console.WriteLine("interface filter:" + parameter.GetCustomAttributes(typeof(IMarker), false).GetType().Name);
        Console.WriteLine("reference filter:" + parameter.GetCustomAttributes(typeof(string), false).GetType().Name);
        var ev = type.GetEvent(nameof(Sample.Event))!;
        var eventMark = (MarkAttribute)ev.GetCustomAttributes(typeof(MarkAttribute), false)[0];
        Console.WriteLine("event instance:" + eventMark.Text + ":" + ev.IsDefined(typeof(MarkAttribute), false));
        var prop = type.GetProperty(nameof(Sample.Property))!;
        Console.WriteLine("property instance:" + ((MarkAttribute)prop.GetCustomAttributes(typeof(MarkAttribute), false)[0]).Text);
        var flags = BindingFlags.Public | BindingFlags.Instance | BindingFlags.CreateInstance;
        var result = (ParamsTarget)Activator.CreateInstance(typeof(ParamsTarget), flags, null,
            new object[] { "head", 1, 2 }, CultureInfo.InvariantCulture)!;
        Console.WriteLine("bound params:" + result.Count);
        return 42;
    }
}
