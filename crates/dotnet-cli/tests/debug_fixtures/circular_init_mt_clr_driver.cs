using System.Reflection;

if (args.Length != 1)
{
    Console.Error.WriteLine("expected the circular-initialization fixture assembly path");
    return 2;
}

var fixturePath = Path.GetFullPath(args[0]);
var fixture = Assembly.LoadFile(fixturePath);
var entryPoint = fixture.EntryPoint;
if (entryPoint is null)
{
    Console.Error.WriteLine("fixture entry point was not found");
    return 2;
}

var results = new int[2];
var threads = Enumerable.Range(0, results.Length)
    .Select(index => new Thread(() =>
    {
        results[index] = (int)entryPoint.Invoke(null, null)!;
    }))
    .ToArray();

foreach (var thread in threads)
{
    thread.Start();
}
foreach (var thread in threads)
{
    thread.Join();
}

Console.WriteLine(string.Join(",", results));
return results.All(result => result == 42) ? 42 : 1;
