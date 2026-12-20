using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

public class ParameterInfo : System.Reflection.ParameterInfo
{
    [RuntimeSlot(RuntimeSlotId.ParameterInfoMethodIndex)]
    [UsedImplicitly] private nint method_index;
    [RuntimeSlot(RuntimeSlotId.ParameterInfoPosition)]
    [UsedImplicitly] private int position;

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern string GetName();
    public override string? Name => GetName();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern Type GetParameterType();
    public override Type ParameterType => GetParameterType();

    public override int Position => position;

    public override ParameterAttributes Attributes => GetParameterAttributes();
    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern ParameterAttributes GetParameterAttributes();

    public override bool HasDefaultValue => (Attributes & ParameterAttributes.HasDefault) != 0;
    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object? GetDefaultConstant();
    public override object? RawDefaultValue => HasDefaultValue ? GetDefaultConstant() :
        IsOptional ? Missing.Value : DBNull.Value;
    public override object? DefaultValue
    {
        get
        {
            var value = RawDefaultValue;
            return HasDefaultValue && value != null && ParameterType.IsEnum
                ? Enum.ToObject(ParameterType, value) : value;
        }
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern MemberInfo GetMember();
    public override MemberInfo Member => GetMember();

    public override object[] GetCustomAttributes(bool inherit) => AttributeDataReader.Instantiate(this, null);

    public override object[] GetCustomAttributes(Type attributeType, bool inherit) =>
        AttributeDataReader.Instantiate(this, attributeType ?? throw new ArgumentNullException(nameof(attributeType)));

    public override IList<CustomAttributeData> GetCustomAttributesData() =>
        AttributeDataReader.ReadAll(this, false);

    public override bool IsDefined(Type attributeType, bool inherit) =>
        AttributeDataReader.IsDefined(this, attributeType ?? throw new ArgumentNullException(nameof(attributeType)));
}
