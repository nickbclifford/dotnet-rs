using System.Diagnostics;
using System.Reflection;
using System.Runtime.CompilerServices;

namespace DotnetRs;

// What CoreLib's StackTrace and StackFrame constructors read a stack through.
[Stub(InPlaceOf = "System.Diagnostics.StackFrameHelper")]
internal sealed class StackFrameHelper
{
    private object? _frames;
    private int _count;
    private SourceLocation[]? _locations;

    // Reads the frames `exception` passed through, or those of the calling thread if it is null.
    internal void InitializeSourceInfo(bool fNeedFileInfo, Exception? exception)
    {
        _frames = exception == null ? StackFrames.OfCaller() : StackFrames.OfException(exception);
        if (_frames == null) return;
        _count = CountWithoutTrailingSupport(_frames);
        if (fNeedFileInfo) _locations = SourceLocation.Find(_frames);
    }

    // The trace of an exception that faulted a runtime-async method's task ends in the activation
    // that caught it. CoreLib prints the last frame of a trace even if it is StackTraceHidden, so
    // hidden support frames at the end are left out of the count.
    private static int CountWithoutTrailingSupport(object frames)
    {
        var count = StackFrames.Count(frames);
        while (count > 0 && IsHiddenSupport(StackFrames.Method(frames, count - 1).DeclaringType))
            count--;
        return count;
    }

    private static bool IsHiddenSupport(Type? type) =>
        type != null && type.Assembly == typeof(StackFrameHelper).Assembly
            && type.IsDefined(typeof(StackTraceHiddenAttribute), inherit: false);

    public int GetNumberOfFrames() => _count;

    public MethodBase? GetMethodBase(int i) => StackFrames.Method(_frames!, i);

    // The offset in the method's native code, which it does not have.
    public int GetOffset(int i) => System.Diagnostics.StackFrame.OFFSET_UNKNOWN;

    public int GetILOffset(int i) => StackFrames.ILOffset(_frames!, i);

    public string? GetFilename(int i) => _locations?[i].File;

    public int GetLineNumber(int i) => _locations == null ? 0 : _locations[i].Line;

    public int GetColumnNumber(int i) => _locations == null ? 0 : _locations[i].Column;

    public bool IsLastFrameFromForeignExceptionStackTrace(int i) =>
        StackFrames.EndsCapturedTrace(_frames!, i);
}

internal static class StackFrames
{
    // The calling thread's frames below the method that calls this.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object OfCaller();

    // Null if the exception was never thrown.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern object? OfException(Exception exception);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern int Count(object frames);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern MethodBase Method(object frames, int index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern int ILOffset(object frames, int index);

    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern bool EndsCapturedTrace(object frames, int index);

    // The method's MethodDef token, or 0 if its assembly was not read from a file.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern int MethodToken(object frames, int index);

    // The file the method's assembly was read from.
    [MethodImpl(MethodImplOptions.InternalCall)]
    internal static extern string? AssemblyPath(object frames, int index);
}

// Where a frame's instruction is in the source, from the assembly's portable PDB.
internal struct SourceLocation
{
    internal string? File;
    internal int Line;
    internal int Column;

    private static object? s_symbols;
    private static System.Reflection.MethodInfo? s_getSourceLineInfo;

    // Reading symbols can itself throw and ask for a trace with source information.
    [ThreadStatic]
    private static bool t_reading;

    // As on the CLR, a trace without symbols is still a trace: no failure to read them escapes.
    internal static SourceLocation[]? Find(object frames)
    {
        if (t_reading) return null;
        var locations = new SourceLocation[StackFrames.Count(frames)];
        t_reading = true;
        try
        {
            Load();
            for (int i = 0; i < locations.Length; i++) locations[i] = Of(frames, i);
        }
        catch
        {
        }
        finally
        {
            t_reading = false;
        }
        return locations;
    }

    private static void Load()
    {
        if (s_getSourceLineInfo != null) return;
        Type type = Type.GetType(
            "System.Diagnostics.StackTraceSymbols, System.Diagnostics.StackTrace", throwOnError: true)!;
        s_symbols = Activator.CreateInstance(type, nonPublic: true);
        s_getSourceLineInfo = type.GetMethod(
            "GetSourceLineInfo", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
    }

    private static SourceLocation Of(object frames, int index)
    {
        int token = StackFrames.MethodToken(frames, index);
        int offset = StackFrames.ILOffset(frames, index);
        if (token == 0 || offset < 0) return default;
        object?[] arguments =
        [
            StackFrames.Method(frames, index).Module.Assembly, StackFrames.AssemblyPath(frames, index),
            (nint)0, 0, false, (nint)0, 0, token, offset,
            null, 0, 0,
        ];
        s_getSourceLineInfo!.Invoke(s_symbols, arguments);
        return new SourceLocation
        {
            File = (string?)arguments[9],
            Line = (int)arguments[10]!,
            Column = (int)arguments[11]!,
        };
    }
}
