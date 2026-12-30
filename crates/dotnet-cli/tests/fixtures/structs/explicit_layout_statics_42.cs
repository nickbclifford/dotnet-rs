using System;
using System.Runtime.InteropServices;

// A static field has no offset, also in a type whose instances have explicit layout.
[StructLayout(LayoutKind.Explicit, Size = 16)]
struct Header {
    public static int Count;
    public static readonly string Name = "header";
    [FieldOffset(0)] public byte First;
    [FieldOffset(8)] public long Second;
}

[StructLayout(LayoutKind.Explicit)]
class Node {
    public static Node Last;
    [FieldOffset(0)] public int Value;
    public Node(int value) { Value = value; Last = this; }
}

public class Program {
    public static int Main() {
        var header = new Header { First = 3, Second = 30 };
        Header.Count += 2;
        new Node(7);
        if (Marshal.SizeOf<Header>() != 16) return 1;
        if (Header.Name.Length != 6) return 2;
        return header.First + (int)header.Second + Header.Count + Node.Last.Value;
    }
}
