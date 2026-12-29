using System.Globalization;
using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

public class MethodInfo : System.Reflection.MethodInfo
{
    [RuntimeSlot(RuntimeSlotId.MethodInfoIndex)]
    [UsedImplicitly] private nint index;

    public override string ToString() => MemberFormat.Method(this, ReturnType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetMetadataAttributes(Type attributeType, bool inherit);

    public override object[] GetCustomAttributes(bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, null, GetMetadataAttributes(inherit));

    public override object[] GetCustomAttributes(Type attributeType, bool inherit) =>
        AttributeDataReader.WithPseudo(this, false, attributeType, GetMetadataAttributes(attributeType, inherit));

    public override IList<CustomAttributeData> GetCustomAttributesData() =>
        AttributeDataReader.ReadAll(this, false);

    public override System.Reflection.MethodBody? GetMethodBody() => MethodBodyReader.Create(this);

    private ICustomAttributeProvider GetReturnTypeAttributes() => ReturnParameter;
    public override ICustomAttributeProvider ReturnTypeCustomAttributes => GetReturnTypeAttributes();

    public override System.Reflection.ParameterInfo ReturnParameter => new ReturnParameterStub(this);

    private sealed class ReturnParameterStub : System.Reflection.ParameterInfo
    {
        private readonly MethodInfo owner;

        public ReturnParameterStub(MethodInfo owner)
        {
            this.owner = owner;
        }

        public override object[] GetCustomAttributes(bool inherit) =>
            owner.GetReturnCustomAttributes(null);

        public override object[] GetCustomAttributes(Type attributeType, bool inherit)
        {
            ArgumentNullException.ThrowIfNull(attributeType);
            return owner.GetReturnCustomAttributes(attributeType);
        }

        public override IList<CustomAttributeData> GetCustomAttributesData() =>
            AttributeDataReader.ReadAll(owner, true);

        public override bool IsDefined(Type attributeType, bool inherit)
        {
            ArgumentNullException.ThrowIfNull(attributeType);
            return owner.IsReturnDefined(attributeType);
        }

        public override MemberInfo Member => owner;

        public override ParameterAttributes Attributes => owner.GetReturnParameterAttributes();

        public override int Position => -1;

        public override Type ParameterType => owner.ReturnType;

        public override string? Name => null;
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern bool IsMetadataDefined(Type attributeType, bool inherit);

    public override bool IsDefined(Type attributeType, bool inherit) =>
        IsMetadataDefined(attributeType, inherit) || AttributeDataReader.IsPseudoDefined(this, false, attributeType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern object[] GetReturnMetadataAttributes(Type? attributeType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern bool IsReturnMetadataDefined(Type attributeType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern ParameterAttributes GetReturnParameterAttributes();

    private object[] GetReturnCustomAttributes(Type? attributeType) =>
        AttributeDataReader.WithPseudo(this, true, attributeType, GetReturnMetadataAttributes(attributeType));

    private bool IsReturnDefined(Type attributeType) =>
        IsReturnMetadataDefined(attributeType) || AttributeDataReader.IsPseudoDefined(this, true, attributeType);

    public override extern Type? DeclaringType { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override Type? ReflectedType => DeclaringType;
    public override System.Reflection.Module Module => DeclaringType!.Module;
    
    public override extern string Name { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern MethodImplAttributes GetMethodImplementationFlags();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern ParameterInfo[] GetParameters();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern object? Invoke(object? obj, BindingFlags invokeAttr, Binder? binder, object?[]? parameters,
        CultureInfo? culture);

    public override extern MethodAttributes Attributes { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    
    public override extern System.RuntimeMethodHandle MethodHandle { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Reflection.MethodInfo GetBaseDefinition();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type[] GetGenericArguments();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Reflection.MethodInfo GetGenericMethodDefinition();
    public override extern Type ReturnType { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override extern CallingConventions CallingConvention { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override extern bool IsGenericMethod { [MethodImpl(MethodImplOptions.InternalCall)] get; }
    public override extern bool IsGenericMethodDefinition { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override bool ContainsGenericParameters
    {
        get
        {
            if (DeclaringType?.ContainsGenericParameters ?? false) return true;
            if (IsGenericMethod)
                foreach (var type in GetGenericArguments())
                    if (type.ContainsGenericParameters) return true;
            return false;
        }
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Reflection.MethodInfo MakeGenericMethod(params Type[] typeArguments);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Delegate CreateDelegate(Type delegateType);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Delegate CreateDelegate(Type delegateType, object? target);
}