using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

public class FieldInfo : System.Reflection.FieldInfo
{
    [RuntimeSlot(RuntimeSlotId.FieldInfoIndex)]
    [UsedImplicitly] private nint index;

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(Type attributeType, bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern bool IsMetadataDefined(Type attributeType, bool inherit);

    public override string ToString() => MemberFormat.Field(this);

    public override object[] GetCustomAttributes(bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, null, GetMetadataAttributes(inherit));

    public override object[] GetCustomAttributes(Type attributeType, bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, attributeType, GetMetadataAttributes(attributeType, inherit));

    public override IList<CustomAttributeData> GetCustomAttributesData() =>
        AttributeDataReader.ReadAll(this, false);

    public override bool IsDefined(Type attributeType, bool inherit) =>
        IsMetadataDefined(attributeType, inherit) || AttributeDataReader.IsPseudoDefined(this, false, attributeType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern Type GetDeclaringType();
    public override Type DeclaringType => GetDeclaringType();
    public override Type ReflectedType => GetDeclaringType();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern string GetName();
    public override string Name => GetName();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern object? GetValue(object? obj);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern void SetValue(object? obj, object? value, BindingFlags invokeAttr, Binder? binder, System.Globalization.CultureInfo? culture);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern object? GetRawConstantValue();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern FieldAttributes GetFieldAttributes();
    public override FieldAttributes Attributes => GetFieldAttributes();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.RuntimeFieldHandle GetFieldHandle();
    public override System.RuntimeFieldHandle FieldHandle => GetFieldHandle();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern Type GetFieldType();
    public override Type FieldType => GetFieldType();
}
