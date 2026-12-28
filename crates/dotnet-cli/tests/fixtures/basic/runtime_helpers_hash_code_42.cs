using System;
using System.Runtime.CompilerServices;

// RuntimeHelpers.GetHashCode is the identity hash whatever the type overrides.
static class Program
{
    sealed class Fixed
    {
        public override int GetHashCode() => 7;
        public override bool Equals(object other) => other is Fixed;
    }

    static int Main()
    {
        if (RuntimeHelpers.GetHashCode(null) != 0) return 1;
        var plain = new object();
        int hash = RuntimeHelpers.GetHashCode(plain);
        if (hash != plain.GetHashCode()) return 2;
        GC.Collect();
        if (hash != RuntimeHelpers.GetHashCode(plain)) return 3;

        var one = new Fixed();
        var two = new Fixed();
        if (one.GetHashCode() != two.GetHashCode()) return 4;
        if (RuntimeHelpers.GetHashCode(one) == RuntimeHelpers.GetHashCode(two)) return 5;

        // Callers index buckets with the hash, so it is never zero or negative.
        var objects = new object[1000];
        for (int i = 0; i < objects.Length; i++)
        {
            objects[i] = new object();
            if (RuntimeHelpers.GetHashCode(objects[i]) <= 0) return 6;
        }
        GC.KeepAlive(objects);

        Func<object, int> bound = RuntimeHelpers.GetHashCode;
        if (bound(plain) != hash) return 7;
        return 42;
    }
}
