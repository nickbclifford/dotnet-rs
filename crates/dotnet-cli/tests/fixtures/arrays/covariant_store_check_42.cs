using System; using System.Collections.Generic;
interface I {} class A : I {} class B : A {} struct V : I, IComparable { public int CompareTo(object o) => 0; }
enum E { X }
class P {
 static string Try(Action a) { try { a(); return "ok"; } catch (Exception e) { return e.GetType().Name; } }
 static void Store<T>(T[] arr, T v) { arr[0] = v; }
 static int Main(){
 object[] os = new string[1];
 Console.WriteLine(Try(() => os[0] = 1)); Console.WriteLine(Try(() => os[0] = "s")); Console.WriteLine(Try(() => os[0] = null));
 Console.WriteLine(Try(() => os[5] = 1));
 A[] aa = new B[1]; Console.WriteLine(Try(() => aa[0] = new A())); Console.WriteLine(Try(() => aa[0] = new B()));
 I[] ia = new A[1]; Console.WriteLine(Try(() => ia[0] = new V())); Console.WriteLine(Try(() => ia[0] = new B()));
 I[] ii = new I[2]; Console.WriteLine(Try(() => { ii[0] = new V(); ii[1] = new A(); }));
 IComparable[] ic = new IComparable[4]; Console.WriteLine(Try(() => { ic[0] = 1; ic[1] = "s"; ic[2] = new V(); ic[3] = E.X; }));
 Enum[] en = new Enum[1]; ValueType[] vt = new ValueType[2]; Console.WriteLine(Try(() => { en[0] = E.X; vt[0] = 1; vt[1] = E.X; }));
 Delegate[] ds = new Delegate[1]; Console.WriteLine(Try(() => ds[0] = new Action(() => {})));
 Array[] arrs = new Array[1]; object[][] jag = new string[1][]; IEnumerable<object>[] ie = new IEnumerable<object>[2]; IList<int>[] il = new IList<int>[1];
 Console.WriteLine(Try(() => { arrs[0] = new int[1]; jag[0] = new string[1]; ie[0] = new string[1]; ie[1] = new List<string>(); il[0] = new int[2]; }));
 Console.WriteLine(Try(() => jag[0] = new object[1]));
 Console.WriteLine(Try(() => Store<object>(new string[1], 5))); Console.WriteLine(Try(() => Store<A>(new B[1], new B()))); Console.WriteLine(Try(() => Store<A>(new B[1], new A())));
 Func<object>[] fs = new Func<object>[1]; Console.WriteLine(Try(() => fs[0] = new Func<string>(() => "")));
 Exception[] ex = new ArgumentException[1]; Console.WriteLine(Try(() => ex[0] = new ArgumentNullException())); Console.WriteLine(Try(() => ex[0] = new Exception()));
 Type[] ts = new Type[1]; Console.WriteLine(Try(() => ts[0] = typeof(int)));
 int?[] ni = new int?[1]; ni[0] = 3; object[] boxed = new object[1]; boxed[0] = 3; Console.WriteLine(ni[0] + " " + boxed[0]);
 return 42; } }
