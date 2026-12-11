public class OperandJoin {
    static int[] left, right;
    static boolean fail;
    static int trace;

    static int value(int sign) {
        trace = trace * 10 + (sign > 0 ? 1 : 2);
        if (fail) throw new IllegalArgumentException();
        return sign * 10;
    }

    static void mark() { trace = trace * 10 + 3; }
    static void finish() { trace = trace * 10 + 4; }

    static void choose(boolean first, boolean second) {
        if (first) {
            left[0] = value(1);
            mark();
        } else if (second) {
            right[1] = value(-1);
            mark();
        }
        finish();
    }
}

class OperandJoinDriver {
    static void check(boolean first, boolean second, int[] left, int[] right, boolean fail,
                      Class expectedFailure, int expectedTrace) {
        OperandJoin.left = left;
        OperandJoin.right = right;
        OperandJoin.fail = fail;
        OperandJoin.trace = 0;
        Class failure = null;
        try {
            OperandJoin.choose(first, second);
        } catch (RuntimeException e) {
            failure = e.getClass();
        }
        if (failure != expectedFailure || OperandJoin.trace != expectedTrace)
            throw new AssertionError("failure " + failure + ", trace " + OperandJoin.trace);
        if (left != null && left.length > 0 && left[0] != (expectedTrace == 134 ? 10 : 0))
            throw new AssertionError("left");
        if (right != null && right.length > 1 && right[1] != (expectedTrace == 234 ? -10 : 0))
            throw new AssertionError("right");
    }

    public static void main(String[] args) {
        check(true, false, new int[2], new int[2], false, null, 134);
        check(true, true, new int[2], new int[2], false, null, 134);
        check(false, true, new int[2], new int[2], false, null, 234);
        check(false, false, null, null, true, null, 4);
        check(true, false, null, null, false, NullPointerException.class, 1);
        check(false, true, null, new int[1], false, ArrayIndexOutOfBoundsException.class, 2);
        check(true, false, null, null, true, IllegalArgumentException.class, 1);
        System.out.println("ok");
    }
}
