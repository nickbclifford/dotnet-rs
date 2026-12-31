// AppDomain.UnhandledException is not raised for an exception that leaves a method the runtime
// called (through reflection, a type initializer, a constructor, a delegate) and that the
// program then catches.
using System;
using System.Reflection;

public class Program
{
    static int raised;

    class BadInitializer
    {
        public static int Value = 1;
        static BadInitializer() { throw new InvalidOperationException("initializer"); }
    }

    class BadConstructor
    {
        public BadConstructor() { throw new Exception("constructor"); }
    }

    public static void Thrower() => throw new ArgumentException("inner");

    public static int Main()
    {
        AppDomain.CurrentDomain.UnhandledException += (_, _) => raised++;
        int caught = 0;

        try { typeof(Program).GetMethod("Thrower")!.Invoke(null, null); }
        catch (TargetInvocationException e) when (e.InnerException is ArgumentException) { caught++; }

        try { _ = BadInitializer.Value; }
        catch (TypeInitializationException) { caught++; }

        try { Activator.CreateInstance(typeof(BadConstructor)); }
        catch (TargetInvocationException) { caught++; }

        Action action = Thrower;
        try { action.DynamicInvoke(); }
        catch (TargetInvocationException) { caught++; }

        try { _ = new Lazy<int>(() => { Thrower(); return 1; }).Value; }
        catch (ArgumentException) { caught++; }

        return caught == 5 && raised == 0 ? 42 : 1;
    }
}
