using System.Threading;

public class Shared {
    public volatile int Flag;
    public int Data;
    // Read and written only through Volatile.Read and Volatile.Write on a ref.
    public int IndirectFlag;
    public int IndirectData;
}

public class Program {
    private static int NextRole;
    public static volatile int ReaderReady = 0;
    public static volatile int Flag = 0;
    public static int Data = 0;
    private static readonly Shared Instance = new Shared();
    private static readonly int[] Cells = new int[2];

    public static int Main() {
        int role = Interlocked.Increment(ref NextRole);
        if (role == 1) {
            for (int spin = 0; spin < 100000 && ReaderReady != 1; spin++) Thread.Yield();
            if (ReaderReady != 1) return 1;
            Data = 42;
            Flag = 1;
            Instance.Data = 42;
            Instance.Flag = 1;
            Instance.IndirectData = 42;
            Volatile.Write(ref Instance.IndirectFlag, 1);
            Cells[1] = 42;
            Volatile.Write(ref Cells[0], 1);
        } else if (role == 2) {
            ReaderReady = 1;
            for (int spin = 0; spin < 100000 && Flag != 1; spin++) Thread.Yield();
            if (Flag != 1) return 2;
            if (Data != 42) return 3;
            for (int spin = 0; spin < 100000 && Instance.Flag != 1; spin++) Thread.Yield();
            if (Instance.Flag != 1) return 4;
            if (Instance.Data != 42) return 5;
            for (int spin = 0; spin < 100000 && Volatile.Read(ref Instance.IndirectFlag) != 1; spin++) Thread.Yield();
            if (Volatile.Read(ref Instance.IndirectFlag) != 1) return 6;
            if (Instance.IndirectData != 42) return 7;
            for (int spin = 0; spin < 100000 && Volatile.Read(ref Cells[0]) != 1; spin++) Thread.Yield();
            if (Volatile.Read(ref Cells[0]) != 1) return 8;
            if (Cells[1] != 42) return 9;
        } else {
            return 10;
        }
        return 42;
    }
}
