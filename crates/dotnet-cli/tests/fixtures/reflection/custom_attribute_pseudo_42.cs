using System;
using System.Collections.Generic;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

[Serializable]
public class SerializableClass { }

public class PlainClass { }

public struct PlainStruct { public int Value; }

[Serializable, StructLayout(LayoutKind.Explicit, Size = 16)]
public struct ExplicitStruct
{
    [FieldOffset(0)] public int First;
    [FieldOffset(8), NonSerialized] public long Second;
    [FieldOffset(12)] [MarshalAs(UnmanagedType.Bool)] public int Flag;
}

[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode, Pack = 2)]
public struct SequentialStruct
{
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 8)] public string Text;
    [MarshalAs(UnmanagedType.ByValArray, SizeConst = 4, ArraySubType = UnmanagedType.I2)] public short[] Numbers;
    [NonSerialized] public int Skipped;
}

[StructLayout(LayoutKind.Auto)]
public struct AutoStruct { public int Value; }

[StructLayout(LayoutKind.Sequential)]
public class SequentialClass { public int Value; }

[StructLayout(LayoutKind.Explicit)]
public class ExplicitClass { [FieldOffset(0)] public int Value; }

public interface IPlain { }

[ComImport, Guid("00000000-0000-0000-0000-000000000001")]
public interface IImported { }

[Serializable, ComImport, Guid("00000000-0000-0000-0000-000000000002")]
public class SerializableImported { }

[Serializable]
public class SerializableGeneric<T>
{
    public void Method<U>() { }
}

[AttributeUsage(AttributeTargets.All)]
public sealed class TagAttribute : Attribute
{
    public TagAttribute(string text) { }
}

[Serializable, Tag("type")]
public class MixedType
{
    [NonSerialized, Tag("field")] public int Skipped;
}

[StructLayout(LayoutKind.Explicit)]
public struct MixedExplicit
{
    [Tag("first"), FieldOffset(4), MarshalAs(UnmanagedType.I4)] public int Value;
    [FieldOffset(8), MarshalAs(UnmanagedType.ByValArray, SizeConst = 4)] public int[] Plain;
    [FieldOffset(16), MarshalAs(UnmanagedType.ByValTStr, SizeConst = 300)] public string Text;
    [FieldOffset(24), MarshalAs(UnmanagedType.ByValArray, SizeConst = 300, ArraySubType = UnmanagedType.LPStr)] public string[] Wide;
}

public class NativeSurface
{
    [DllImport("libunused", EntryPoint = "unused_entry", CharSet = CharSet.Unicode, ExactSpelling = true,
        SetLastError = true, CallingConvention = CallingConvention.Cdecl, BestFitMapping = false, ThrowOnUnmappableChar = true)]
    public static extern int Full(int value);

    [DllImport("libunused")]
    public static extern void Simple();

    [DllImport("libunused", PreserveSig = false)]
    public static extern int NoPreserve();

    [MethodImpl(MethodImplOptions.PreserveSig)]
    public static void Preserved() { }

    [DllImport("libunused")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool Marshaled(
        [MarshalAs(UnmanagedType.LPStr)] string text,
        [In, Out, MarshalAs(UnmanagedType.LPArray, SizeParamIndex = 2)] int[] numbers,
        int count,
        [MarshalAs(UnmanagedType.CustomMarshaler, MarshalType = "Marshaler.Type", MarshalCookie = "cookie")] object custom,
        [MarshalAs(UnmanagedType.SafeArray, SafeArraySubType = VarEnum.VT_I4)] Array safe,
        [MarshalAs(UnmanagedType.CustomMarshaler, MarshalTypeRef = typeof(string))] object reference,
        [MarshalAs(UnmanagedType.Interface, IidParameterIndex = 1)] object iid,
        [Optional] int optional);

    public static void Plain([MarshalAs(UnmanagedType.I4)] int value) { }

    [Tag("method"), DllImport("libunused", CallingConvention = CallingConvention.StdCall, BestFitMapping = true, CharSet = CharSet.Auto)]
    [return: Tag("return"), MarshalAs(UnmanagedType.LPWStr)]
    public static extern string Tagged([Tag("parameter"), MarshalAs(UnmanagedType.LPStr)] string text);

    [DllImport("libunused", CallingConvention = CallingConvention.ThisCall, CharSet = CharSet.Ansi)]
    public static extern void ThisCalled();

    [DllImport("libunused", CallingConvention = CallingConvention.FastCall)]
    public static extern void FastCalled();

    public static void Combined(
        [Optional, MarshalAs(UnmanagedType.I4)] int optional,
        [Out, MarshalAs(UnmanagedType.LPArray, ArraySubType = UnmanagedType.I4, SizeParamIndex = 0, SizeConst = 6)] int[] sized,
        [MarshalAs(UnmanagedType.SafeArray, SafeArraySubType = VarEnum.VT_I4)] Array safe,
        [MarshalAs(UnmanagedType.SafeArray, SafeArraySubType = VarEnum.VT_UNKNOWN)] Array unknown,
        [MarshalAs(UnmanagedType.IUnknown, IidParameterIndex = 1)] object iunknown,
        [MarshalAs(UnmanagedType.CustomMarshaler, MarshalType = "Missing.Marshaler")] object unresolved,
        [MarshalAs(UnmanagedType.CustomMarshaler, MarshalTypeRef = typeof(NativeSurface), MarshalCookie = "own")] object own,
        [MarshalAs(UnmanagedType.LPArray)] int[] bare) { }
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

    private static bool IsPseudo(Type type) =>
        type == typeof(SerializableAttribute) || type == typeof(NonSerializedAttribute) || type == typeof(FieldOffsetAttribute) ||
        type == typeof(DllImportAttribute) || type == typeof(PreserveSigAttribute) || type == typeof(MarshalAsAttribute) ||
        type == typeof(ComImportAttribute) || type == typeof(InAttribute) || type == typeof(OutAttribute) || type == typeof(OptionalAttribute);

    private static void Report(string name, IList<CustomAttributeData> list, bool onlyPseudo = false)
    {
        var count = 0;
        foreach (var data in list)
            if (!onlyPseudo || IsPseudo(data.AttributeType)) count++;
        Console.WriteLine(name + ": " + count);
        foreach (var data in list)
        {
            if (onlyPseudo && !IsPseudo(data.AttributeType)) continue;
            var parameters = new List<string>();
            foreach (var parameter in data.Constructor.GetParameters()) parameters.Add(parameter.ParameterType.Name);
            Console.WriteLine("  " + data.AttributeType.FullName + " ctor " + data.Constructor.DeclaringType!.Name + "(" +
                string.Join(",", parameters) + ")");
            foreach (var arg in data.ConstructorArguments) Console.WriteLine("    arg " + Arg(arg));
            foreach (var arg in data.NamedArguments)
                Console.WriteLine("    named " + (arg.IsField ? "field " : "property ") + arg.MemberInfo.DeclaringType!.Name + "." + arg.MemberName + " " + Arg(arg.TypedValue));
        }
    }

    private static void ReportInstances(string name, ICustomAttributeProvider provider)
    {
        var all = provider.GetCustomAttributes(false);
        var names = new List<string>();
        foreach (var attribute in all)
            if (IsPseudo(attribute.GetType())) names.Add(attribute.GetType().Name);
        Console.WriteLine(name + " instances: " + string.Join(",", names));
    }

    private const BindingFlags All = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Static | BindingFlags.Instance | BindingFlags.DeclaredOnly;

    public static int Main()
    {
        foreach (var type in new[] { typeof(SerializableClass), typeof(PlainClass), typeof(PlainStruct), typeof(ExplicitStruct),
            typeof(SequentialStruct), typeof(AutoStruct), typeof(SequentialClass), typeof(ExplicitClass), typeof(IPlain),
            typeof(IImported), typeof(SerializableImported), typeof(MixedType), typeof(MixedExplicit) })
        {
            Report("type " + type.Name, type.GetCustomAttributesData());
            ReportInstances("type " + type.Name, type);
            foreach (var field in type.GetFields(All))
            {
                Report("field " + type.Name + "." + field.Name, field.GetCustomAttributesData());
                ReportInstances("field " + type.Name + "." + field.Name, field);
            }
        }
        foreach (var type in new[] { typeof(int[]), typeof(int[,]), typeof(int*), typeof(int).MakeByRefType(), typeof(SerializableGeneric<int>),
            typeof(SerializableGeneric<>), typeof(SerializableGeneric<>).GetGenericArguments()[0],
            typeof(SerializableGeneric<>).GetMethod("Method")!.GetGenericArguments()[0], typeof(Exception), typeof(int), typeof(string),
            typeof(List<int>), typeof(int?), typeof(object) })
        {
            Report("core " + type, type.GetCustomAttributesData(), true);
            ReportInstances("core " + type, type);
        }
        foreach (var method in typeof(NativeSurface).GetMethods(All))
        {
            Report("method " + method.Name, method.GetCustomAttributesData());
            ReportInstances("method " + method.Name, method);
            Console.WriteLine("return flags " + method.Name + ": " + (int)method.ReturnParameter.Attributes);
            Report("return " + method.Name, method.ReturnParameter.GetCustomAttributesData());
            ReportInstances("return " + method.Name, method.ReturnParameter);
            foreach (var parameter in method.GetParameters())
            {
                Report("parameter " + method.Name + "#" + parameter.Position, parameter.GetCustomAttributesData());
                ReportInstances("parameter " + method.Name + "#" + parameter.Position, parameter);
            }
        }
        var full = typeof(NativeSurface).GetMethod(nameof(NativeSurface.Full))!;
        var dll = (DllImportAttribute)full.GetCustomAttributes(typeof(DllImportAttribute), false)[0];
        Console.WriteLine("dll instance: " + dll.Value + ":" + dll.EntryPoint + ":" + dll.CharSet + ":" + dll.ExactSpelling + ":" +
            dll.SetLastError + ":" + dll.PreserveSig + ":" + dll.CallingConvention + ":" + dll.BestFitMapping + ":" + dll.ThrowOnUnmappableChar);
        Console.WriteLine("defined: " + full.IsDefined(typeof(DllImportAttribute), false) + ":" +
            typeof(SerializableClass).IsDefined(typeof(SerializableAttribute), false) + ":" +
            typeof(ExplicitStruct).GetField(nameof(ExplicitStruct.Second))!.IsDefined(typeof(NonSerializedAttribute), false));
        var offset = (FieldOffsetAttribute)typeof(ExplicitStruct).GetField(nameof(ExplicitStruct.Second))!.GetCustomAttributes(typeof(FieldOffsetAttribute), false)[0];
        Console.WriteLine("offset instance: " + offset.Value);
        Console.WriteLine("typed arrays: " +
            (typeof(SerializableClass).GetCustomAttributes(typeof(SerializableAttribute), false) is SerializableAttribute[]) + ":" +
            (typeof(ExplicitStruct).GetField(nameof(ExplicitStruct.Second))!.GetCustomAttributes(typeof(FieldOffsetAttribute), false) is FieldOffsetAttribute[]) + ":" +
            (full.GetCustomAttributes(typeof(DllImportAttribute), false) is DllImportAttribute[]) + ":" +
            (typeof(NativeSurface).GetMethod(nameof(NativeSurface.Marshaled))!.ReturnParameter
                .GetCustomAttributes(typeof(MarshalAsAttribute), false) is MarshalAsAttribute[]));
        return 42;
    }
}
