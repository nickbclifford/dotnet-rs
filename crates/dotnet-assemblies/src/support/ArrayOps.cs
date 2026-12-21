using System.Runtime.CompilerServices;

namespace DotnetRs;

public static class ArrayOps
{
    // Copies the range bytewise when both arrays hold the same primitive representation, which
    // covers an enum array and its underlying type. Returns false when the elements need
    // per-element conversion or are references.
    [MethodImpl(MethodImplOptions.InternalCall)]
    public static extern bool TryBlit(object source, int sourceIndex, object destination, int destinationIndex, int length);
}
