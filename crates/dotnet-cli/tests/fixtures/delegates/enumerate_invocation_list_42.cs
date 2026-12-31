// Delegate.EnumerateInvocationList yields the entries of a delegate in order, one entry for a
// delegate with a single target, and none for null.
using System;

public class Program
{
    static int log;

    static void One() => log = log * 10 + 1;
    static void Two() => log = log * 10 + 2;

    public static int Main()
    {
        Action combined = One;
        combined += Two;
        combined += One;

        int count = 0;
        foreach (Action entry in Delegate.EnumerateInvocationList(combined))
        {
            entry();
            count++;
        }
        if (count != 3 || log != 121) return 1;

        count = 0;
        Action single = Two;
        foreach (Action entry in Delegate.EnumerateInvocationList(single))
        {
            if (!ReferenceEquals(entry, single)) return 2;
            count++;
        }
        if (count != 1) return 3;

        foreach (Action entry in Delegate.EnumerateInvocationList<Action>(null))
        {
            return 4;
        }

        Func<int, int> twice = x => x * 2;
        int sum = 0;
        foreach (Func<int, int> entry in Delegate.EnumerateInvocationList(twice + (x => x + 1)))
        {
            sum += entry(10);
        }
        return sum == 31 ? 42 : 5;
    }
}
