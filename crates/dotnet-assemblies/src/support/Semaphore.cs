using System;
using System.Threading;
using Microsoft.Win32.SafeHandles;

namespace DotnetRs;

// Named semaphores throw PlatformNotSupportedException, as CoreLib does on Unix.
[Stub(InPlaceOf = "System.Threading.Semaphore")]
public sealed class Semaphore : WaitHandle
{
    public Semaphore(int initialCount, int maximumCount)
    {
        Validate(initialCount, maximumCount);
        SafeWaitHandle = new SafeWaitHandle(
            WaitObjects.CreateSemaphore(initialCount, maximumCount), ownsHandle: false);
    }

    public Semaphore(int initialCount, int maximumCount, string? name)
        : this(initialCount, maximumCount, name, out _) { }

    public Semaphore(int initialCount, int maximumCount, string? name, out bool createdNew)
        : this(Unnamed(initialCount, maximumCount, name), maximumCount)
    {
        createdNew = true;
    }

    public Semaphore(int initialCount, int maximumCount, string? name, NamedWaitHandleOptions options)
        : this(initialCount, maximumCount, name, out _) { }

    public Semaphore(
        int initialCount, int maximumCount, string? name, NamedWaitHandleOptions options, out bool createdNew)
        : this(initialCount, maximumCount, name, out createdNew) { }

    public static Semaphore OpenExisting(string name) => throw Named(name);

    public static Semaphore OpenExisting(string name, NamedWaitHandleOptions options) => throw Named(name);

    public static bool TryOpenExisting(string name, out Semaphore? result) => throw Named(name);

    public static bool TryOpenExisting(string name, NamedWaitHandleOptions options, out Semaphore? result) =>
        throw Named(name);

    public int Release() => Release(1);

    public int Release(int releaseCount)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(releaseCount);
        SafeWaitHandle handle = SafeWaitHandle;
        ObjectDisposedException.ThrowIf(handle.IsClosed, this);
        int previous = WaitObjects.ReleaseSemaphore(handle.DangerousGetHandle(), releaseCount);
        if (previous < 0)
        {
            throw new SemaphoreFullException();
        }
        return previous;
    }

    private static void Validate(int initialCount, int maximumCount)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(initialCount);
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maximumCount);
        if (initialCount > maximumCount)
        {
            throw new ArgumentException(
                "The initial count for the semaphore must be greater than or equal to zero and less than the maximum count.");
        }
    }

    // Runs before the handle is created, so a named request allocates nothing. The counts are
    // checked first, as CoreLib reports a bad count ahead of the unsupported name.
    private static int Unnamed(int initialCount, int maximumCount, string? name)
    {
        Validate(initialCount, maximumCount);
        if (name != null)
        {
            throw new PlatformNotSupportedException(WaitObjects.NamedNotSupported);
        }
        return initialCount;
    }

    private static Exception Named(string name)
    {
        ArgumentException.ThrowIfNullOrEmpty(name);
        return new PlatformNotSupportedException(WaitObjects.NamedNotSupported);
    }
}
