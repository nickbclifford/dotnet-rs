using System;
using System.Diagnostics;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Runtime.ExceptionServices;

// The frames StackTrace reports for an exception, and what else reads them.
static class Program
{
    const MethodImplOptions Kept = MethodImplOptions.NoInlining | MethodImplOptions.NoOptimization;

    [MethodImpl(Kept)] static void Thrower() => throw new InvalidOperationException();
    [MethodImpl(Kept)] static void Middle() => Thrower();

    [MethodImpl(Kept)]
    static Exception Catch(Action action)
    {
        try { action(); return null; }
        catch (Exception exception) { return exception; }
    }

    [MethodImpl(Kept)]
    static void Rethrow()
    {
        try { Middle(); }
        catch { throw; }
    }

    [MethodImpl(Kept)]
    static void ThrowAgain()
    {
        try { Middle(); }
        catch (Exception exception) { throw exception; }
    }

    static bool Rejects()
    {
        Catch(Middle);
        return false;
    }

    [MethodImpl(Kept)]
    static void Filtered()
    {
        try { Middle(); }
        catch (Exception) when (Rejects()) { }
    }

    [MethodImpl(Kept)]
    static void Cleanup()
    {
        try { Middle(); }
        finally { Catch(Middle); }
    }

    static ExceptionDispatchInfo s_captured;

    [MethodImpl(Kept)] static void Dispatch() => s_captured.Throw();
    [MethodImpl(Kept)] static void Divide() { int zero = 0; zero = 1 / zero; }

    static string Names(Exception exception, int skip = 0) =>
        string.Join(",", new StackTrace(exception, skip).GetFrames().Select(frame => frame.GetMethod().Name));

    static int Main()
    {
        Exception thrown = Catch(Middle);
        if (Names(thrown) != "Thrower,Middle,Catch") return 1;
        if (Names(thrown, 1) != "Middle,Catch") return 2;
        if (new StackTrace(thrown, 100).FrameCount != 0) return 3;
        if (new StackTrace(new Exception()).FrameCount != 0) return 4;
        if (Catch(() => new StackTrace(thrown, -1)) is not ArgumentOutOfRangeException) return 5;
        if (Catch(() => new StackTrace((Exception)null)) is not ArgumentNullException) return 6;
        if (new StackTrace(thrown).ToString() != string.Join(Environment.NewLine,
            "   at Program.Thrower()", "   at Program.Middle()", "   at Program.Catch(Action action)", ""))
            return 7;

        if (Names(Catch(Rethrow)) != "Thrower,Middle,Rethrow,Catch") return 10;
        if (Names(Catch(ThrowAgain)) != "ThrowAgain,Catch") return 11;
        if (Names(Catch(Filtered)) != "Thrower,Middle,Filtered,Catch") return 12;
        if (Names(Catch(Cleanup)) != "Thrower,Middle,Cleanup,Catch") return 13;
        if (Names(Catch(Divide)) != "Divide,Catch") return 14;

        // A captured exception continues from the frames it had, however often it is thrown.
        s_captured = ExceptionDispatchInfo.Capture(thrown);
        const string dispatched = "Thrower,Middle,Catch,Throw,Dispatch,Catch";
        if (Names(Catch(Dispatch)) != dispatched || Names(Catch(Dispatch)) != dispatched) return 20;
        string[] lines = new StackTrace(thrown).ToString().Split(Environment.NewLine);
        if (lines[3] != "--- End of stack trace from previous location ---") return 21;

        if (thrown.TargetSite.Name != "Thrower" || new Exception().TargetSite != null) return 30;
        if (thrown.Source != typeof(Program).Assembly.GetName().Name) return 31;
        if (new Exception().Source != null) return 32;
        return 42;
    }
}
