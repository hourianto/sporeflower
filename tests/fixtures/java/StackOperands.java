class StackTarget {
    static { System.out.println("init"); }

    StackTarget(int x, int y) {
        System.out.println(x);
        System.out.println(y);
    }
}

public class StackOperands {
    static byte b = 127;
    static short s = -32768;
    static char c = 65535;
    static byte[] a = {127};
    static int sum;

    // Identical instructions. The test removes I2B only from the no-arg overload.
    static int bumpByte(int unused) { return ++b; }
    static int bumpByte() { return ++b; }
    static int dropShort() { return --s; }
    static int bumpChar() { return ++c; }
    static int bumpElement() { return ++a[0]; }
    static void nested() { sum += a[0]++; }

    static int side() { System.out.println("side"); return 1; }
    static int other() { System.out.println("other"); return 2; }
    static void allocate() { new StackTarget(side(), -other()); }

    public static void main(String[] args) {
        System.out.println(bumpByte());
        System.out.println(dropShort());
        System.out.println(bumpChar());
        System.out.println(bumpElement());
        System.out.println(b);
        System.out.println(bumpByte(0));
        System.out.println(s);
        System.out.println((int) c);
        nested();
        System.out.println(sum);
        System.out.println(a[0]);
        allocate();
    }
}
