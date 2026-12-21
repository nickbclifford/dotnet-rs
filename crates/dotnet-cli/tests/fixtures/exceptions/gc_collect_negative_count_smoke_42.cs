using System;

// GC.Collect validates its arguments in CoreLib before reaching the runtime.
public class Program {
    public static int Main() {
        try {
            GC.Collect(-1);
            Console.WriteLine("no throw");
        } catch (ArgumentOutOfRangeException) {
            Console.WriteLine("threw");
        }
        Console.WriteLine(GC.MaxGeneration);
        GC.Collect();
        GC.Collect(0);
        GC.Collect(2, GCCollectionMode.Forced);
        return 42;
    }
}
