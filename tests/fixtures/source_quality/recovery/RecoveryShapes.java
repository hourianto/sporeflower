public class RecoveryShapes {
    static int trace, failure, missing;
    static Object ordinary;
    static volatile Object signal;

    static int step(int site) {
        trace = trace * 31 + site;
        if (site == failure) throw new IllegalArgumentException();
        if (-site == failure) throw new IllegalStateException();
        return site;
    }

    static int loop(int count) {
        try {
            while (count-- > 0) {
                try { step(1); }
                catch (IllegalArgumentException skip) {}
            }
            return step(2);
        } catch (RuntimeException stop) {
            return step(3);
        }
    }

    static int rethrowInLoop(int count, boolean abort) {
        try {
            while (count-- > 0) {
                try { step(1); }
                catch (IllegalArgumentException skip) {
                    if (abort) throw skip;
                }
            }
            return step(2);
        } catch (RuntimeException stop) {
            return step(3);
        }
    }

    static int switchInTry(int key) {
        try {
            switch (key) {
            case 0: step(1); break;
            case 1: step(2); break;
            default: step(3); break;
            }
        } catch (IllegalArgumentException first) {
            step(4);
        } catch (IllegalStateException second) {
            step(5);
        }
        return step(6);
    }

    static int switchAfterTry(int key) {
        try { step(1); }
        catch (IllegalArgumentException skip) {}
        switch (key) {
        case 0: step(2); break;
        case 1: step(3); break;
        default: step(4); break;
        }
        return step(5);
    }

    static int protectedChoice(boolean enabled) {
        try {
            return step(4) + (enabled && step(1) > 0 ? step(2) : step(3));
        } catch (RuntimeException stop) {
            return step(5);
        }
    }

    static Object acquire(int site) {
        step(site);
        return (missing & site) != 0 ? null : new Object();
    }

    static void close(Object value, int site) {
        if (value == null) throw new NullPointerException();
        step(site);
        if ((missing & 4) != 0) throw new IllegalStateException();
    }

    static int guardedPair(boolean alias) {
        Object first = null, second = null;
        try {
            first = acquire(1);
            if (first == null) return -1;
            second = alias ? first : acquire(2);
            if (second == null) return -2;
            return step(3);
        } finally {
            if (second != null) {
                try { close(second, 4); } catch (IllegalArgumentException ignored) {}
            }
            if (first != null) close(first, 5);
        }
    }

    static int guardedAlias() {
        Object owned = null;
        try {
            Object candidate = acquire(1);
            if (candidate == null) return -1;
            owned = candidate;
            return step(2);
        } finally {
            if (owned != null) close(owned, 3);
            step(4);
        }
    }

    static String lookup(int site) {
        step(site);
        if (missing == site) return "found";
        return (site & 1) == 0 ? "" : null;
    }

    static String fallback() {
        String value = null;
        try {
            if (value == null || value.length() == 0) value = lookup(1);
            if (value == null || value.length() == 0) value = lookup(2);
            if (value == null || value.length() == 0) value = lookup(3);
            if (value == null || value.length() == 0) value = lookup(4);
        } catch (RuntimeException stop) {}
        return value;
    }

    static String savedBeforeCall() {
        String value = lookup(1);
        String saved = value;
        try {
            value = lookup(2);
            step(3);
        } catch (RuntimeException stop) {
            return saved == value ? "same" : "changed";
        }
        return value;
    }

    static boolean completed(int site) {
        boolean value = false;
        try {
            step(site);
            value = true;
        } catch (IllegalArgumentException skip) {}
        return value;
    }

    static int completedCount(int site) {
        int value = 0;
        try {
            step(site);
            if (site == 1) value = 1;
            else if (site == 2) value = 2;
            else value = -2;
        } catch (IllegalArgumentException skip) {}
        return (value != 0 ? 100 : 0) + 7 * value;
    }

    static int emptyGuards(int n, int[] values) {
        if (n > 0) {
            if (ordinary != null && n <= 0) step(1);
            if (signal != null && n <= 0) step(2);
            if (values[0] != 0 && n <= 0) step(3);
            if (step(4) != 0 && n <= 0) step(5);
        }
        return n;
    }

    static int guardedCallSequence(boolean take, int site) {
        int seen = 0;
        if (take || (seen = step(site)) == missing) {
            step(4);
            step(5);
        }
        return seen + step(6);
    }

    static int catchCallSequence(int site) {
        int status;
        complete: {
            try {
                status = step(site);
                break complete;
            } catch (IllegalArgumentException first) {
                status = 3;
            } catch (IllegalStateException second) {
                status = 4;
            }
            step(status);
            step(status + 1);
        }
        return status + step(6);
    }
}
