using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;

sealed class TypeArgumentAttribute(Type value) : Attribute { }
sealed class LocalConverter : TypeConverter { }
sealed class LocalMarshaler { }
[TypeArgument(typeof(Dictionary<string, Uri[]>[]))]
[TypeConverter(typeof(LocalConverter))]
sealed class Subject
{
    public static void Method([MarshalAs(UnmanagedType.CustomMarshaler, MarshalTypeRef = typeof(LocalMarshaler))] object value) { }
}

static class Program
{
    static readonly Type?[] Values = new Type?[8];
    static readonly Type?[] Locals = new Type?[8];
    static readonly Type?[] Marshalers = new Type?[8];
    static void Worker(object? index)
    {
        int i = (int)index!;
        foreach (var data in typeof(Subject).GetCustomAttributesData())
        {
            if (data.AttributeType == typeof(TypeArgumentAttribute)) Values[i] = (Type)data.ConstructorArguments[0].Value!;
            if (data.AttributeType == typeof(TypeConverterAttribute)) Locals[i] = (Type)data.ConstructorArguments[0].Value!;
        }
        var parameter = typeof(Subject).GetMethod(nameof(Subject.Method))!.GetParameters()[0];
        foreach (var data in parameter.GetCustomAttributesData())
            foreach (var named in data.NamedArguments)
                if (named.MemberName == nameof(MarshalAsAttribute.MarshalTypeRef))
                    Marshalers[i] = (Type)named.TypedValue.Value!;
        GC.Collect();
    }
    static int Main()
    {
        var threads = new Thread[Values.Length];
        for (int i = 0; i < threads.Length; i++) { threads[i] = new Thread(Worker); threads[i].Start(i); }
        foreach (var thread in threads) thread.Join();
        bool ok = true;
        for (int i = 0; i < Values.Length; i++)
            ok &= ReferenceEquals(Values[i], typeof(Dictionary<string, Uri[]>[]))
                && ReferenceEquals(Values[i], Values[0])
                && ReferenceEquals(Locals[i], typeof(LocalConverter))
                && ReferenceEquals(Locals[i], Locals[0])
                && ReferenceEquals(Marshalers[i], typeof(LocalMarshaler))
                && ReferenceEquals(Marshalers[i], Marshalers[0]);
        Console.WriteLine(ok);
        return ok ? 42 : 1;
    }
}
