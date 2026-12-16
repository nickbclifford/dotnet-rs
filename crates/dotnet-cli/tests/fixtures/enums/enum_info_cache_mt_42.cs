using System;
using System.Threading;

public static class Program
{
    [Flags]
    private enum Mode : ushort { None = 0, Read = 1, Write = 8 }

    public static int Main()
    {
        _ = Enum.GetValues<Mode>();
        bool firstOk = false;
        bool secondOk = false;
        var first = new Thread(() =>
        {
            _ = Enum.GetValues<Mode>();
            firstOk = string.Join(',', Enum.GetNames<Mode>()) == "None,Read,Write"
                && (Mode.Read | Mode.Write).ToString("G") == "Read, Write";
        });
        var second = new Thread(() =>
        {
            _ = Enum.GetValues<Mode>();
            secondOk = string.Join(',', Enum.GetNames<Mode>()) == "None,Read,Write"
                && Enum.Parse<Mode>("Read, Write") == (Mode.Read | Mode.Write);
        });
        first.Start();
        second.Start();
        first.Join();
        second.Join();
        return firstOk && secondOk && string.Join(',', Enum.GetNames<Mode>()) == "None,Read,Write" ? 42 : 1;
    }
}
