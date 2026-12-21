using System;
enum E { X }
class P {
 static string Try(Action a) { try { a(); return "ok"; } catch (Exception e) { return e.GetType().Name; } }
 static int Main(){
 Enum[] en = new Enum[1]; ValueType[] vt = new ValueType[2];
 Console.WriteLine(Try(() => en[0] = E.X)); Console.WriteLine(Try(() => vt[0] = 1)); Console.WriteLine(Try(() => vt[1] = E.X));
 return 42; } }
