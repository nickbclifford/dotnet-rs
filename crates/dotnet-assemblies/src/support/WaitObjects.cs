using System.Runtime.CompilerServices;

namespace DotnetRs;

// VM-owned mutexes and semaphores. A handle is waited on through WaitHandle like an event's.
internal static class WaitObjects
{
    internal const string NamedNotSupported =
        "The named version of this synchronization primitive is not supported on this platform.";

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern nint CreateMutex(bool initiallyOwned);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern nint CreateSemaphore(int initialCount, int maximumCount);

    // False when the calling thread does not own the mutex.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern bool ReleaseMutex(nint handle);

    // The previous count, or -1 when the release would exceed the maximum.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern int ReleaseSemaphore(nint handle, int releaseCount);
}
