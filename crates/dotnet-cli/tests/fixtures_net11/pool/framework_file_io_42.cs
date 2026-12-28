using System.IO;
using System.Text;
using System.Threading.Tasks;

// Framework async file paths: File.WriteAllTextAsync, File.ReadAllTextAsync,
// File.ReadAllLinesAsync, and StreamReader and Stream.CopyToAsync over a FileStream.
static class Program
{
    static async Task<int> Main()
    {
        string directory = Path.Combine(Path.GetTempPath(), "dotnet-rs-net11-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(directory);
        string path = Path.Combine(directory, "text.txt");
        try
        {
            var content = new StringBuilder();
            for (int i = 0; i < 2000; i++) content.Append("line ").Append(i).Append('\n');
            await File.WriteAllTextAsync(path, content.ToString());

            string all = await File.ReadAllTextAsync(path);
            Console.WriteLine("read all " + all.Length + " " + (all == content.ToString()));

            string[] lines = await File.ReadAllLinesAsync(path);
            Console.WriteLine("lines " + lines.Length + " " + lines[1999]);

            int count = 0;
            string last = null;
            using (var reader = new StreamReader(path))
            {
                string line;
                while ((line = await reader.ReadLineAsync()) != null)
                {
                    count++;
                    last = line;
                }
            }
            Console.WriteLine("reader " + count + " " + last);

            using (var reader = new StreamReader(path))
            {
                string first = await reader.ReadLineAsync();
                string rest = await reader.ReadToEndAsync();
                Console.WriteLine("to end " + first + " " + rest.Length);
            }

            var copy = new MemoryStream();
            await using (var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 512, useAsync: true))
            {
                await file.CopyToAsync(copy);
            }
            Console.WriteLine("copy " + copy.Length);

            byte[] bytes = await File.ReadAllBytesAsync(path);
            bool ok = all.Length == content.Length && lines.Length == 2000 && count == 2000
                && copy.Length == bytes.Length;
            return ok ? 42 : 1;
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }
}
