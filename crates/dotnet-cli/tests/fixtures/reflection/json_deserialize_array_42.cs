using System; using System.Text.Json;
class P { static int Main(){ var a = JsonSerializer.Deserialize<double[]>("[1.5,2.5]"); Console.WriteLine(a.Length + " " + a[1]); return 42; } }
