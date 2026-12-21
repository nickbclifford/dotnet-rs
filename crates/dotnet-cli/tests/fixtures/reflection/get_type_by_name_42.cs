using System; using System.Collections.Generic;
namespace N { class Outer { public class Inner {} } struct S {} class G<T> {} }
class P { static int Main(){
  var a = typeof(P).Assembly;
  Console.WriteLine(Type.GetType("P") == typeof(P));
  Console.WriteLine(a.GetType("P") == typeof(P));
  Console.WriteLine(Type.GetType("N.Outer+Inner") == typeof(N.Outer.Inner));
  Console.WriteLine(a.GetType("N.Outer+Inner") == typeof(N.Outer.Inner));
  Console.WriteLine(Type.GetType("N.S[]") == typeof(N.S[]));
  Console.WriteLine(Type.GetType("N.G`1[[System.Int32]]") == typeof(N.G<int>));
  Console.WriteLine(Type.GetType("System.String") == typeof(string));
  Console.WriteLine(a.GetType("System.String") == null);
  Console.WriteLine(Type.GetType("Nope") == null);
  Console.WriteLine(a.GetType("Nope", false) == null);
  Console.WriteLine(Type.GetType("System.Uri, System.Private.Uri") == typeof(Uri));
  Console.WriteLine(Type.GetType("System.Collections.Generic.List`1[[System.String]]") == typeof(List<string>));
  try { Type.GetType("Nope", true); Console.WriteLine("no throw"); } catch (TypeLoadException) { Console.WriteLine("TLE"); }
  try { a.GetType("Nope", true); Console.WriteLine("no throw"); } catch (TypeLoadException) { Console.WriteLine("TLE"); }
  try { Type.GetType(null); Console.WriteLine("no throw"); } catch (ArgumentNullException) { Console.WriteLine("ANE"); }
  return 42; } }
