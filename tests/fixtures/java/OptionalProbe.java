public final class OptionalProbe {
    public static Object literal() {
        try {
            return OptionalType.class;
        } catch (LinkageError e) {
            return null;
        }
    }

    public static int instance(Object value) {
        try {
            return value instanceof OptionalType ? 1 : 0;
        } catch (LinkageError e) {
            return -1;
        }
    }

    private static int steps;

    private static Object operand(Object value) {
        steps += 2;
        return value;
    }

    public static int deadBranches(Object value, int n) {
        steps = 1;
        try {
            if (n > 0) {
                if (operand(value) instanceof String && n == 0) return 9;
                if (value instanceof OptionalType[][] && n == 0) return 9;
            }
            return steps;
        } catch (LinkageError e) {
            return -steps;
        }
    }

    public static int discarded(Object value) {
        steps = 1;
        try {
            boolean unusedTest = operand(value) instanceof OptionalType;
            steps += 4;
            Object unusedClass = OptionalType.class;
            steps += 8;
        } catch (NoClassDefFoundError e) {
            return -steps;
        }
        return steps;
    }
}

final class OptionalType {}

final class ProbeDriver {
    public static void main(String[] args) {
        try {
            System.out.println(OptionalProbe.literal());
        } catch (LinkageError escaped) {
            System.out.println(escaped.getClass().getName());
        }
        try {
            System.out.println(OptionalProbe.instance(new Object()));
        } catch (LinkageError escaped) {
            System.out.println(escaped.getClass().getName());
        }
        System.out.println(OptionalProbe.discarded(new Object()));
        System.out.println(OptionalProbe.discarded(null));
        System.out.println(OptionalProbe.deadBranches(new Object(), 1));
        System.out.println(OptionalProbe.deadBranches(null, 1));
        System.out.println(OptionalProbe.deadBranches(new Object(), 0));
    }
}
