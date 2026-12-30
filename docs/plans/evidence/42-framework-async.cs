// Programs over framework async methods, for counting the invocations of runtime-async methods.
// CASE selects one and N how often it runs (default 1). Each run prints a line that is the same
// under dotnet 11.0.1 and the VM.
using System;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using System.Xml;
using System.Xml.Linq;

static class P
{
    static MemoryStream Xml(int items)
    {
        var text = new StringBuilder("<?xml version=\"1.0\"?><items>");
        for (int i = 0; i < items; i++)
            text.Append($"<item id=\"{i}\"><name>name {i}</name><!-- c --><v>{i * 7}</v></item>");
        return new MemoryStream(Encoding.UTF8.GetBytes(text.Append("</items>").ToString()));
    }

    static async Task XmlRead()
    {
        using var reader = XmlReader.Create(Xml(100), new XmlReaderSettings { Async = true });
        int length = 0;
        while (await reader.ReadAsync())
            if (reader.NodeType == XmlNodeType.Text) length += (await reader.GetValueAsync()).Length;
        Console.WriteLine(length);
    }

    static async Task XmlWrite()
    {
        var output = new MemoryStream();
        using (var writer = XmlWriter.Create(output, new XmlWriterSettings { Async = true, Indent = true }))
        {
            await writer.WriteStartDocumentAsync();
            await writer.WriteStartElementAsync(null, "items", null);
            for (int i = 0; i < 100; i++)
            {
                await writer.WriteStartElementAsync(null, "item", null);
                await writer.WriteAttributeStringAsync(null, "id", null, i.ToString());
                await writer.WriteElementStringAsync(null, "name", null, "n" + i);
                await writer.WriteEndElementAsync();
            }
            await writer.WriteEndElementAsync();
            await writer.FlushAsync();
        }
        Console.WriteLine(output.Length);
    }

    static async Task XLinq()
    {
        var document = await XDocument.LoadAsync(Xml(100), LoadOptions.None, default);
        var output = new MemoryStream();
        await document.SaveAsync(output, SaveOptions.None, default);
        Console.WriteLine(document.Root.Elements().Count() + " " + output.Length);
    }

    static async Task GZip()
    {
        var packed = new MemoryStream();
        await using (var gzip = new GZipStream(packed, CompressionLevel.Fastest, true))
            for (int i = 0; i < 50; i++) await gzip.WriteAsync(new byte[4000]);
        packed.Position = 0;
        var output = new MemoryStream();
        await using (var gzip = new GZipStream(packed, CompressionMode.Decompress))
            await gzip.CopyToAsync(output);
        Console.WriteLine(output.Length);
    }

    static async Task Zip()
    {
        var archive = new MemoryStream();
        await using (var zip = await ZipArchive.CreateAsync(archive, ZipArchiveMode.Create, true, null))
            for (int i = 0; i < 20; i++)
            {
                await using var entry = await zip.CreateEntry("e" + i).OpenAsync();
                await entry.WriteAsync(new byte[2000]);
            }
        archive.Position = 0;
        long length = 0;
        await using (var zip = await ZipArchive.CreateAsync(archive, ZipArchiveMode.Read, true, null))
            foreach (var item in zip.Entries)
            {
                await using var entry = await item.OpenAsync();
                var output = new MemoryStream();
                await entry.CopyToAsync(output);
                length += output.Length;
            }
        Console.WriteLine(length);
    }

    static async Task Text()
    {
        var stream = new MemoryStream();
        await using (var writer = new StreamWriter(stream, Encoding.UTF8, 256, true))
            for (int i = 0; i < 200; i++) await writer.WriteLineAsync("line number " + i);
        stream.Position = 0;
        using var reader = new StreamReader(stream, Encoding.UTF8, true, 256);
        int length = 0;
        while (await reader.ReadLineAsync() is string line) length += line.Length;
        Console.WriteLine(length);
    }

    static async Task Files()
    {
        string path = Path.GetTempFileName();
        try
        {
            await File.WriteAllLinesAsync(path, Enumerable.Range(0, 300).Select(i => "file line " + i));
            string[] lines = await File.ReadAllLinesAsync(path);
            await File.AppendAllTextAsync(path, "x");
            string text = await File.ReadAllTextAsync(path);
            byte[] bytes = await File.ReadAllBytesAsync(path);
            await using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 512, true);
            using var reader = new StreamReader(file, Encoding.UTF8, true, 512);
            int read = 0, enumerated = 0;
            while (await reader.ReadLineAsync() != null) read++;
            await foreach (string line in File.ReadLinesAsync(path)) enumerated++;
            Console.WriteLine($"{lines.Length} {text.Length} {bytes.Length} {read} {enumerated}");
        }
        finally { File.Delete(path); }
    }

    static async Task Semaphore()
    {
        var semaphore = new SemaphoreSlim(1);
        int count = 0;
        async Task Work()
        {
            for (int i = 0; i < 25; i++)
            {
                await semaphore.WaitAsync();
                try
                {
                    int value = count;
                    if (i % 5 == 0) await Task.Yield();
                    count = value + 1;
                }
                finally { semaphore.Release(); }
            }
        }
        await Task.WhenAll(Enumerable.Range(0, 8).Select(_ => Work()));
        Console.WriteLine(count);
    }

    static async Task ParallelForEach()
    {
        int sum = 0;
        await Parallel.ForEachAsync(Enumerable.Range(0, 100), new ParallelOptions { MaxDegreeOfParallelism = 4 },
            async (i, token) =>
            {
                if (i % 10 == 0) await Task.Yield();
                Interlocked.Add(ref sum, i);
            });
        Console.WriteLine(sum);
    }

    static async Task Json()
    {
        var stream = new MemoryStream();
        await JsonSerializer.SerializeAsync(stream, Enumerable.Range(0, 200).ToArray());
        stream.Position = 0;
        Console.WriteLine((await JsonSerializer.DeserializeAsync<int[]>(stream)).Sum());
    }

    static async Task Sockets()
    {
        var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        var server = Task.Run(async () =>
        {
            using var connection = await listener.AcceptTcpClientAsync();
            var stream = connection.GetStream();
            var buffer = new byte[100];
            int read;
            while ((read = await stream.ReadAsync(buffer)) > 0) await stream.WriteAsync(buffer.AsMemory(0, read));
        });
        using (var client = new TcpClient())
        {
            await client.ConnectAsync(IPAddress.Loopback, ((IPEndPoint)listener.LocalEndpoint).Port);
            var stream = client.GetStream();
            var buffer = new byte[100];
            int total = 0;
            for (int i = 0; i < 50; i++)
            {
                await stream.WriteAsync(new byte[100]);
                await stream.ReadExactlyAsync(buffer);
                total += buffer.Length;
            }
            Console.WriteLine(total);
        }
        await server;
        listener.Stop();
    }

    static async Task Http()
    {
        var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        int port = ((IPEndPoint)listener.LocalEndpoint).Port;
        byte[] response = Encoding.ASCII.GetBytes("HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n" + new string('a', 1000));
        var server = Task.Run(async () =>
        {
            using var connection = await listener.AcceptTcpClientAsync();
            using var stream = connection.GetStream();
            using var reader = new StreamReader(stream);
            for (int request = 0; request < 10; request++)
            {
                while (!string.IsNullOrEmpty(await reader.ReadLineAsync())) { }
                await stream.WriteAsync(response);
            }
        });
        using var client = new HttpClient(new SocketsHttpHandler { UseProxy = false });
        int length = 0;
        for (int i = 0; i < 10; i++) length += (await client.GetStringAsync($"http://127.0.0.1:{port}/")).Length;
        await server;
        Console.WriteLine(length);
    }

    static async Task Main()
    {
        int runs = int.Parse(Environment.GetEnvironmentVariable("N") ?? "1");
        for (int i = 0; i < runs; i++) await Run();
    }

    static Task Run() => Environment.GetEnvironmentVariable("CASE") switch
    {
        "xmlread" => XmlRead(),
        "xmlwrite" => XmlWrite(),
        "xlinq" => XLinq(),
        "gzip" => GZip(),
        "zip" => Zip(),
        "text" => Text(),
        "files" => Files(),
        "semaphore" => Semaphore(),
        "parallel" => ParallelForEach(),
        "json" => Json(),
        "sockets" => Sockets(),
        "http" => Http(),
        _ => Task.CompletedTask,
    };
}
