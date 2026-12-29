using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

public sealed class RuntimeCustomAttributeData : System.Reflection.CustomAttributeData
{
    [RuntimeSlot(RuntimeSlotId.CustomAttributeDataConstructorIndex)]
    [UsedImplicitly] private nint constructorIndex;
    [RuntimeSlot(RuntimeSlotId.CustomAttributeDataBlob)]
    [UsedImplicitly] private object? blob;

    [RuntimeSlot(RuntimeSlotId.CustomAttributeDataOwnerIndex)]
    [UsedImplicitly] private nint ownerIndex;

    // Pseudo-custom attributes have no blob in the metadata; their data comes from other tables.
    private readonly System.Reflection.ConstructorInfo? syntheticConstructor;
    private readonly IList<CustomAttributeTypedArgument>? syntheticArguments;
    private readonly IList<CustomAttributeNamedArgument>? syntheticNamedArguments;

    internal RuntimeCustomAttributeData(Type attributeType)
        : this(attributeType.GetConstructor(Type.EmptyTypes)!, [], [])
    {
    }

    internal RuntimeCustomAttributeData(
        System.Reflection.ConstructorInfo constructor,
        CustomAttributeTypedArgument[] arguments,
        CustomAttributeNamedArgument[] namedArguments)
    {
        syntheticConstructor = constructor;
        syntheticArguments = new List<CustomAttributeTypedArgument>(arguments).AsReadOnly();
        syntheticNamedArguments = new List<CustomAttributeNamedArgument>(namedArguments).AsReadOnly();
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Reflection.ConstructorInfo GetRuntimeConstructor();
    public override System.Reflection.ConstructorInfo Constructor => syntheticConstructor ?? GetRuntimeConstructor();

    public override IList<CustomAttributeTypedArgument> ConstructorArguments => syntheticArguments ?? Decode().Item1;
    public override IList<CustomAttributeNamedArgument> NamedArguments => syntheticNamedArguments ?? Decode().Item2;

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal extern Type ResolveType(string name);

    private (IList<CustomAttributeTypedArgument>, IList<CustomAttributeNamedArgument>) Decode()
    {
        var reader = new AttributeBlobReader((byte[]?)blob ?? [], this);
        return reader.Read(Constructor);
    }
}

internal sealed class AttributeBlobReader
{
    private readonly byte[] bytes;
    private int offset;
    private readonly RuntimeCustomAttributeData owner;
    public AttributeBlobReader(byte[] bytes, RuntimeCustomAttributeData owner) { this.bytes = bytes; this.owner = owner; }
    private byte Byte() => bytes[offset++];
    private ushort U16() { var a = Byte(); return (ushort)(a | Byte() << 8); }
    private uint U32() { var a = U16(); return (uint)(a | U16() << 16); }
    private ulong U64() { var a = U32(); return a | (ulong)U32() << 32; }
    private string? String()
    {
        var first = Byte();
        if (first == 255) return null;
        int length = first < 128 ? first : first < 192 ? ((first & 63) << 8) | Byte() :
            ((first & 31) << 24) | (Byte() << 16) | (Byte() << 8) | Byte();
        var result = System.Text.Encoding.UTF8.GetString(bytes, offset, length);
        offset += length;
        return result;
    }
    private Type TaggedType()
    {
        return Byte() switch
        {
            2 => typeof(bool), 3 => typeof(char), 4 => typeof(sbyte), 5 => typeof(byte),
            6 => typeof(short), 7 => typeof(ushort), 8 => typeof(int), 9 => typeof(uint),
            10 => typeof(long), 11 => typeof(ulong), 12 => typeof(float), 13 => typeof(double),
            14 => typeof(string), 0x50 => typeof(Type), 0x51 => typeof(object),
            0x1d => TaggedType().MakeArrayType(),
            0x55 => owner.ResolveType(String()!),
            _ => throw new CustomAttributeFormatException()
        };
    }
    private CustomAttributeTypedArgument Value(Type type)
    {
        if (type == typeof(object)) return Value(TaggedType());
        if (type.IsArray)
        {
            var n = U32();
            if (n == uint.MaxValue) return new CustomAttributeTypedArgument(type, null);
            var element = type.GetElementType()!;
            var values = new List<CustomAttributeTypedArgument>();
            for (uint i = 0; i < n; i++) values.Add(Value(element));
            return new CustomAttributeTypedArgument(type, values.AsReadOnly());
        }
        var valueType = type.IsEnum ? Enum.GetUnderlyingType(type) : type;
        object? value = valueType == typeof(bool) ? Byte() != 0 :
            valueType == typeof(char) ? (char)U16() :
            valueType == typeof(sbyte) ? (sbyte)Byte() :
            valueType == typeof(byte) ? Byte() :
            valueType == typeof(short) ? (short)U16() :
            valueType == typeof(ushort) ? U16() :
            valueType == typeof(int) ? (int)U32() :
            valueType == typeof(uint) ? U32() :
            valueType == typeof(long) ? (long)U64() :
            valueType == typeof(ulong) ? U64() :
            valueType == typeof(float) ? BitConverter.Int32BitsToSingle((int)U32()) :
            valueType == typeof(double) ? BitConverter.Int64BitsToDouble((long)U64()) :
            valueType == typeof(string) ? String() :
            valueType == typeof(Type) ? (String() is string name ? owner.ResolveType(name) : null) :
            throw new CustomAttributeFormatException();
        return new CustomAttributeTypedArgument(type, value);
    }
    public (IList<CustomAttributeTypedArgument>, IList<CustomAttributeNamedArgument>) Read(System.Reflection.ConstructorInfo constructor)
    {
        if (U16() != 1) throw new CustomAttributeFormatException();
        var args = new List<CustomAttributeTypedArgument>();
        foreach (var parameter in constructor.GetParameters()) args.Add(Value(parameter.ParameterType));
        var fields = new List<CustomAttributeNamedArgument>();
        var properties = new List<CustomAttributeNamedArgument>();
        var count = U16();
        for (var i = 0; i < count; i++)
        {
            var field = Byte() == 0x53;
            var type = TaggedType();
            var name = String()!;
            const BindingFlags flags = BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly;
            MemberInfo? member = null;
            for (var declaring = constructor.DeclaringType; declaring != null && member == null; declaring = declaring.BaseType)
                member = field ? declaring.GetField(name, flags) : declaring.GetProperty(name, flags);
            if (member == null) throw new CustomAttributeFormatException();
            (field ? fields : properties).Add(new CustomAttributeNamedArgument(member, Value(type)));
        }
        fields.AddRange(properties);
        return (args.AsReadOnly(), fields.AsReadOnly());
    }
}

internal static class AttributeDataReader
{
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern System.Reflection.CustomAttributeData[] Read(object owner, bool returnParameter);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern int FieldOffset(object field);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern byte[]? MarshalDescriptor(object owner, bool returnParameter);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern int PInvokeFlags(object method);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern string PInvokeName(object method, bool module);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private static extern Type? TryResolveType(object owner, string name);

    private static CustomAttributeNamedArgument Named(Type attribute, string field, object? value)
    {
        var member = attribute.GetField(field)!;
        return new CustomAttributeNamedArgument(member, new CustomAttributeTypedArgument(member.FieldType, value));
    }

    private static RuntimeCustomAttributeData Pseudo(
        Type attribute, Type[] parameters, CustomAttributeTypedArgument[] arguments, CustomAttributeNamedArgument[] named) =>
        new(attribute.GetConstructor(parameters)!, arguments, named);

    private static uint Compressed(byte[] bytes, ref int offset)
    {
        var first = bytes[offset++];
        if (first < 0x80) return first;
        if (first < 0xC0) return (uint)(((first & 0x3F) << 8) | bytes[offset++]);
        var value = (uint)(((first & 0x1F) << 24) | (bytes[offset] << 16) | (bytes[offset + 1] << 8) | bytes[offset + 2]);
        offset += 3;
        return value;
    }

    private static string DescriptorString(byte[] bytes, ref int offset)
    {
        if (offset >= bytes.Length) return string.Empty;
        var length = (int)Compressed(bytes, ref offset);
        var result = System.Text.Encoding.UTF8.GetString(bytes, offset, length);
        offset += length;
        return result;
    }

    private static CustomAttributeData MarshalAs(object owner, byte[] descriptor)
    {
        var offset = 1;
        var arraySubType = 0;
        short sizeParamIndex = 0;
        var sizeConst = 0;
        string? marshalType = null;
        Type? marshalTypeRef = null;
        string? marshalCookie = null;
        switch (descriptor[0])
        {
            case 0x1E: // ByValArray: element count, then the optional element type.
            case 0x17: // ByValTStr: character count.
                if (offset < descriptor.Length) sizeConst = (int)Compressed(descriptor, ref offset);
                if (descriptor[0] == 0x1E && offset < descriptor.Length) arraySubType = (int)Compressed(descriptor, ref offset);
                break;
            case 0x2A: // LPArray: element type, size parameter, element count, flags.
                if (offset < descriptor.Length) arraySubType = (int)Compressed(descriptor, ref offset);
                if (offset < descriptor.Length) sizeParamIndex = (short)Compressed(descriptor, ref offset);
                if (offset < descriptor.Length) sizeConst = (int)Compressed(descriptor, ref offset);
                break;
            case 0x2C: // CustomMarshaler: type library GUID, native type name, marshaller type, cookie.
                DescriptorString(descriptor, ref offset);
                DescriptorString(descriptor, ref offset);
                marshalType = DescriptorString(descriptor, ref offset);
                marshalCookie = DescriptorString(descriptor, ref offset);
                marshalTypeRef = TryResolveType(owner, marshalType);
                break;
        }

        var attribute = typeof(System.Runtime.InteropServices.MarshalAsAttribute);
        var named = new List<CustomAttributeNamedArgument>
        {
            Named(attribute, "ArraySubType", arraySubType),
            Named(attribute, "SizeParamIndex", sizeParamIndex),
            Named(attribute, "SizeConst", sizeConst),
            Named(attribute, "IidParameterIndex", 0),
            Named(attribute, "SafeArraySubType", 0),
        };
        if (marshalType != null) named.Add(Named(attribute, "MarshalType", marshalType));
        if (marshalTypeRef != null) named.Add(Named(attribute, "MarshalTypeRef", marshalTypeRef));
        if (marshalCookie != null) named.Add(Named(attribute, "MarshalCookie", marshalCookie));
        return Pseudo(
            attribute,
            [typeof(System.Runtime.InteropServices.UnmanagedType)],
            [new CustomAttributeTypedArgument(typeof(System.Runtime.InteropServices.UnmanagedType), (int)descriptor[0])],
            named.ToArray());
    }

    private static void AddMarshalAs(object owner, bool returnParameter, List<System.Reflection.CustomAttributeData> result)
    {
        var descriptor = MarshalDescriptor(owner, returnParameter);
        if (descriptor is { Length: > 0 }) result.Add(MarshalAs(owner, descriptor));
    }

    private static void AddDllImport(MethodBase method, List<System.Reflection.CustomAttributeData> result)
    {
        var flags = PInvokeFlags(method);
        if (flags < 0) return;
        var attribute = typeof(System.Runtime.InteropServices.DllImportAttribute);
        var charSet = (flags & 0x6) switch { 0x2 => 2, 0x4 => 3, 0x6 => 4, _ => 1 };
        var callingConvention = (flags & 0x700) switch { 0x200 => 2, 0x300 => 3, 0x400 => 4, 0x500 => 5, _ => 1 };
        result.Add(Pseudo(
            attribute,
            [typeof(string)],
            [new CustomAttributeTypedArgument(typeof(string), PInvokeName(method, true))],
            [
                Named(attribute, "EntryPoint", PInvokeName(method, false)),
                Named(attribute, "CharSet", charSet),
                Named(attribute, "ExactSpelling", (flags & 0x1) != 0),
                Named(attribute, "SetLastError", (flags & 0x40) != 0),
                Named(attribute, "PreserveSig", (method.GetMethodImplementationFlags() & MethodImplAttributes.PreserveSig) != 0),
                Named(attribute, "CallingConvention", callingConvention),
                Named(attribute, "BestFitMapping", (flags & 0x30) == 0x10),
                Named(attribute, "ThrowOnUnmappableChar", (flags & 0x3000) == 0x1000),
            ]));
    }

    // Stock .NET lists these before the attributes stored in metadata.
    private static void AddPseudoAttributes(object owner, bool returnParameter, List<System.Reflection.CustomAttributeData> result)
    {
        switch (owner)
        {
            case Type type:
                // Array types are serializable; the other constructed shapes have no definition flags.
                if (type.IsArray)
                {
                    result.Add(new RuntimeCustomAttributeData(typeof(SerializableAttribute)));
                    break;
                }
                if (type.HasElementType || type.IsGenericParameter || type.IsFunctionPointer) break;
                var typeFlags = type.Attributes;
                if ((typeFlags & TypeAttributes.Serializable) != 0) result.Add(new RuntimeCustomAttributeData(typeof(SerializableAttribute)));
                if ((typeFlags & TypeAttributes.Import) != 0) result.Add(new RuntimeCustomAttributeData(typeof(System.Runtime.InteropServices.ComImportAttribute)));
                break;
            case System.Reflection.FieldInfo field:
                AddMarshalAs(field, false, result);
                var offset = FieldOffset(field);
                if (offset >= 0)
                    result.Add(Pseudo(
                        typeof(System.Runtime.InteropServices.FieldOffsetAttribute),
                        [typeof(int)],
                        [new CustomAttributeTypedArgument(typeof(int), offset)],
                        []));
                if ((field.Attributes & FieldAttributes.NotSerialized) != 0) result.Add(new RuntimeCustomAttributeData(typeof(NonSerializedAttribute)));
                break;
            case MethodBase method when returnParameter:
                AddMarshalAs(method, true, result);
                break;
            case MethodBase method:
                AddDllImport(method, result);
                if ((method.GetMethodImplementationFlags() & MethodImplAttributes.PreserveSig) != 0)
                    result.Add(new RuntimeCustomAttributeData(typeof(System.Runtime.InteropServices.PreserveSigAttribute)));
                break;
            case ParameterInfo parameter:
                if (parameter.IsIn) result.Add(new RuntimeCustomAttributeData(typeof(System.Runtime.InteropServices.InAttribute)));
                if (parameter.IsOut) result.Add(new RuntimeCustomAttributeData(typeof(System.Runtime.InteropServices.OutAttribute)));
                if (parameter.IsOptional) result.Add(new RuntimeCustomAttributeData(typeof(System.Runtime.InteropServices.OptionalAttribute)));
                AddMarshalAs(parameter, false, result);
                break;
        }
    }

    internal static IList<System.Reflection.CustomAttributeData> ReadAll(object owner, bool returnParameter)
    {
        var result = new List<System.Reflection.CustomAttributeData>();
        AddPseudoAttributes(owner, returnParameter, result);
        result.AddRange(Read(owner, returnParameter));
        return result.AsReadOnly();
    }

    internal static bool IsDefined(object owner, Type filter)
    {
        var attributes = new List<System.Reflection.CustomAttributeData>(Read(owner, false));
        AddPseudoAttributes(owner, false, attributes);
        foreach (var data in attributes)
            if (filter.IsAssignableFrom(data.AttributeType)) return true;
        return false;
    }

    private static object? Value(CustomAttributeTypedArgument argument)
    {
        if (argument.Value is IList<CustomAttributeTypedArgument> elements)
        {
            var array = Array.CreateInstance(argument.ArgumentType.GetElementType()!, elements.Count);
            for (var i = 0; i < elements.Count; i++) array.SetValue(Value(elements[i]), i);
            return array;
        }
        if (argument.ArgumentType.IsEnum && argument.Value != null)
            return Enum.ToObject(argument.ArgumentType, argument.Value);
        return argument.Value;
    }

    private static List<System.Reflection.CustomAttributeData> Select(
        List<System.Reflection.CustomAttributeData> attributes, Type? filter)
    {
        var selected = new List<System.Reflection.CustomAttributeData>();
        foreach (var data in attributes)
            if (filter == null || filter.IsAssignableFrom(data.AttributeType)) selected.Add(data);
        return selected;
    }

    internal static object[] AttributeArray(Type? filter, int length) =>
        filter != null && !filter.IsValueType && !filter.ContainsGenericParameters
            ? (object[])Array.CreateInstance(filter, length) : new object[length];

    private static object[] Materialize(List<System.Reflection.CustomAttributeData> selected, Type? filter)
    {
        var result = AttributeArray(filter, selected.Count);
        for (var i = 0; i < selected.Count; i++)
        {
            var data = selected[i];
            var args = new object?[data.ConstructorArguments.Count];
            for (var j = 0; j < args.Length; j++) args[j] = Value(data.ConstructorArguments[j]);
            var instance = data.Constructor.Invoke(args);
            foreach (var named in data.NamedArguments)
            {
                if (named.MemberInfo is System.Reflection.FieldInfo field) field.SetValue(instance, Value(named.TypedValue));
                else ((System.Reflection.PropertyInfo)named.MemberInfo).SetValue(instance, Value(named.TypedValue));
            }
            result[i] = instance;
        }
        return result;
    }

    internal static object[] Instantiate(object owner, Type? filter)
    {
        var attributes = new List<System.Reflection.CustomAttributeData>(Read(owner, false));
        AddPseudoAttributes(owner, false, attributes);
        return Materialize(Select(attributes, filter), filter);
    }

    private static List<System.Reflection.CustomAttributeData> SelectPseudo(object owner, bool returnParameter, Type? filter)
    {
        var attributes = new List<System.Reflection.CustomAttributeData>();
        // Stock .NET reports an array's Serializable in its data but never instantiates it.
        if (owner is not Type { IsArray: true }) AddPseudoAttributes(owner, returnParameter, attributes);
        return Select(attributes, filter);
    }

    // Instances of the metadata-defined attributes, followed by the pseudo-custom attributes.
    internal static object[] WithPseudo(object owner, bool returnParameter, Type? filter, object[] metadata)
    {
        var pseudo = Materialize(SelectPseudo(owner, returnParameter, filter), null);
        if (pseudo.Length == 0) return metadata;
        var result = AttributeArray(filter, metadata.Length + pseudo.Length);
        for (var i = 0; i < metadata.Length; i++) result[i] = metadata[i];
        for (var i = 0; i < pseudo.Length; i++) result[metadata.Length + i] = pseudo[i];
        return result;
    }

    internal static bool IsPseudoDefined(object owner, bool returnParameter, Type filter) =>
        SelectPseudo(owner, returnParameter, filter).Count > 0;
}
