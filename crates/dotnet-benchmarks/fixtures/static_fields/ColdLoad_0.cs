public static class ColdLoadCell {
    public static int Value;
    public static int Initialized;

    static ColdLoadCell() {
        Initialized = 1;
    }
}

public class Program {
    public static int Main() => ColdLoadCell.Value;
}
