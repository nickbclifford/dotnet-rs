public static class ColdStoreCell {
    public static int Value;
    public static int Initialized;

    static ColdStoreCell() {
        Initialized = 1;
    }
}

public class Program {
    public static int Main() {
        ColdStoreCell.Value = 0;
        return ColdStoreCell.Value;
    }
}
