using System;

// A freshly allocated string owns its characters: filling one through a span or a pinned
// pointer must not change another string that started with the same content.
static unsafe class Program
{
    static int Main()
    {
        string inner = "";
        string outer = string.Create(4, 0, (span, _) =>
        {
            inner = string.Create(4, 0, static (nested, _) => nested.Fill('b'));
            span.Fill('a');
        });
        Console.WriteLine(outer + " " + inner);

        string first = new string('\0', 6);
        string second = new string('\0', 6);
        fixed (char* p = first)
            for (int i = 0; i < 6; i++) p[i] = (char)('0' + i);
        Console.WriteLine(first + " " + (second == new string('\0', 6)));

        return outer == "aaaa" && inner == "bbbb" && first == "012345" && second[0] == '\0' ? 42 : 1;
    }
}
