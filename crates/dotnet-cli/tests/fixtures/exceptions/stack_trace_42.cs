using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;

// StackTrace and StackFrame over the running thread.
static class Program
{
    const MethodImplOptions Kept = MethodImplOptions.NoInlining | MethodImplOptions.NoOptimization;

    [MethodImpl(Kept)] static StackTrace Trace() => new StackTrace();
    [MethodImpl(Kept)] static StackTrace Trace(int skip) => new StackTrace(skip);
    [MethodImpl(Kept)] static StackTrace Trace(int skip, bool files) => new StackTrace(skip, files);
    [MethodImpl(Kept)] static StackFrame Frame() => new StackFrame();
    [MethodImpl(Kept)] static StackFrame Frame(int skip) => new StackFrame(skip);
    [MethodImpl(Kept)] static StackFrame Frame(int skip, bool files) => new StackFrame(skip, files);
    [MethodImpl(Kept)] static int Line([CallerLineNumber] int line = 0) => line;

    class Generic<T>
    {
        [MethodImpl(Kept)]
        internal static StackTrace Method<U>(T first, U second) => new StackTrace();
    }

    static bool Throws<T>(Action action) where T : Exception
    {
        try { action(); return false; }
        catch (T) { return true; }
    }

    static string Names(StackTrace trace, int count) =>
        string.Join(",", trace.GetFrames().Take(count).Select(frame => frame.GetMethod().Name));

    [MethodImpl(Kept)]
    static int Main()
    {
        StackTrace trace = Trace();
        if (Names(trace, 2) != "Trace,Main") return 1;
        if (trace.FrameCount != trace.GetFrames().Length) return 2;
        if (trace.GetFrame(trace.FrameCount - 1).GetMethod().Name != "Main") return 3;
        if (trace.GetFrame(-1) != null || trace.GetFrame(trace.FrameCount) != null) return 4;
        if (trace.GetFrame(0).GetILOffset() < 0 || trace.GetFrame(0).GetFileName() != null) return 5;
        MethodInfo expected = typeof(Program).GetMethod(
            "Trace", BindingFlags.NonPublic | BindingFlags.Static, Type.EmptyTypes);
        if (trace.GetFrame(0).GetMethod() != expected) return 6;

        if (Names(Trace(1), 1) != "Main") return 10;
        if (Trace(10_000).FrameCount != 0) return 11;
        if (!Throws<ArgumentOutOfRangeException>(() => Trace(-1))) return 12;

        if (Frame().GetMethod().Name != "Frame" || Frame(1).GetMethod().Name != "Main") return 20;
        StackFrame none = Frame(10_000);
        if (none.GetMethod() != null || none.GetILOffset() != StackFrame.OFFSET_UNKNOWN) return 21;
        var named = new StackFrame("a.cs", 12, 3);
        if (named.GetMethod().Name != "Main" || named.GetFileName() != "a.cs"
            || named.GetFileLineNumber() != 12 || named.GetFileColumnNumber() != 3) return 22;
        var single = new StackTrace(named);
        if (single.FrameCount != 1 || single.GetFrame(0) != named) return 23;
        if (new StackTrace(new[] { named, none }).GetFrame(1) != none) return 24;

        StackTrace generic = Generic<string>.Method("", 1.5);
        MethodBase open = generic.GetFrame(0).GetMethod();
        if (!open.IsGenericMethodDefinition || !open.DeclaringType.IsGenericTypeDefinition) return 30;
        string[] lines = generic.ToString().Split(Environment.NewLine);
        if (lines[0] != "   at Program.Generic`1.Method[U](T first, U second)"
            || lines[1] != "   at Program.Main()") return 31;
        lines = Environment.StackTrace.Split(Environment.NewLine);
        if (!lines[0].StartsWith("   at System.Environment.get_StackTrace()")
            || !lines[1].StartsWith("   at Program.Main()")) return 32;

        int line = Line(); StackFrame here = Frame(1, true);
        if (here.GetFileLineNumber() != line || here.GetFileColumnNumber() == 0) return 40;
        if (Path.GetExtension(here.GetFileName()) != ".cs") return 41;
        line = Line(); trace = Trace(1, true);
        if (trace.GetFrame(0).GetFileLineNumber() != line) return 42 + 1;
        if (!trace.ToString().Contains(".cs:line " + line)) return 44;
        return 42;
    }
}
