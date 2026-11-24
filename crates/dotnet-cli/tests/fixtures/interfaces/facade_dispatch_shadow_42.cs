using System.Collections.Generic;

public class Program {
    public static int Main() {
        IEnumerable<string> values = new List<string> { "ok" };
        for (int i = 0; i < 3; i++) {
            IEnumerator<string> iterator = values.GetEnumerator();
            if (!iterator.MoveNext() || iterator.Current != "ok") return 1;
        }
        return 42;
    }
}
