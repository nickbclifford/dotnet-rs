using System.Reflection;
using JetBrains.Annotations;

namespace DotnetRs;

public class EventInfo : System.Reflection.EventInfo
{
    [RuntimeSlot(RuntimeSlotId.EventInfoName)]
    [UsedImplicitly] private string? name;
    [RuntimeSlot(RuntimeSlotId.EventInfoAdd)]
    [UsedImplicitly] private System.Reflection.MethodInfo? add;
    [RuntimeSlot(RuntimeSlotId.EventInfoRemove)]
    [UsedImplicitly] private System.Reflection.MethodInfo? remove;
    [RuntimeSlot(RuntimeSlotId.EventInfoRaise)]
    [UsedImplicitly] private System.Reflection.MethodInfo? raise;
    [RuntimeSlot(RuntimeSlotId.EventInfoOther)]
    [UsedImplicitly] private System.Reflection.MethodInfo[]? other;
    [RuntimeSlot(RuntimeSlotId.EventInfoAttributes)]
    [UsedImplicitly] private int attributes;

    public override string Name => name ?? string.Empty;
    public override Type? DeclaringType => add?.DeclaringType;
    public override Type? ReflectedType => DeclaringType;
    public override EventAttributes Attributes => (EventAttributes)attributes;
    public override string ToString() => $"{EventHandlerType} {Name}";

    private static System.Reflection.MethodInfo? Visible(System.Reflection.MethodInfo? method, bool nonPublic) =>
        method != null && (nonPublic || method.IsPublic) ? method : null;

    public override System.Reflection.MethodInfo? GetAddMethod(bool nonPublic) => Visible(add, nonPublic);
    public override System.Reflection.MethodInfo? GetRemoveMethod(bool nonPublic) => Visible(remove, nonPublic);
    public override System.Reflection.MethodInfo? GetRaiseMethod(bool nonPublic) => Visible(raise, nonPublic);
    public override System.Reflection.MethodInfo[] GetOtherMethods(bool nonPublic) =>
        other?.Where(method => nonPublic || method.IsPublic).ToArray() ?? Array.Empty<System.Reflection.MethodInfo>();
    public override IList<System.Reflection.CustomAttributeData> GetCustomAttributesData() => AttributeDataReader.ReadAll(this, false);
    public override object[] GetCustomAttributes(bool inherit) => AttributeDataReader.Instantiate(this, null);
    public override object[] GetCustomAttributes(Type attributeType, bool inherit) =>
        AttributeDataReader.Instantiate(this, attributeType ?? throw new ArgumentNullException(nameof(attributeType)));
    public override bool IsDefined(Type attributeType, bool inherit) =>
        AttributeDataReader.IsDefined(this, attributeType ?? throw new ArgumentNullException(nameof(attributeType)));
}
