import java.io.IOException;

public class CleanupQuality {
    static int stage, failure, closeFirst, closeSecond, catchFailure;
    static String trace;
    static final IOException io = new IOException("body");
    static final RuntimeException runtime = new RuntimeException("body");
    static final Error error = new Error("body");
    static final RuntimeException caughtRuntime = new RuntimeException("catch");
    static final Error caughtError = new Error("catch");
    static final IOException closeIo = new IOException("close");
    static final RuntimeException closeRuntime = new RuntimeException("close");
    static final Error closeError = new Error("close");

    static class Stream {
        final int id;
        Stream(int id) { this.id = id; trace += id; }
        void close() throws IOException {
            trace += id + 3;
            int problem = id == 1 ? closeFirst : closeSecond;
            if (problem == 1) throw closeIo;
            if (problem == 2) throw closeRuntime;
            if (problem == 3) throw closeError;
        }
    }

    static class ConcreteStream extends Stream {
        ConcreteStream(int id) { super(id); }
    }

    static void checkpoint(int current) throws IOException {
        if (stage != current) return;
        if (failure == 1) throw io;
        if (failure == 2) throw runtime;
        if (failure == 3) throw error;
    }

    static void load() {
        boolean complete = false;
        Stream first = null;
        Stream second = null;
        try {
            checkpoint(0);
            first = new Stream(1);
            checkpoint(1);
            second = new Stream(2);
            checkpoint(2);
            for (int index = 0; index < 2; index++) {
                try {
                    if (index == 0) checkpoint(3);
                } catch (IOException inner) {
                    trace += "6";
                }
            }
            complete = true;
        } catch (IOException problem) {
            trace += "3";
            if (catchFailure == 1) throw caughtRuntime;
            if (catchFailure == 2) throw caughtError;
        } finally {
            try {
                if (first != null) first.close();
                if (second != null) second.close();
            } catch (IOException ignored) { trace += ignored.getMessage(); }
        }
        trace += complete ? "9" : "8";
    }

    static int repeatedCleanup(int failure) {
        int count = 0;
        while (count < 3) {
            count++;
            try {
                try {
                    if (count == failure) throw closeIo;
                    trace += "body";
                } catch (IOException problem) {
                    trace += problem.getMessage();
                    continue;
                }
                continue;
            } finally {
                trace += "finally";
            }
        }
        return count;
    }

    static boolean snapshotBranches(String selector) {
        Stream resource = null;
        boolean failed = false;
        try {
            if (selector != null && selector.length() > 0) {
                checkpoint(0);
                Stream pending = new Stream(1);
                checkpoint(1);
                resource = pending;
            } else {
                checkpoint(0);
                resource = new Stream(2);
            }
            checkpoint(2);
        } catch (IOException problem) {
            failed = true;
            trace += "io";
        } catch (RuntimeException problem) {
            failed = true;
            trace += "runtime";
        } finally {
            if (resource != null) {
                try { resource.close(); }
                catch (IOException problem) { trace += "close"; }
            }
        }
        return failed;
    }

    static void declaredResourceSnapshot() {
        Stream resource = null;
        try {
            checkpoint(0);
            resource = new ConcreteStream(1);
            checkpoint(1);
        } catch (IOException problem) {
            trace += "io";
        } finally {
            if (resource != null) {
                try { resource.close(); }
                catch (IOException problem) { trace += "close"; }
            }
        }
    }

    public static void main(String[] arguments) {
        int cases = 0;
        for (stage = 0; stage != 4; stage++) {
            for (failure = 0; failure != 4; failure++) {
                for (closeFirst = 0; closeFirst != 4; closeFirst++) {
                    for (closeSecond = 0; closeSecond != 4; closeSecond++) {
                        for (catchFailure = 0; catchFailure != 3; catchFailure++) {
                            trace = "";
                            Throwable thrown = null;
                            try { load(); } catch (Throwable problem) { thrown = problem; }
                            int opened = failure == 0 || stage > 1 ? 2 : stage;
                            String expected = opened == 0 ? "" : opened == 1 ? "1" : "12";
                            Throwable pending = failure == 2 ? runtime : failure == 3 ? error : null;
                            boolean inner = stage == 3 && failure == 1;
                            if (inner) expected += "6";
                            else if (failure == 1) {
                                expected += "3";
                                pending = catchFailure == 1 ? caughtRuntime : catchFailure == 2 ? caughtError : null;
                            }
                            int closing = 0;
                            if (opened > 0) { expected += "4"; closing = closeFirst; }
                            if (opened > 1 && closing == 0) { expected += "5"; closing = closeSecond; }
                            if (closing == 1) expected += "close";
                            if (closing == 2) pending = closeRuntime;
                            if (closing == 3) pending = closeError;
                            if (pending == null) expected += failure == 0 || inner ? "9" : "8";
                            if (!trace.equals(expected) || thrown != pending) {
                                throw new Error("cleanup " + stage + ":" + failure + ":" + closeFirst + ":" + closeSecond + ":" + catchFailure + " got " + trace + " expected " + expected);
                            }
                            cases++;
                        }
                    }
                }
            }
        }
        System.out.println("cleanup order and exception identity: " + cases);
        for (int failure = -1; failure < 4; failure++) {
            trace = "";
            System.out.println(repeatedCleanup(failure) + ":" + trace);
        }
        closeFirst = closeSecond = 0;
        for (stage = 0; stage < 2; stage++) {
            for (failure = 0; failure < 4; failure++) {
                trace = "";
                try { declaredResourceSnapshot(); }
                catch (RuntimeException expected) { trace += "runtime"; }
                catch (Error expected) { trace += "error"; }
                System.out.println(trace);
            }
        }
        for (stage = 0; stage < 3; stage++) {
            for (failure = 0; failure < 4; failure++) {
                for (int choice = 0; choice < 3; choice++) {
                    trace = "";
                    String result;
                    try {
                        result = String.valueOf(snapshotBranches(choice == 0 ? null : choice == 1 ? "" : "present"));
                    } catch (Error expected) { result = "error"; }
                    System.out.println(result + ":" + trace);
                }
            }
        }
    }
}
