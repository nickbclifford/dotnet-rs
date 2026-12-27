using System;
using System.Threading;

// Interlocked.Exchange<T> and CompareExchange<T> on enums of each underlying size, and the
// CancellationTokenSource path that first reached the generic Exchange with an enum.
public class Program {
    enum Small : byte { A = 1, B = 2, C = 3 }
    enum Medium : short { A = -1, B = 2, C = 300 }
    enum Plain { A = 1, B = 2, C = 3 }
    enum Wide : long { A = 1, B = long.MinValue, C = 3 }

    static Plain shared = Plain.A;

    public static int Main() {
        Small small = Small.A;
        if (Interlocked.Exchange(ref small, Small.B) != Small.A || small != Small.B) return 1;
        if (Interlocked.CompareExchange(ref small, Small.C, Small.A) != Small.B || small != Small.B) return 2;
        if (Interlocked.CompareExchange(ref small, Small.C, Small.B) != Small.B || small != Small.C) return 3;

        Medium medium = Medium.A;
        if (Interlocked.Exchange(ref medium, Medium.C) != Medium.A || medium != Medium.C) return 4;
        if (Interlocked.CompareExchange(ref medium, Medium.B, Medium.C) != Medium.C || medium != Medium.B) return 5;

        if (Interlocked.Exchange(ref shared, Plain.B) != Plain.A || shared != Plain.B) return 6;
        if (Interlocked.CompareExchange(ref shared, Plain.C, Plain.B) != Plain.B || shared != Plain.C) return 7;

        Wide wide = Wide.A;
        if (Interlocked.Exchange(ref wide, Wide.B) != Wide.A || wide != Wide.B) return 8;
        if (Interlocked.CompareExchange(ref wide, Wide.C, Wide.B) != Wide.B || wide != Wide.C) return 9;

        var source = new CancellationTokenSource();
        if (source.IsCancellationRequested) return 10;
        source.Cancel();
        if (!source.Token.IsCancellationRequested) return 11;

        return 42;
    }
}
