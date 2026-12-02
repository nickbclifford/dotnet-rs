public static class ColdAddressCell {
    public static int Value;
    public static int Initialized;

    static ColdAddressCell() {
        Initialized = 1;
    }
}

public class Program {
    public static int Main() {
        ref int cell = ref ColdAddressCell.Value;
        return cell;
    }
}
