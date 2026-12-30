// The first asynchronous socket operation starts a background thread that waits in epoll_wait(2) for good.
using System.Net;
using System.Net.Sockets;

public static class Program {
    public static int Main() {
        var listener = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
        listener.Bind(new IPEndPoint(IPAddress.Loopback, 0));
        listener.Listen();
        return listener.AcceptAsync().IsCompleted ? 1 : 42;
    }
}
