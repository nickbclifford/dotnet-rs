using System.Globalization;
using System.Reflection;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

[Stub(InPlaceOf = "System.RuntimeType")]
internal class RuntimeType : TypeInfo
{
    [RuntimeSlot(RuntimeSlotId.RuntimeTypeIndex)]
    [UsedImplicitly] private nint index;

    // Set once for an array type, so that reflection returns the same objects each time.
    private ArrayTypeMembers? arrayMembers;

    /// <summary>The members the VES supplies for this array type.</summary>
    private ArrayTypeMembers ArrayMembers
    {
        get
        {
            if (Volatile.Read(ref arrayMembers) is null)
                Interlocked.CompareExchange(ref arrayMembers, new ArrayTypeMembers(this), null);
            return arrayMembers!;
        }
    }

    /// <summary>
    /// The value to pass to a parameter of this type for <paramref name="value"/>: the conversions of
    /// CoreLib's <c>RuntimeType.CheckValue</c>, which <c>MethodBase.Invoke</c> applies.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal extern object? CheckValue(object? value);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern bool IsInstanceOfType(object? o);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeGenericType(params Type[] typeArguments);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeByRefType();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeArrayType();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type MakeArrayType(int rank);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern int GetArrayRank();

    public override extern bool IsSZArray { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override bool IsAssignableFrom(Type? c)
    {
        // https://learn.microsoft.com/en-us/dotnet/api/system.type.isassignablefrom?view=net-9.0#returns
        if (c == null)
            return false;

        if (c == this)
            return true;

        // Pointers and byrefs convert to nothing but themselves.
        if (IsPointer || IsByRef || c.IsPointer || c.IsByRef)
            return false;

        if (this == typeof(object))
            return true;

        if (c is RuntimeType source && !ContainsGenericParameters && !source.ContainsGenericParameters)
            return source.CanCastTo(this)
                || (IsGenericType && GetGenericTypeDefinition() == typeof(Nullable<>) && GetGenericArguments()[0] == c);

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

        return false;
    }

    /// <summary>
    /// Whether an instance of this closed type is one of <paramref name="target"/>, which is closed too:
    /// the rule of the cast instructions, as in CoreLib's <c>RuntimeTypeHandle.CanCastTo</c>.
    /// </summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern bool CanCastTo(Type target);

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

    public override extern bool IsConstructedGenericType { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern bool IsEnum { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public override extern bool IsByRefLike { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    [MethodImpl(MethodImplOptions.InternalCall)]
    protected override extern bool IsValueTypeImpl();

    [MethodImpl(MethodImplOptions.InternalCall)]
    public override extern Type GetEnumUnderlyingType();

    // net10.0 does not declare this virtual; .NET 11 dispatch resolves the matching
    // support method when its CoreLib adds Type.GetNullableUnderlyingType.
    [MethodImpl(MethodImplOptions.InternalCall)]
    public virtual extern Type? GetNullableUnderlyingType();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern string[] GetEnumInfoNames();

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Array GetEnumInfoValues();

    private void CheckEnum()
    {
        if (!IsActualEnum)
            throw new ArgumentException("Type provided must be an Enum.", "enumType");
    }

    public override string[] GetEnumNames()
    {
        CheckEnum();
        var names = GetEnumInfoNames();
        var copy = new string[names.Length];
        System.Array.Copy(names, copy, names.Length);
        return copy;
    }

    public override System.Array GetEnumValues()
    {
        CheckEnum();
        var values = GetEnumValuesAsUnderlyingType();
        var result = System.Array.CreateInstance(this, values.Length);
        System.Array.Copy(values, result, values.Length);
        return result;
    }

    public override System.Array GetEnumValuesAsUnderlyingType()
    {
        CheckEnum();
        var values = GetEnumInfoValues();
        var underlying = GetEnumUnderlyingType();
        var result = System.Array.CreateInstance(underlying, values.Length);
        for (var i = 0; i < values.Length; i++)
        {
            if (underlying == typeof(sbyte)) ((sbyte[])result)[i] = unchecked((sbyte)((byte[])values)[i]);
            else if (underlying == typeof(byte)) ((byte[])result)[i] = ((byte[])values)[i];
            else if (underlying == typeof(short)) ((short[])result)[i] = unchecked((short)((ushort[])values)[i]);
            else if (underlying == typeof(ushort)) ((ushort[])result)[i] = ((ushort[])values)[i];
            else if (underlying == typeof(int)) ((int[])result)[i] = unchecked((int)((uint[])values)[i]);
            else if (underlying == typeof(uint)) ((uint[])result)[i] = ((uint[])values)[i];
            else if (underlying == typeof(long)) ((long[])result)[i] = unchecked((long)((ulong[])values)[i]);
            else if (underlying == typeof(ulong)) ((ulong[])result)[i] = ((ulong[])values)[i];
            else throw new InvalidOperationException("Unknown enum underlying type.");
        }
        return result;
    }

    private static bool IntegerType(Type t) => t == typeof(sbyte) || t == typeof(byte) ||
        t == typeof(short) || t == typeof(ushort) || t == typeof(int) || t == typeof(uint) ||
        t == typeof(long) || t == typeof(ulong);

    private static ulong EnumBits(object value, Type valueType)
    {
        if (valueType.IsEnum) valueType = valueType.GetEnumUnderlyingType();
        if (valueType == typeof(sbyte)) return unchecked((ulong)(sbyte)value);
        if (valueType == typeof(byte)) return (byte)value;
        if (valueType == typeof(short)) return unchecked((ulong)(short)value);
        if (valueType == typeof(ushort)) return (ushort)value;
        if (valueType == typeof(int)) return unchecked((ulong)(int)value);
        if (valueType == typeof(uint)) return (uint)value;
        if (valueType == typeof(long)) return unchecked((ulong)(long)value);
        if (valueType == typeof(ulong)) return (ulong)value;
        throw new ArgumentException("Value must be an enum or an integer.", nameof(value));
    }

    private static ulong BitsAt(System.Array values, int index)
    {
        if (values is byte[] b) return b[index];
        if (values is ushort[] s) return s[index];
        if (values is uint[] i) return i[index];
        return ((ulong[])values)[index];
    }

    private int EnumValueIndex(ulong value)
    {
        var values = GetEnumInfoValues();
        if (values.Length <= 32)
        {
            for (var i = 0; i < values.Length; i++)
                if (BitsAt(values, i) == value) return i;
            return -1;
        }
        var low = 0;
        var high = values.Length - 1;
        while (low <= high)
        {
            var middle = (low + high) >> 1;
            var current = BitsAt(values, middle);
            if (current == value) return middle;
            if (current < value) low = middle + 1;
            else high = middle - 1;
        }
        return -1;
    }

    public override string? GetEnumName(object value)
    {
        ArgumentNullException.ThrowIfNull(value);
        var valueType = value.GetType();
        if (!valueType.IsEnum && !IntegerType(valueType))
            throw new ArgumentException("Value must be an enum or an integer.", nameof(value));
        CheckEnum();
        var bits = EnumBits(value, valueType);
        var t = GetEnumUnderlyingType();
        long signed = unchecked((long)bits);
        if (t == typeof(sbyte) && (signed < sbyte.MinValue || signed > sbyte.MaxValue)) return null;
        if (t == typeof(byte) && bits > byte.MaxValue) return null;
        if (t == typeof(short) && (signed < short.MinValue || signed > short.MaxValue)) return null;
        if (t == typeof(ushort) && bits > ushort.MaxValue) return null;
        if (t == typeof(int) && (signed < int.MinValue || signed > int.MaxValue)) return null;
        if (t == typeof(uint) && bits > uint.MaxValue) return null;
        if (t == typeof(sbyte) || t == typeof(byte)) bits &= byte.MaxValue;
        else if (t == typeof(short) || t == typeof(ushort)) bits &= ushort.MaxValue;
        else if (t == typeof(int) || t == typeof(uint)) bits &= uint.MaxValue;
        var index = EnumValueIndex(bits);
        return index < 0 ? null : GetEnumInfoNames()[index];
    }

    public override bool IsEnumDefined(object value)
    {
        ArgumentNullException.ThrowIfNull(value);
        CheckEnum();
        var valueType = value.GetType();
        if (valueType.IsEnum)
        {
            if (valueType != this) throw new ArgumentException("Enum type does not match.");
            valueType = valueType.GetEnumUnderlyingType();
        }
        if (valueType == typeof(string))
        {
            var names = GetEnumInfoNames();
            foreach (var name in names) if (name == (string)value) return true;
            return false;
        }
        if (!IntegerType(valueType)) throw new InvalidOperationException("Unknown enum type.");
        if (valueType != GetEnumUnderlyingType()) throw new ArgumentException("Enum underlying type does not match.");
        var bits = EnumBits(value, valueType);
        if (valueType == typeof(sbyte) || valueType == typeof(byte)) bits &= byte.MaxValue;
        else if (valueType == typeof(short) || valueType == typeof(ushort)) bits &= ushort.MaxValue;
        else if (valueType == typeof(int) || valueType == typeof(uint)) bits &= uint.MaxValue;
        return EnumValueIndex(bits) >= 0;
    }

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
    internal bool IsActualInterface =>
        (Attributes & TypeAttributes.ClassSemanticsMask) == TypeAttributes.Interface;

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

        var accepting = new List<MethodBase>();
        foreach (var constructor in GetConstructors(bindingAttr))
        {
            if (MethodAcceptsArity(constructor, bindingAttr, argumentTypes))
                accepting.Add(constructor);
        }
        if (accepting.Count == 0)
            throw new MissingMethodException($"Constructor on type '{FullName}' not found.");
        var candidates = accepting.ToArray();

        MethodBase? selected;
        object? state = null;
        try
        {
            selected = binder == DefaultBinder ? FindExactMatch(candidates, argumentTypes) : null;
            selected ??= binder.BindToMethod(bindingAttr, candidates, ref args, null, culture, null, out state);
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

        var result = ((System.Reflection.ConstructorInfo)selected).Invoke(bindingAttr, binder, args, culture);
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

    // The metadata queries below return the members of this type and its base types. An array type
    // has no metadata, so for one they start at System.Array, and the members the VES supplies come
    // from ArrayMembers.

    protected override System.Reflection.ConstructorInfo? GetConstructorImpl(
        BindingFlags bindingAttr, Binder? binder, CallingConventions callConvention,
        Type[] types, ParameterModifier[]? modifiers)
    {
        // CoreLib uses exact matching before consulting a binder and ignores callConvention here.
        if (!IsArray && (binder == null || (bindingAttr & BindingFlags.ExactBinding) != 0))
            return GetConstructorDefault(bindingAttr, types);

        var candidates = new List<MethodBase>();
        foreach (var constructor in GetConstructors(bindingAttr))
        {
            if (MethodAcceptsArity(constructor, bindingAttr, types))
                candidates.Add(constructor);
        }
        if (candidates.Count == 0) return null;
        if (types.Length == 0 && candidates.Count == 1) return (System.Reflection.ConstructorInfo)candidates[0];
        return (binder ?? DefaultBinder).SelectMethod(bindingAttr, candidates.ToArray(), types, modifiers)
            as System.Reflection.ConstructorInfo;
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Reflection.ConstructorInfo? GetConstructorDefault(BindingFlags bindingAttr, Type[] types);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Reflection.ConstructorInfo[] GetMetadataConstructors(BindingFlags bindingAttr);

    public override System.Reflection.ConstructorInfo[] GetConstructors(BindingFlags bindingAttr) =>
        IsArray ? ArrayMembers.Constructors(bindingAttr).ToArray() : GetMetadataConstructors(bindingAttr);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern MemberInfo[] GetMetadataMembers(BindingFlags bindingAttr);

    public override MemberInfo[] GetMembers(BindingFlags bindingAttr)
    {
        var members = GetMetadataMembers(bindingAttr);
        return IsArray ? WithArrayMembers(members, MemberTypes.All, bindingAttr, null) : members;
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern MemberInfo[] GetMetadataMembers(string name, MemberTypes type, BindingFlags bindingAttr);

    public override MemberInfo[] GetMember(string name, MemberTypes type, BindingFlags bindingAttr)
    {
        ArgumentNullException.ThrowIfNull(name);
        var members = GetMetadataMembers(name, type, bindingAttr);
        return IsArray ? WithArrayMembers(members, type, bindingAttr, name) : members;
    }

    /// <summary>
    /// The members of an array type of the given kinds: its methods, then the inherited ones, then
    /// its constructors, then the rest of <paramref name="inherited"/>, in an array of the same type.
    /// </summary>
    private MemberInfo[] WithArrayMembers(MemberInfo[] inherited, MemberTypes types, BindingFlags bindingAttr, string? name)
    {
        var members = new List<MemberInfo>(inherited);
        if ((types & MemberTypes.Constructor) != 0)
            members.InsertRange(
                members.FindLastIndex(member => member is System.Reflection.MethodInfo) + 1,
                ArrayMembers.Constructors(bindingAttr).Where(member => NameMatches(member.Name, name, bindingAttr)));
        if ((types & MemberTypes.Method) != 0)
            members.InsertRange(
                0, ArrayMembers.Methods(bindingAttr).Where(member => NameMatches(member.Name, name, bindingAttr)));
        var result = (MemberInfo[])System.Array.CreateInstance(inherited.GetType().GetElementType()!, members.Count);
        members.CopyTo(result);
        return result;
    }

    // A pattern that ends in * matches a prefix, as Type.GetMember documents.
    private static bool NameMatches(string name, string? pattern, BindingFlags bindingAttr)
    {
        if (pattern is null) return true;
        return pattern.EndsWith('*')
            ? name.StartsWith(pattern.Substring(0, pattern.Length - 1), NameComparison(bindingAttr))
            : name.Equals(pattern, NameComparison(bindingAttr));
    }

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

    // Type's name for "any number of generic parameters", and the same for parameters.
    private const int AnyCount = -1;

    protected override System.Reflection.MethodInfo? GetMethodImpl(
        string name,
        BindingFlags bindingAttr,
        Binder? binder,
        CallingConventions callConvention,
        Type[]? types,
        ParameterModifier[]? modifiers
    ) => GetMethodImpl(name, AnyCount, bindingAttr, binder, callConvention, types, modifiers);

    // CoreLib's `RuntimeType.GetMethodImplCommon`.
    protected override System.Reflection.MethodInfo? GetMethodImpl(
        string name,
        int genericParameterCount,
        BindingFlags bindingAttr,
        Binder? binder,
        CallingConventions callConvention,
        Type[]? types,
        ParameterModifier[]? modifiers
    )
    {
        var candidates = GetMethodCandidates(name, bindingAttr, genericParameterCount, types?.Length ?? AnyCount);
        if (IsArray && genericParameterCount is (AnyCount or 0))
            candidates = ArrayMethodCandidates(name, bindingAttr, types).Concat(candidates).ToArray();
        if (types is not null && (bindingAttr & BindingFlags.ExactBinding) != 0)
            candidates = AcceptingMethods(candidates, bindingAttr, types);
        if (candidates.Length == 0) return null;
        if (candidates.Length == 1 && (types is null || types.Length == 0)) return candidates[0];
        if (types is null)
        {
            // Overloads are ambiguous. Methods that hide each other are not: the most derived one,
            // which comes first, is the answer.
            var first = ParameterTypes(candidates[0]);
            for (var i = 1; i < candidates.Length; i++)
                if (!SameTypes(first, ParameterTypes(candidates[i])))
                    throw new AmbiguousMatchException(
                        $"Ambiguous match found for '{candidates[0].DeclaringType} {candidates[0]}'.");
            return candidates[0];
        }
        if ((binder is null || binder == DefaultBinder) && FindExactMatch(candidates, types) is { } exact)
            return exact;
        return (binder ?? DefaultBinder).SelectMethod(bindingAttr, candidates, types, modifiers)
            as System.Reflection.MethodInfo;
    }

    // These two are methods of their own so that only the calls that need them allocate a closure.
    private IEnumerable<System.Reflection.MethodInfo> ArrayMethodCandidates(
        string name, BindingFlags bindingAttr, Type[]? types) =>
        ArrayMembers.Methods(bindingAttr).Where(method =>
            method.Name.Equals(name, NameComparison(bindingAttr))
            && (types is null || method.GetParameters().Length == types.Length));

    private static System.Reflection.MethodInfo[] AcceptingMethods(
        System.Reflection.MethodInfo[] candidates, BindingFlags bindingAttr, Type[] types) =>
        candidates.Where(method => MethodAcceptsArity(method, bindingAttr, types)).ToArray();

    /// <summary>
    /// The only candidate whose parameter types are exactly <paramref name="types"/>, or null if none
    /// or several are. The default binder always prefers it, and running the binder costs much more
    /// than this.
    /// </summary>
    private static T? FindExactMatch<T>(T[] candidates, Type?[] types) where T : MethodBase
    {
        T? match = null;
        foreach (var candidate in candidates)
        {
            if (!SameTypes(types, ParameterTypes(candidate))) continue;
            if (match is not null) return null;
            match = candidate;
        }
        return match;
    }

    private static Type[] ParameterTypes(MethodBase method)
    {
        var parameters = method.GetParameters();
        var types = new Type[parameters.Length];
        for (var i = 0; i < types.Length; i++) types[i] = parameters[i].ParameterType;
        return types;
    }

    private static bool SameTypes(Type?[] left, Type?[] right)
    {
        if (left.Length != right.Length) return false;
        for (var i = 0; i < left.Length; i++)
            if (left[i] != right[i]) return false;
        return true;
    }

    private static StringComparison NameComparison(BindingFlags bindingAttr) =>
        (bindingAttr & BindingFlags.IgnoreCase) != 0 ? StringComparison.OrdinalIgnoreCase : StringComparison.Ordinal;

    /// <summary>The methods of this type and its base types with a name and numbers of parameters.</summary>
    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Reflection.MethodInfo[] GetMethodCandidates(
        string name, BindingFlags bindingAttr, int genericParameterCount, int parameterCount);

    [MethodImpl(MethodImplOptions.InternalCall)]
    private extern System.Reflection.MethodInfo[] GetMetadataMethods(BindingFlags bindingAttr);

    public override System.Reflection.MethodInfo[] GetMethods(BindingFlags bindingAttr)
    {
        var methods = GetMetadataMethods(bindingAttr);
        return IsArray ? ArrayMembers.Methods(bindingAttr).Concat(methods).ToArray() : methods;
    }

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

    private string? DefaultMemberName()
    {
        for (Type? type = this; type != null; type = type.BaseType)
        {
            var attributes = type.GetCustomAttributes(typeof(DefaultMemberAttribute), false);
            if (attributes.Length != 0)
                return ((DefaultMemberAttribute)attributes[0]).MemberName;
        }
        return null;
    }

    public override MemberInfo[] GetDefaultMembers() =>
        DefaultMemberName() is { } name ? GetMember(name) : [];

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
            name = DefaultMemberName() ?? nameof(ToString);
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

        var comparison = NameComparison(invokeAttr);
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
        if (selected is not System.Reflection.MethodInfo method)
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

    public override bool IsDefined(Type attributeType, bool inherit) =>
        IsMetadataDefined(attributeType, inherit) || AttributeDataReader.IsPseudoDefined(this, false, attributeType);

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
