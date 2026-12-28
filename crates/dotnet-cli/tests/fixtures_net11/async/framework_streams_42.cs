using System.IO;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

// Framework async methods that suspend inside CoreLib: StreamReader.ReadLineAsync and
// ReadToEndAsync, and Stream.CopyToAsync. Reads are served by a stream whose ReadAsync stays
// pending until Main releases the next chunk.
sealed class GatedStream : Stream
{
    readonly byte[][] _chunks;
    int _next;
    TaskCompletionSource<int> _pending;
    Memory<byte> _target;
    public int PendingReads;

    public GatedStream(params string[] chunks)
    {
        _chunks = new byte[chunks.Length][];
        for (int i = 0; i < chunks.Length; i++) _chunks[i] = Encoding.UTF8.GetBytes(chunks[i]);
    }

    public bool HasPendingRead => _pending != null;

    public override ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken token = default)
    {
        if (_next == _chunks.Length) return new ValueTask<int>(0);
        PendingReads++;
        _target = buffer;
        _pending = new TaskCompletionSource<int>();
        return new ValueTask<int>(_pending.Task);
    }

    public override Task<int> ReadAsync(byte[] buffer, int offset, int count, CancellationToken token) =>
        ReadAsync(new Memory<byte>(buffer, offset, count), token).AsTask();

    public void Release()
    {
        byte[] chunk = _chunks[_next++];
        chunk.CopyTo(_target);
        TaskCompletionSource<int> pending = _pending;
        _pending = null;
        pending.SetResult(chunk.Length);
    }

    public void ReleaseAll()
    {
        while (HasPendingRead) Release();
    }

    public override bool CanRead => true;
    public override bool CanSeek => false;
    public override bool CanWrite => false;
    public override long Length => throw new NotSupportedException();
    public override long Position
    {
        get => throw new NotSupportedException();
        set => throw new NotSupportedException();
    }
    public override void Flush() { }
    public override int Read(byte[] buffer, int offset, int count) => throw new NotSupportedException();
    public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
    public override void SetLength(long value) => throw new NotSupportedException();
    public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();
}

static class Program
{
    static async Task<string> ReadLines(StreamReader reader)
    {
        var text = new StringBuilder();
        string line;
        while ((line = await reader.ReadLineAsync()) != null)
        {
            text.Append('[').Append(line).Append(']');
        }
        return text.ToString();
    }

    static int Main()
    {
        var lineStream = new GatedStream("first li", "ne\nsecond\n", "third");
        Task<string> lines = ReadLines(new StreamReader(lineStream));
        Console.WriteLine("lines pending " + !lines.IsCompleted);
        lineStream.ReleaseAll();
        Console.WriteLine("lines " + lines.Result + " reads " + lineStream.PendingReads);

        var endStream = new GatedStream("alpha ", "beta ", "gamma");
        Task<string> toEnd = new StreamReader(endStream).ReadToEndAsync();
        Console.WriteLine("to end pending " + !toEnd.IsCompleted);
        endStream.ReleaseAll();
        Console.WriteLine("to end " + toEnd.Result);

        var copyStream = new GatedStream("copy ", "these ", "bytes");
        var destination = new MemoryStream();
        Task copy = copyStream.CopyToAsync(destination);
        Console.WriteLine("copy pending " + !copy.IsCompleted);
        copyStream.ReleaseAll();
        Console.WriteLine("copy " + copy.Status + " " + Encoding.UTF8.GetString(destination.ToArray()));

        bool ok = lines.Result == "[first line][second][third]"
            && toEnd.Result == "alpha beta gamma"
            && destination.Length == 16;
        return ok ? 42 : 1;
    }
}
