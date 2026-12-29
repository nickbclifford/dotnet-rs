using System.Globalization;
using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

public class ConstructorInfo : System.Reflection.ConstructorInfo
{
    [RuntimeSlot(RuntimeSlotId.ConstructorInfoIndex)]
    [UsedImplicitly] private nint index;

    public override string ToString() => MemberFormat.Method(this, typeof(void));

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(Type attributeType, bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern bool IsMetadataDefined(Type attributeType, bool inherit);

    public override object[] GetCustomAttributes(bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, null, GetMetadataAttributes(inherit));

    public override object[] GetCustomAttributes(Type attributeType, bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, attributeType, GetMetadataAttributes(attributeType, inherit));

    public override IList<CustomAttributeData> GetCustomAttributesData() =>
        AttributeDataReader.ReadAll(this, false);

    public override System.Reflection.MethodBody? GetMethodBody() => MethodBodyReader.Create(this);

    public override bool IsDefined(Type attributeType, bool inherit) =>
        IsMetadataDefined(attributeType, inherit) || AttributeDataReader.IsPseudoDefined(this, false, attributeType);

    public override extern Type? DeclaringType { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override Type? ReflectedType => DeclaringType;
    public override System.Reflection.Module Module => DeclaringType!.Module;

    public override extern string Name { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern MethodImplAttributes GetMethodImplementationFlags();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern ParameterInfo[] GetParameters();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern object? Invoke(object? obj, BindingFlags invokeAttr, Binder? binder, object?[]? parameters, CultureInfo? culture);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern object Invoke(BindingFlags invokeAttr, Binder? binder, object?[]? parameters, CultureInfo? culture);

    public override extern MethodAttributes Attributes { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern System.RuntimeMethodHandle MethodHandle { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override extern CallingConventions CallingConvention { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override bool ContainsGenericParameters => DeclaringType?.ContainsGenericParameters ?? false;
}
