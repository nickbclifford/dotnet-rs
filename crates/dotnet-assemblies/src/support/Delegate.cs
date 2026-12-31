using System.Runtime.Serialization;
using System.Runtime.CompilerServices;
using JetBrains.Annotations;

namespace DotnetRs;

[Stub(InPlaceOf = "System.Delegate")]
public abstract class Delegate : ICloneable, ISerializable
{
    [RuntimeSlot(RuntimeSlotId.DelegateTarget)]
    [UsedImplicitly] internal object? _target;
    [RuntimeSlot(RuntimeSlotId.DelegateMethodIndex)]
    [UsedImplicitly] internal nint _method;

    protected Delegate(object target, nint method)
    {
        _target = target;
        // Guest method pointers reserve zero for null; this slot stores the registry index.
        _method = method - 1;
    }

    public extern object? Target { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public virtual bool HasSingleTarget => true;

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern override bool Equals(object? obj);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public extern override int GetHashCode();

    // Routes through the runtime's reflection invoke path, so argument conversion, by-ref write-back
    // and TargetInvocationException wrapping match MethodInfo.Invoke. A multicast delegate invokes
    // every entry and returns the last result, as in the CLR.
    public object? DynamicInvoke(params object?[]? args)
    {
        object? result = null;
        foreach (Delegate entry in GetInvocationList())
        {
            result = entry.DynamicInvokeSingle(args);
        }
        return result;
    }

    public virtual Delegate[] GetInvocationList() => new Delegate[] { this };

    public static InvocationListEnumerator<TDelegate> EnumerateInvocationList<TDelegate>(
        TDelegate? d) where TDelegate : Delegate =>
        new InvocationListEnumerator<TDelegate>(Unsafe.As<MulticastDelegate>(d));

    public struct InvocationListEnumerator<TDelegate> where TDelegate : Delegate
    {
        private readonly MulticastDelegate? _delegate;
        private int _index;
        private TDelegate? _current;

        internal InvocationListEnumerator(MulticastDelegate? d)
        {
            _delegate = d;
            _index = -1;
        }

        public TDelegate Current => _current!;

        public bool MoveNext()
        {
            int index = _index + 1;
            if ((_current = Unsafe.As<TDelegate>(_delegate?.TryGetAt(index))) == null)
            {
                return false;
            }
            _index = index;
            return true;
        }

        public InvocationListEnumerator<TDelegate> GetEnumerator() => this;
    }

    private object? DynamicInvokeSingle(object?[]? args)
    {
        System.Reflection.MethodInfo method = Method;
        object? target = Target;
        if (!method.IsStatic)
        {
            return method.Invoke(target, args);
        }
        if (target == null)
        {
            return method.Invoke(null, args);
        }
        // A static method closed over its first argument receives the target as that argument.
        int count = args == null ? 0 : args.Length;
        object?[] closed = new object?[count + 1];
        closed[0] = target;
        if (count > 0)
        {
            System.Array.Copy(args!, 0, closed, 1, count);
        }
        return method.Invoke(null, closed);
    }

    public static System.Delegate CreateDelegate(Type type, System.Reflection.MethodInfo method)
    {
        ArgumentNullException.ThrowIfNull(type);
        ArgumentNullException.ThrowIfNull(method);
        return method.CreateDelegate(type);
    }

    public static System.Delegate CreateDelegate(Type type, object? firstArgument, System.Reflection.MethodInfo method)
    {
        ArgumentNullException.ThrowIfNull(type);
        ArgumentNullException.ThrowIfNull(method);
        return method.CreateDelegate(type, firstArgument);
    }

    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern Delegate? Combine(Delegate? a, Delegate? b);

    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern Delegate? Remove(Delegate? source, Delegate? value);

    protected virtual Delegate CombineImpl(Delegate? d) => throw new NotSupportedException();

    protected virtual Delegate? RemoveImpl(Delegate? d) => d == (object)this ? null : this;
    
    public extern System.Reflection.MethodInfo Method { [MethodImpl(MethodImplOptions.InternalCall)] get; }

    public object Clone() => MemberwiseClone();

    public void GetObjectData(SerializationInfo info, StreamingContext context) { }
}
