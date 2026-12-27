using System;
using System.Threading;
using Microsoft.Win32.SafeHandles;

namespace DotnetRs;

// Unnamed mutexes only: a non-empty name throws PlatformNotSupportedException, where CoreLib
// implements named mutexes on every platform. A null or empty name means unnamed, as in CoreLib.
[Stub(InPlaceOf = "System.Threading.Mutex")]
public sealed class Mutex : WaitHandle
{
    public Mutex() : this(false) { }

    public Mutex(bool initiallyOwned)
    {
        SafeWaitHandle = new SafeWaitHandle(WaitObjects.CreateMutex(initiallyOwned), ownsHandle: false);
    }

    public Mutex(bool initiallyOwned, string? name) : this(initiallyOwned, name, out _) { }

    public Mutex(bool initiallyOwned, string? name, out bool createdNew)
        : this(Unnamed(initiallyOwned, name))
    {
        createdNew = true;
    }

    public Mutex(string? name, NamedWaitHandleOptions options) : this(false, name, out _) { }

    public Mutex(bool initiallyOwned, string? name, NamedWaitHandleOptions options)
        : this(initiallyOwned, name, out _) { }

    public Mutex(bool initiallyOwned, string? name, NamedWaitHandleOptions options, out bool createdNew)
        : this(initiallyOwned, name, out createdNew) { }

    public static Mutex OpenExisting(string name) => throw Named(name);

    public static Mutex OpenExisting(string name, NamedWaitHandleOptions options) => throw Named(name);

    public static bool TryOpenExisting(string name, out Mutex? result) => throw Named(name);

    public static bool TryOpenExisting(string name, NamedWaitHandleOptions options, out Mutex? result) =>
        throw Named(name);

    public void ReleaseMutex()
    {
        SafeWaitHandle handle = SafeWaitHandle;
        ObjectDisposedException.ThrowIf(handle.IsClosed, this);
        if (!WaitObjects.ReleaseMutex(handle.DangerousGetHandle()))
        {
            throw new ApplicationException(
                "Object synchronization method was called from an unsynchronized block of code.");
        }
    }

    // Runs before the handle is created, so a named request allocates nothing.
    private static bool Unnamed(bool initiallyOwned, string? name)
    {
        if (!string.IsNullOrEmpty(name))
        {
            throw new PlatformNotSupportedException(WaitObjects.NamedNotSupported);
        }
        return initiallyOwned;
    }

    private static Exception Named(string name)
    {
        ArgumentException.ThrowIfNullOrEmpty(name);
        return new PlatformNotSupportedException(WaitObjects.NamedNotSupported);
    }
}
