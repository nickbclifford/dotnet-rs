using System.Globalization;
using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

[Stub(InPlaceOf = "System.RuntimeType")]
internal class RuntimeType : Type
{
    [RuntimeSlot(RuntimeSlotId.RuntimeTypeIndex)]
    [UsedImplicitly] private nint index;
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeGenericType(params Type[] typeArguments);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeByRefType();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeArrayType();

    public override bool IsAssignableFrom(Type? c)
    {
        // https://learn.microsoft.com/en-us/dotnet/api/system.type.isassignablefrom?view=net-9.0#returns
        if (c == null)
            return false;

        if (c == this)
            return true;

        // Check inheritance
        var baseType = c.BaseType;
        while (baseType != null)
        {
            if (baseType == this)
                return true;
            baseType = baseType.BaseType;
        }

        // Check interface implementation
        if (IsInterface)
        {
            var interfaces = c.GetInterfaces();
            if (interfaces.Any(t => t == this))
            {
                return true;
            }
        }

        // Check generic parameter constraints
        if (c.IsGenericParameter)
        {
            var constraints = c.GetGenericParameterConstraints();
            if (constraints.Any(t => t == this))
            {
                return true;
            }
        }

        // Check nullable value types
        if (c.IsValueType && IsGenericType && GetGenericTypeDefinition() == typeof(Nullable<>))
        {
            return GetGenericArguments()[0] == c;
        }

        return false;
    }

    public new bool IsAssignableTo(Type? targetType)
    {
        // IsAssignableTo is the inverse of IsAssignableFrom
        // this.IsAssignableTo(target) means target.IsAssignableFrom(this)
        return targetType?.IsAssignableFrom(this) ?? false;
    }
    
    public override extern System.Reflection.Assembly Assembly { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern string? GetQualifiedName();
    public override string? AssemblyQualifiedName => GetQualifiedName();

    public override extern Type? BaseType { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern string Name { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern string? FullName { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern string ToString();

    public override System.Reflection.Module Module => DotnetRs.Module.ForAssembly(Assembly);

    public override extern string? Namespace { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern bool IsGenericType { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern bool IsGenericTypeDefinition { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern bool IsGenericParameter { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type GetGenericTypeDefinition();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type[] GetGenericArguments();

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal extern object CreateInstanceDefaultCtor(bool publicOnly, bool skipCheck);

    // Replaces CoreLib's `RuntimeType.IsActualInterface`, which reads the method table through
    // `GetNativeTypeHandle` (`m_handle`). `DynamicMethod.Init` checks it for an owner type; that
    // read raised AccessViolationException before this override existed (plan 24 slice 2).
    internal bool IsActualInterface => IsInterface;

    // Replaces CoreLib's `RuntimeType.IsActualEnum`, which compares the method table's parent with
    // `Enum` through `GetNativeTypeHandle` (`m_handle`). The non-generic `Enum.Parse`,
    // `Enum.TryParse` and `Enum.ToObject` overloads validate their `Type` argument with it. Like
    // CoreLib, generic parameters constrained to `Enum` are not actual enums.
    internal bool IsActualEnum => !IsGenericParameter && IsEnum;

    // Replaces CoreLib's `RuntimeType.CreateInstanceImpl`, the funnel for every
    // `Activator.CreateInstance(Type, BindingFlags, Binder, object[], CultureInfo, ...)` overload.
    // CoreLib's body enumerates constructors through `RuntimeType.Cache`, which reads `m_cache`, a
    // field this stub doesn't have. This mirrors that body with `GetConstructors` and the same
    // candidate filter (`RuntimeType.FilterApplyMethodBase`) instead.
    internal object? CreateInstanceImpl(BindingFlags bindingAttr, Binder? binder, object?[]? args, CultureInfo? culture)
    {
        if (ContainsGenericParameters)
            throw new ArgumentException(
                $"Cannot create an instance of {this} because Type.ContainsGenericParameters is true.");
        args ??= [];
        binder ??= DefaultBinder;
        var publicOnly = (bindingAttr & BindingFlags.NonPublic) == 0;
        var wrapExceptions = (bindingAttr & BindingFlags.DoNotWrapExceptions) == 0;

        if (args.Length == 0 && (bindingAttr & BindingFlags.Public) != 0 &&
            (bindingAttr & BindingFlags.Instance) != 0 && IsValueType)
            return CreateInstanceDefaultCtor(publicOnly, wrapExceptions);

        var argumentTypes = args.Length == 0 ? EmptyTypes : new Type?[args.Length];
        for (var i = 0; i < args.Length; i++)
            argumentTypes[i] = args[i]?.GetType();

        var all = GetConstructors(bindingAttr);
        var candidates = new MethodBase[all.Length];
        var count = 0;
        foreach (var constructor in all)
        {
            if (MethodAcceptsArity(constructor, bindingAttr, argumentTypes))
                candidates[count++] = constructor;
        }
        if (count == 0)
            throw new MissingMethodException($"Constructor on type '{FullName}' not found.");
        if (count != candidates.Length)
            Array.Resize(ref candidates, count);

        MethodBase? selected;
        object? state;
        try
        {
            selected = binder.BindToMethod(bindingAttr, candidates, ref args, null, culture, null, out state);
        }
        catch (MissingMethodException inner)
        {
            throw new MissingMethodException($"Constructor on type '{FullName}' not found.", inner);
        }
        if (selected is null)
            throw new MissingMethodException($"Constructor on type '{FullName}' not found.");

        if (selected.GetParameters().Length == 0)
        {
            if (args.Length != 0)
                throw new NotSupportedException("Vararg calling convention not supported.");
            return CreateInstanceDefaultCtor(publicOnly: false, wrapExceptions);
        }

        var result = ((ConstructorInfo)selected).Invoke(bindingAttr, binder, args, culture);
        if (state != null)
            binder.ReorderArgumentArray(ref args, state);
        return result;
    }

    // The argument-count part of CoreLib's `RuntimeType.FilterApplyMethodBase`.
    private static bool MethodAcceptsArity(MethodBase method, BindingFlags bindingAttr, Type?[] argumentTypes)
    {
        var parameters = method.GetParameters();
        if (argumentTypes.Length == parameters.Length)
        {
            if ((bindingAttr & BindingFlags.ExactBinding) == 0 || (bindingAttr & BindingFlags.InvokeMethod) != 0)
                return true;
            for (var i = 0; i < parameters.Length; i++)
            {
                var type = argumentTypes[i];
                if (type is not null && type != parameters[i].ParameterType)
                    return false;
            }
            return true;
        }

        const BindingFlags invokeFlags = BindingFlags.InvokeMethod | BindingFlags.CreateInstance |
                                         BindingFlags.GetProperty | BindingFlags.SetProperty;
        if ((bindingAttr & invokeFlags) == 0)
            return false;

        bool needsParamArray;
        if (argumentTypes.Length > parameters.Length)
            needsParamArray = (method.CallingConvention & CallingConventions.VarArgs) == 0;
        else if ((bindingAttr & BindingFlags.OptionalParamBinding) == 0)
            needsParamArray = true;
        else
            needsParamArray = !parameters[argumentTypes.Length].IsOptional;
        if (!needsParamArray)
            return true;

        if (parameters.Length == 0 || argumentTypes.Length < parameters.Length - 1)
            return false;
        var last = parameters[^1];
        return last.ParameterType.IsArray && last.IsDefined(typeof(ParamArrayAttribute), false);
    }

    public override extern System.RuntimeTypeHandle TypeHandle { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override MemberTypes MemberType
    {
        get
        {
            var visibility = (int)(Attributes & TypeAttributes.VisibilityMask);
            return visibility >= (int)TypeAttributes.NestedPublic &&
                   visibility <= (int)TypeAttributes.NestedFamORAssem
                ? MemberTypes.NestedType
                : MemberTypes.TypeInfo;
        }
    }

    // shrug
    public override Type UnderlyingSystemType => this;


    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern TypeAttributes GetAttributeFlagsImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern ConstructorInfo? GetConstructorImpl(
        BindingFlags bindingAttr,
        Binder? binder,
        CallingConventions callConvention,
        Type[] types,
        ParameterModifier[]? modifiers
    );

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern ConstructorInfo[] GetConstructors(BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern MemberInfo[] GetMembers(BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern MemberInfo[] GetMember(string name, BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern MemberInfo[] GetMember(string name, MemberTypes type, BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern EventInfo? GetEvent(string name, BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern EventInfo[] GetEvents(BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern FieldInfo? GetField(string name, BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern FieldInfo[] GetFields(BindingFlags bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type? GetInterface(string name, bool ignoreCase);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type[] GetInterfaces();

    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern System.Reflection.MethodInfo? GetMethodImpl(
        string name,
        BindingFlags bindingAttr,
        Binder? binder,
        CallingConventions callConvention,
        Type[]? types,
        ParameterModifier[]? modifiers
    );

    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern System.Reflection.MethodInfo? GetMethodImpl(
        string name,
        int genericParameterCount,
        BindingFlags bindingAttr,
        Binder? binder,
        CallingConventions callConvention,
        Type[]? types,
        ParameterModifier[]? modifiers
    );

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern System.Reflection.MethodInfo[] GetMethods(BindingFlags bindingAttr);
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type? GetNestedType(string name, BindingFlags bindingAttr);
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type[] GetNestedTypes(BindingFlags bindingAttr);
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern PropertyInfo[] GetProperties(BindingFlags bindingAttr);
    
    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern PropertyInfo? GetPropertyImpl(
        string name,
        BindingFlags bindingAttr,
        Binder? binder,
        Type? returnType,
        Type[]? types,
        ParameterModifier[]? modifiers
    );

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern byte[] GetGuid();
    public override Guid GUID => new (GetGuid());

    public override object? InvokeMember(
        string name,
        BindingFlags invokeAttr,
        Binder? binder,
        object? target,
        object?[]? args,
        ParameterModifier[]? modifiers,
        CultureInfo? culture,
        string[]? namedParameters
    )
    {
        const BindingFlags memberOps = BindingFlags.InvokeMethod | BindingFlags.GetField |
            BindingFlags.SetField | BindingFlags.GetProperty | BindingFlags.SetProperty;
        var operations = invokeAttr & (memberOps | BindingFlags.CreateInstance);
        if (operations == 0
            || ((operations & BindingFlags.CreateInstance) != 0 && operations != BindingFlags.CreateInstance)
            || ((operations & BindingFlags.GetField) != 0 && (operations & BindingFlags.SetField) != 0)
            || ((operations & BindingFlags.GetProperty) != 0 && (operations & BindingFlags.SetProperty) != 0)
            || ((operations & BindingFlags.SetField) != 0 && (operations & (BindingFlags.GetProperty | BindingFlags.InvokeMethod)) != 0)
            || ((operations & BindingFlags.SetProperty) != 0 && (operations & (BindingFlags.GetField | BindingFlags.InvokeMethod)) != 0))
        {
            throw new ArgumentException("Invalid member invocation operation flags.", nameof(invokeAttr));
        }

        if ((invokeAttr & (BindingFlags)0xff) == 0)
        {
            invokeAttr |= BindingFlags.Public | BindingFlags.Instance;
            if (operations != BindingFlags.CreateInstance)
                invokeAttr |= BindingFlags.Static;
        }

        if (namedParameters != null && (namedParameters.Length > (args?.Length ?? 0)
            || System.Array.IndexOf(namedParameters, null) >= 0))
            throw new ArgumentException("Invalid named arguments.", nameof(namedParameters));

        args ??= [];
        binder ??= DefaultBinder;

        if ((invokeAttr & BindingFlags.CreateInstance) != 0)
            return CreateInstanceImpl(invokeAttr, binder, args, culture);

        if (name == null)
            throw new ArgumentNullException(nameof(name));
        if (name.Length == 0 || name == "[DISPID=0]")
        {
            Type? defaultType = this;
            string? defaultName = null;
            while (defaultType != null && defaultName == null)
            {
                var attributes = defaultType.GetCustomAttributes(typeof(DefaultMemberAttribute), false);
                if (attributes.Length != 0)
                    defaultName = ((DefaultMemberAttribute)attributes[0]).MemberName;
                defaultType = defaultType.BaseType;
            }
            name = defaultName ?? nameof(ToString);
        }

        if ((invokeAttr & (BindingFlags.GetField | BindingFlags.SetField)) != 0)
        {
            Type? fieldType = this;
            System.Reflection.FieldInfo? field = null;
            var isDeclaredFieldType = true;
            while (fieldType != null)
            {
                var found = fieldType.GetField(name, invokeAttr | BindingFlags.DeclaredOnly);
                if (found != null && (isDeclaredFieldType || !found.IsPrivate)
                    && (!found.IsStatic || isDeclaredFieldType || (invokeAttr & BindingFlags.FlattenHierarchy) != 0))
                {
                    field = found;
                    break;
                }
                if ((invokeAttr & BindingFlags.DeclaredOnly) != 0)
                    break;
                fieldType = fieldType.BaseType;
                isDeclaredFieldType = false;
            }
            if (field != null)
            {
                if ((invokeAttr & BindingFlags.SetField) != 0)
                {
                    if (args.Length != 1)
                        throw new TargetParameterCountException();
                    field.SetValue(target, args[0], invokeAttr, binder, culture);
                    return null;
                }
                if (args.Length != 0)
                    throw new ArgumentException("Field access does not take arguments.", nameof(args));
                return field.GetValue(target);
            }
            if ((operations & (BindingFlags.InvokeMethod | BindingFlags.GetProperty | BindingFlags.SetProperty)) == 0)
                throw new MissingFieldException($"Field '{name}' on type '{FullName}' was not found.");
        }

        var comparison = (invokeAttr & BindingFlags.IgnoreCase) != 0
            ? StringComparison.OrdinalIgnoreCase : StringComparison.Ordinal;
        var argumentTypes = new Type?[args.Length];
        var candidates = new List<MethodBase>();
        if ((operations & BindingFlags.InvokeMethod) != 0)
        {
            Type? searchType = this;
            var isDeclaredType = true;
            while (searchType != null)
            {
                foreach (var candidateMethod in searchType.GetMethods(invokeAttr | BindingFlags.DeclaredOnly))
                {
                    if ((!isDeclaredType && candidateMethod.IsPrivate && !candidateMethod.IsVirtual)
                        || (candidateMethod.IsStatic && !isDeclaredType
                            && (invokeAttr & BindingFlags.FlattenHierarchy) == 0)
                        || !candidateMethod.Name.Equals(name, comparison)
                        || !MethodAcceptsArity(candidateMethod, invokeAttr, argumentTypes))
                        continue;
                    var parameters = candidateMethod.GetParameters();
                    if (!isDeclaredType && candidates.Any(candidate =>
                        candidate.IsVirtual && candidateMethod.IsVirtual
                        && (candidate.Attributes & MethodAttributes.NewSlot) == 0
                        && candidate.Name == candidateMethod.Name
                        && candidate.IsStatic == candidateMethod.IsStatic
                        && candidate.GetGenericArguments().Length == candidateMethod.GetGenericArguments().Length
                        && candidate.GetParameters().Select(parameter => parameter.ParameterType)
                            .SequenceEqual(parameters.Select(parameter => parameter.ParameterType))))
                        continue;
                    candidates.Add(candidateMethod);
                }
                if ((invokeAttr & BindingFlags.DeclaredOnly) != 0)
                    break;
                searchType = searchType.BaseType;
                isDeclaredType = false;
            }
        }
        if (candidates.Count == 0 && (operations & (BindingFlags.GetProperty | BindingFlags.SetProperty)) != 0)
        {
            Type? searchType = this;
            var isDeclaredType = true;
            var seenProperties = new List<(string Name, Type Type, Type[] Indices)>();
            while (searchType != null)
            {
                foreach (var property in searchType.GetProperties(invokeAttr | BindingFlags.DeclaredOnly |
                             BindingFlags.Public | BindingFlags.NonPublic))
                {
                    if (!property.Name.Equals(name, comparison))
                        continue;
                    var getter = property.GetGetMethod(true);
                    var setter = property.GetSetMethod(true);
                    if (!isDeclaredType && (getter == null || getter.IsPrivate) && (setter == null || setter.IsPrivate))
                        continue;

                    // A derived property hides a base property of the same signature, not a
                    // differently typed overload. Collect the latter for the binder to choose.
                    var indices = property.GetIndexParameters().Select(p => p.ParameterType).ToArray();
                    if (!isDeclaredType && seenProperties.Any(seen => seen.Name == property.Name
                            && seen.Type == property.PropertyType && seen.Indices.SequenceEqual(indices)))
                        continue;
                    seenProperties.Add((property.Name, property.PropertyType, indices));

                    var propertyAccess = getter?.IsPublic == true || setter?.IsPublic == true
                        ? BindingFlags.Public : BindingFlags.NonPublic;
                    var accessor = (operations & BindingFlags.SetProperty) != 0 ? setter : getter;
                    if ((invokeAttr & propertyAccess) != 0 && accessor != null
                        && (invokeAttr & (accessor.IsPublic ? BindingFlags.Public : BindingFlags.NonPublic)) != 0
                        && (isDeclaredType || !accessor.IsPrivate)
                        && (!accessor.IsStatic || isDeclaredType || (invokeAttr & BindingFlags.FlattenHierarchy) != 0)
                        && MethodAcceptsArity(accessor, invokeAttr, argumentTypes))
                        candidates.Add(accessor);
                }
                if ((invokeAttr & BindingFlags.DeclaredOnly) != 0)
                    break;
                searchType = searchType.BaseType;
                isDeclaredType = false;
            }
        }
        if (candidates.Count == 0)
            throw new MissingMethodException($"Member '{name}' on type '{FullName}' was not found.");

        object? state;
        var selected = binder.BindToMethod(
            invokeAttr,
            candidates.ToArray(),
            ref args,
            modifiers,
            culture,
            namedParameters,
            out state);
        if (selected is not MethodInfo method)
            throw new MissingMethodException($"Method '{name}' on type '{FullName}' was not found.");
        try
        {
            return method.Invoke(target, invokeAttr, binder, args, culture);
        }
        finally
        {
            if (state != null)
                binder.ReorderArgumentArray(ref args, state);
        }
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern bool IsArrayImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    protected override extern bool IsByRefImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    protected override extern bool IsCOMObjectImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    protected override extern bool IsPointerImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    protected override extern bool IsPrimitiveImpl();


    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type? GetElementType();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    protected override extern bool HasElementTypeImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]    
    public override extern object[] GetCustomAttributes(bool inherit);

    [MethodImpl(MethodImplOptions.InternalCall)]    
    public override extern object[] GetCustomAttributes(Type attributeType, bool inherit);

    public override IList<CustomAttributeData> GetCustomAttributesData() =>
        new List<CustomAttributeData>();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern bool IsDefined(Type attributeType, bool inherit);

    // The base `Type.GetTypeCodeImpl` returns `TypeCode.Object` for everything because
    // `UnderlyingSystemType` is `this`. The real runtime `RuntimeType` overrides this to
    // map the intrinsic primitives onto their `TypeCode`; without it `Type.GetTypeCode`
    // reports `Object` for `int`/`double`/etc., which breaks consumers such as
    // `System.Linq.Expressions` (`TypeUtils.IsArithmetic`) that switch on the type code.
    protected override TypeCode GetTypeCodeImpl()
    {
        if (IsEnum)
        {
            return GetTypeCode(GetEnumUnderlyingType());
        }

        if (this == typeof(bool)) return TypeCode.Boolean;
        if (this == typeof(char)) return TypeCode.Char;
        if (this == typeof(sbyte)) return TypeCode.SByte;
        if (this == typeof(byte)) return TypeCode.Byte;
        if (this == typeof(short)) return TypeCode.Int16;
        if (this == typeof(ushort)) return TypeCode.UInt16;
        if (this == typeof(int)) return TypeCode.Int32;
        if (this == typeof(uint)) return TypeCode.UInt32;
        if (this == typeof(long)) return TypeCode.Int64;
        if (this == typeof(ulong)) return TypeCode.UInt64;
        if (this == typeof(float)) return TypeCode.Single;
        if (this == typeof(double)) return TypeCode.Double;
        if (this == typeof(decimal)) return TypeCode.Decimal;
        if (this == typeof(DateTime)) return TypeCode.DateTime;
        if (this == typeof(string)) return TypeCode.String;
        if (this == typeof(DBNull)) return TypeCode.DBNull;
        return TypeCode.Object;
    }
}
