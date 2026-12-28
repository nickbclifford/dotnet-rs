using System.Runtime.CompilerServices;

namespace DotnetRs;

// Every member of CoreLib's DependentHandle, over the VM's own handle table. The Unsafe*
// members are what ConditionalWeakTable calls on an entry it knows
// is allocated.
[Stub(InPlaceOf = "System.Runtime.DependentHandle")]
public struct DependentHandle : IDisposable
{
    private nint _handle;

    public DependentHandle(object? target, object? dependent)
    {
        _handle = DependentHandles.Alloc(target, dependent);
    }

    public readonly bool IsAllocated => _handle != 0;

    public object? Target
    {
        readonly get => DependentHandles.GetTarget(Allocated());
        set
        {
            nint handle = Allocated();
            if (value != null) throw new InvalidOperationException();
            DependentHandles.Clear(handle);
        }
    }

    public object? Dependent
    {
        readonly get => DependentHandles.GetDependent(Allocated());
        set => DependentHandles.SetDependent(Allocated(), value);
    }

    public readonly (object? Target, object? Dependent) TargetAndDependent
    {
        get
        {
            object? target = DependentHandles.GetTargetAndDependent(Allocated(), out object? dependent);
            return (target, dependent);
        }
    }

    internal readonly object? UnsafeGetTarget() => DependentHandles.GetTarget(_handle);

    internal readonly object? UnsafeGetTargetAndDependent(out object? dependent) =>
        DependentHandles.GetTargetAndDependent(_handle, out dependent);

    internal readonly void UnsafeSetTargetToNull() => DependentHandles.Clear(_handle);

    internal readonly void UnsafeSetDependent(object? dependent) =>
        DependentHandles.SetDependent(_handle, dependent);

    public void Dispose()
    {
        nint handle = _handle;
        if (handle == 0) return;
        _handle = 0;
        DependentHandles.Free(handle);
    }

    private readonly nint Allocated()
    {
        nint handle = _handle;
        if (handle == 0) throw new InvalidOperationException();
        return handle;
    }
}

// The VM's dependent handles. A handle whose target is null, or was collected, has no dependent.
internal static class DependentHandles
{
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern nint Alloc(object? target, object? dependent);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object? GetTarget(nint handle);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object? GetDependent(nint handle);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object? GetTargetAndDependent(nint handle, out object? dependent);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void SetDependent(nint handle, object? dependent);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void Clear(nint handle);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern void Free(nint handle);
}
