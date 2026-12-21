using System; using System.Collections.Generic;
class P { static int Main(){ var d = new Dictionary<string,int>(); d["ab"]=1; var l = d.GetAlternateLookup<ReadOnlySpan<char>>(); Console.WriteLine(l["ab".AsSpan()]); return 42; } }
