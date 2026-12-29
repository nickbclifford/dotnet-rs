using System.Globalization;
using System.Reflection;

namespace DotnetRs;

/// <summary>
/// The constructors and methods of one array type. They have no metadata: the VES supplies them
/// (ECMA-335 II.14.2), and everything reflection reports about them follows from the array type's
/// rank and element type.
/// </summary>
internal sealed class ArrayTypeMembers
{
    private readonly System.Reflection.ConstructorInfo[] constructors;
    private readonly System.Reflection.MethodInfo[] methods;

    public ArrayTypeMembers(RuntimeType arrayType)
    {
        constructors = System.Array.ConvertAll(
            ConstructorArities(arrayType),
            arity => (System.Reflection.ConstructorInfo)new ArrayConstructorInfo(arrayType, arity));
        methods =
        [
            new ArrayMethodInfo(arrayType, ArrayMethodKind.Get),
            new ArrayMethodInfo(arrayType, ArrayMethodKind.Set),
            new ArrayMethodInfo(arrayType, ArrayMethodKind.Address),
        ];
    }

    // All of them are public instance members, so the binding flags select all or none.
    private static bool Selects(BindingFlags flags) =>
        (flags & (BindingFlags.Public | BindingFlags.Instance)) == (BindingFlags.Public | BindingFlags.Instance);

    public IEnumerable<System.Reflection.ConstructorInfo> Constructors(BindingFlags flags) =>
        Selects(flags) ? constructors : [];

    public IEnumerable<System.Reflection.MethodInfo> Methods(BindingFlags flags) =>
        Selects(flags) ? methods : [];

    /// <summary>How many parameters each constructor has.</summary>
    private static int[] ConstructorArities(RuntimeType arrayType)
    {
        if (!arrayType.IsSZArray)
        {
            // One length per dimension, or a lower bound and a length.
            var rank = arrayType.GetArrayRank();
            return [rank, 2 * rank];
        }

        // One length for the vector, and optionally one for each level of vectors nested in it.
        var arities = new List<int>();
        for (Type? type = arrayType; type is { IsSZArray: true }; type = type.GetElementType())
            arities.Add(arities.Count + 1);
        return arities.ToArray();
    }
}

/// <summary>What the constructors and methods of an array type have in common.</summary>
internal static class ArrayMember
{
    public const CallingConventions CallingConvention = CallingConventions.Standard | CallingConventions.HasThis;

    /// <summary>The token of a method without metadata: row 0 of the method table.</summary>
    public const int MetadataToken = 0x06000000;

    /// <summary>The parameters: <paramref name="int32s"/> of type int, then one of type <paramref name="last"/>.</summary>
    public static System.Reflection.ParameterInfo[] CreateParameters(MethodBase member, int int32s, Type? last)
    {
        var parameters = new System.Reflection.ParameterInfo[int32s + (last is null ? 0 : 1)];
        for (var i = 0; i < parameters.Length; i++)
            parameters[i] = new ArrayParameterInfo(member, i, i < int32s ? typeof(int) : last!);
        return parameters;
    }

    /// <summary>Throws the CLR's exception if <paramref name="target"/> can't be the member's array.</summary>
    public static void CheckTarget(Type arrayType, object? target)
    {
        if (target is null)
            throw new TargetException("Non-static method requires a target.");
        if (!arrayType.IsInstanceOfType(target))
            // The CLR names the two types in this order.
            throw new TargetException($"Object type {arrayType} does not match target type {target.GetType()}.");
    }

    /// <summary>The arguments converted to the parameter types. The caller's array is left alone.</summary>
    public static object?[] ConvertArguments(System.Reflection.ParameterInfo[] parameters, object?[]? arguments)
    {
        arguments ??= [];
        if (arguments.Length != parameters.Length)
            throw new TargetParameterCountException("Parameter count mismatch.");
        var converted = new object?[arguments.Length];
        for (var i = 0; i < converted.Length; i++)
        {
            if (arguments[i] == Type.Missing)
                throw new ArgumentException("Missing parameter does not have a default value.", nameof(parameters));
            converted[i] = ((RuntimeType)parameters[i].ParameterType).CheckValue(arguments[i]);
        }
        return converted;
    }

    /// <summary>The first <paramref name="count"/> converted arguments, which are all of type int.</summary>
    public static int[] Int32s(object?[] arguments, int count)
    {
        var values = new int[count];
        for (var i = 0; i < count; i++) values[i] = (int)arguments[i]!;
        return values;
    }

    /// <summary>Whether <paramref name="exception"/> reaches the caller inside a TargetInvocationException.</summary>
    public static bool Wraps(BindingFlags invokeAttr) => (invokeAttr & BindingFlags.DoNotWrapExceptions) == 0;

    public static object[] NoAttributes(Type attributeType)
    {
        ArgumentNullException.ThrowIfNull(attributeType);
        return AttributeDataReader.AttributeArray(attributeType, 0);
    }

    /// <summary>
    /// Whether the CLR finds the same definition behind two members. It compares the module and the
    /// token, and none of these has a token.
    /// </summary>
    public static bool HasSameDefinition(MemberInfo member, MemberInfo other) =>
        other.GetType() == member.GetType() && other.Module == member.Module;

    public static bool HasNoAttribute(Type attributeType)
    {
        ArgumentNullException.ThrowIfNull(attributeType);
        return false;
    }
}

/// <summary>A constructor of an array type.</summary>
internal sealed class ArrayConstructorInfo : System.Reflection.ConstructorInfo
{
    private readonly RuntimeType arrayType;
    private readonly System.Reflection.ParameterInfo[] parameters;

    public ArrayConstructorInfo(RuntimeType arrayType, int arity)
    {
        this.arrayType = arrayType;
        parameters = ArrayMember.CreateParameters(this, arity, null);
    }

    public override string Name => ConstructorName;
    public override Type DeclaringType => arrayType;
    public override Type ReflectedType => arrayType;
    public override System.Reflection.Module Module => arrayType.Module;
    public override int MetadataToken => ArrayMember.MetadataToken;
    public override MethodAttributes Attributes => MethodAttributes.Public | MethodAttributes.RTSpecialName;
    public override CallingConventions CallingConvention => ArrayMember.CallingConvention;
    public override MethodImplAttributes GetMethodImplementationFlags() => MethodImplAttributes.IL;
    public override System.RuntimeMethodHandle MethodHandle => ArrayAccessors.HandleOf(this);
    public override bool ContainsGenericParameters => arrayType.ContainsGenericParameters;
    public override bool IsSecurityCritical => true;
    public override bool IsSecuritySafeCritical => false;
    public override bool IsSecurityTransparent => false;
    public override System.Reflection.ParameterInfo[] GetParameters() =>
        (System.Reflection.ParameterInfo[])parameters.Clone();
    public override System.Reflection.MethodBody? GetMethodBody() => null;
    public override bool HasSameMetadataDefinitionAs(MemberInfo other) => ArrayMember.HasSameDefinition(this, other);
    public override string ToString() => MemberFormat.Method(this, typeof(void));

    public override object[] GetCustomAttributes(bool inherit) => [];
    public override object[] GetCustomAttributes(Type attributeType, bool inherit) => ArrayMember.NoAttributes(attributeType);
    public override IList<CustomAttributeData> GetCustomAttributesData() => [];
    public override bool IsDefined(Type attributeType, bool inherit) => ArrayMember.HasNoAttribute(attributeType);

    private void CheckCreatable()
    {
        if (ContainsGenericParameters)
            throw new MemberAccessException(
                $"Cannot create an instance of {arrayType} because Type.ContainsGenericParameters is true.");
    }

    public override object Invoke(BindingFlags invokeAttr, Binder? binder, object?[]? parameters, CultureInfo? culture)
    {
        CheckCreatable();
        var arguments = ArrayMember.Int32s(
            ArrayMember.ConvertArguments(this.parameters, parameters), this.parameters.Length);
        try
        {
            return ArrayAccessors.Construct(arrayType, arguments);
        }
        catch (Exception exception) when (ArrayMember.Wraps(invokeAttr))
        {
            throw new TargetInvocationException(exception);
        }
    }

    // Running a constructor again on an array that exists. The CLR gets as far as calling it.
    public override object? Invoke(
        object? obj, BindingFlags invokeAttr, Binder? binder, object?[]? parameters, CultureInfo? culture)
    {
        CheckCreatable();
        ArrayMember.CheckTarget(arrayType, obj);
        ArrayMember.ConvertArguments(this.parameters, parameters);
        var exception = new InvalidProgramException(
            "Non-static methods with UnmanagedCallersOnlyAttribute are invalid.");
        throw ArrayMember.Wraps(invokeAttr) ? new TargetInvocationException(exception) : exception;
    }
}

/// <summary>The methods of an array type that <c>System.Array</c> doesn't declare.</summary>
internal enum ArrayMethodKind
{
    /// <summary><c>T Get(int index, …)</c></summary>
    Get,

    /// <summary><c>void Set(int index, …, T value)</c></summary>
    Set,

    /// <summary><c>ref T Address(int index, …)</c></summary>
    Address,
}

/// <summary>A method of an array type that <c>System.Array</c> doesn't declare.</summary>
internal sealed class ArrayMethodInfo : System.Reflection.MethodInfo
{
    private const string IncompatibleSignature =
        "Cannot bind to the target method because its signature is not compatible with that of the delegate type.";

    private readonly RuntimeType arrayType;
    private readonly ArrayMethodKind kind;
    private readonly System.Reflection.ParameterInfo[] parameters;
    private readonly ArrayParameterInfo returnParameter;

    public ArrayMethodInfo(RuntimeType arrayType, ArrayMethodKind kind)
    {
        this.arrayType = arrayType;
        this.kind = kind;
        var element = arrayType.GetElementType()!;
        parameters = ArrayMember.CreateParameters(this, Rank, kind == ArrayMethodKind.Set ? element : null);
        returnParameter = new ArrayParameterInfo(this, -1, kind switch
        {
            ArrayMethodKind.Get => element,
            ArrayMethodKind.Set => typeof(void),
            _ => element.MakeByRefType(),
        });
    }

    private int Rank => arrayType.GetArrayRank();

    public override string Name => kind switch
    {
        ArrayMethodKind.Get => "Get",
        ArrayMethodKind.Set => "Set",
        _ => "Address",
    };

    public override Type DeclaringType => arrayType;
    public override Type ReflectedType => arrayType;
    public override System.Reflection.Module Module => arrayType.Module;
    public override int MetadataToken => ArrayMember.MetadataToken;
    public override MethodAttributes Attributes => MethodAttributes.Public;
    public override CallingConventions CallingConvention => ArrayMember.CallingConvention;
    public override MethodImplAttributes GetMethodImplementationFlags() => MethodImplAttributes.IL;
    public override System.RuntimeMethodHandle MethodHandle => ArrayAccessors.HandleOf(this);
    public override bool ContainsGenericParameters => arrayType.ContainsGenericParameters;
    public override bool IsSecurityCritical => true;
    public override bool IsSecuritySafeCritical => false;
    public override bool IsSecurityTransparent => false;
    public override Type ReturnType => returnParameter.ParameterType;
    public override System.Reflection.ParameterInfo ReturnParameter => returnParameter;
    public override ICustomAttributeProvider ReturnTypeCustomAttributes => returnParameter;
    public override System.Reflection.ParameterInfo[] GetParameters() =>
        (System.Reflection.ParameterInfo[])parameters.Clone();
    public override System.Reflection.MethodBody? GetMethodBody() => null;
    public override bool HasSameMetadataDefinitionAs(MemberInfo other) => ArrayMember.HasSameDefinition(this, other);
    public override string ToString() => MemberFormat.Method(this, ReturnType);

    public override System.Reflection.MethodInfo GetBaseDefinition() => this;
    public override Type[] GetGenericArguments() => [];
    public override System.Reflection.MethodInfo GetGenericMethodDefinition() => throw new InvalidOperationException();

    public override System.Reflection.MethodInfo MakeGenericMethod(params Type[] typeArguments)
    {
        ArgumentNullException.ThrowIfNull(typeArguments, "methodInstantiation");
        throw new InvalidOperationException(
            $"{this} is not a GenericMethodDefinition. MakeGenericMethod may only be called on a method for which " +
            "MethodBase.IsGenericMethodDefinition is true.");
    }

    public override object[] GetCustomAttributes(bool inherit) => [];
    public override object[] GetCustomAttributes(Type attributeType, bool inherit) => ArrayMember.NoAttributes(attributeType);
    public override IList<CustomAttributeData> GetCustomAttributesData() => [];
    public override bool IsDefined(Type attributeType, bool inherit) => ArrayMember.HasNoAttribute(attributeType);

    public override object? Invoke(
        object? obj, BindingFlags invokeAttr, Binder? binder, object?[]? parameters, CultureInfo? culture)
    {
        if (ContainsGenericParameters)
            throw new InvalidOperationException(
                "Late bound operations cannot be performed on types or methods for which ContainsGenericParameters is true.");
        ArrayMember.CheckTarget(arrayType, obj);
        var arguments = ArrayMember.ConvertArguments(this.parameters, parameters);
        try
        {
            return Run(obj, arguments);
        }
        catch (Exception exception) when (ArrayMember.Wraps(invokeAttr))
        {
            throw new TargetInvocationException(exception);
        }
    }

    /// <summary>Runs the method with arguments that have the parameter types.</summary>
    private object? Run(object? array, object?[] arguments)
    {
        var indices = ArrayMember.Int32s(arguments, Rank);
        switch (kind)
        {
            case ArrayMethodKind.Get:
                return FromElement(ArrayAccessors.Get(arrayType, array, indices));
            case ArrayMethodKind.Set:
                ArrayAccessors.Set(arrayType, array, indices, arguments[^1]);
                return null;
            default:
                return FromElement(ArrayAccessors.Address(arrayType, array, indices));
        }
    }

    // Reflection returns a pointer as a System.Reflection.Pointer.
    private unsafe object? FromElement(object? element)
    {
        var type = arrayType.GetElementType()!;
        return type.IsPointer ? Pointer.Box((void*)(nint)element!, type) : element;
    }

    public override System.Delegate CreateDelegate(Type delegateType) => CreateDelegate(delegateType, null, isClosed: false);

    public override System.Delegate CreateDelegate(Type delegateType, object? target) =>
        CreateDelegate(delegateType, target, isClosed: target is not null);

    /// <summary>
    /// A delegate that takes the array as its first argument, or is closed over it. The delegate
    /// calls a method of the support library, which runs this one.
    /// </summary>
    private System.Delegate CreateDelegate(Type delegateType, object? target, bool isClosed)
    {
        ArgumentNullException.ThrowIfNull(delegateType);
        if (!delegateType.IsSubclassOf(typeof(MulticastDelegate)))
            throw new ArgumentException("Type must derive from Delegate.", nameof(delegateType));
        var types = System.Array.ConvertAll(parameters, parameter => parameter.ParameterType);
        if (!isClosed)
            types = [arrayType, .. types];
        var invoke = delegateType.GetMethod("Invoke")!;
        var given = invoke.GetParameters();
        if (given.Length != types.Length
            || (isClosed && !arrayType.IsInstanceOfType(target))
            || !Converts(ReturnType, invoke.ReturnType))
            throw new ArgumentException(IncompatibleSignature);
        for (var i = 0; i < types.Length; i++)
            if (!Converts(given[i].ParameterType, types[i]))
                throw new ArgumentException(IncompatibleSignature);
        if (kind == ArrayMethodKind.Address)
            throw new NotSupportedException("Delegates to the Address method of an array type are not supported.");
        return ObjectArrayDelegates.Create(
            delegateType,
            isClosed ? arguments => Run(target, arguments)! : arguments => Run(arguments[0], arguments[1..])!);
    }

    // Delegate variance: the same type, or a reference conversion.
    private static bool Converts(Type from, Type to) =>
        from == to || (!from.IsValueType && !to.IsValueType && to.IsAssignableFrom(from));
}

/// <summary>A parameter, or the return value, of a member of an array type.</summary>
internal sealed class ArrayParameterInfo : System.Reflection.ParameterInfo
{
    public ArrayParameterInfo(MemberInfo member, int position, Type type)
    {
        MemberImpl = member;
        PositionImpl = position;
        ClassImpl = type;
        AttrsImpl = ParameterAttributes.None;
    }

    public override bool HasDefaultValue => false;
    public override object? DefaultValue => DBNull.Value;
    public override object? RawDefaultValue => DBNull.Value;

    public override object[] GetCustomAttributes(bool inherit) => [];
    public override object[] GetCustomAttributes(Type attributeType, bool inherit) => ArrayMember.NoAttributes(attributeType);
    public override IList<CustomAttributeData> GetCustomAttributesData() => [];
    public override bool IsDefined(Type attributeType, bool inherit) => ArrayMember.HasNoAttribute(attributeType);
}
