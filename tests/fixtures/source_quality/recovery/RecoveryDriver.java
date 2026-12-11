public class RecoveryDriver {
    static Object run(int shape, int choice) {
        switch (shape) {
        case 0: return Integer.valueOf(RecoveryShapes.loop(choice));
        case 1: return Integer.valueOf(RecoveryShapes.switchInTry(choice));
        case 2: return Integer.valueOf(RecoveryShapes.switchAfterTry(choice));
        case 3: return Integer.valueOf(RecoveryShapes.guardedPair(choice != 0));
        case 4: return Integer.valueOf(RecoveryShapes.guardedAlias());
        case 5: return RecoveryShapes.fallback();
        case 6: return RecoveryShapes.savedBeforeCall();
        case 7: return Integer.valueOf(RecoveryShapes.rethrowInLoop(choice, RecoveryShapes.missing != 0));
        case 8: return Integer.valueOf(RecoveryShapes.protectedChoice(choice != 0));
        case 9: return Boolean.valueOf(RecoveryShapes.completed(choice + 1));
        case 10: return Integer.valueOf(RecoveryShapes.completedCount(choice + 1));
        case 11: return Integer.valueOf(RecoveryShapes.guardedCallSequence(choice == 1, choice + 1));
        case 12: return Integer.valueOf(RecoveryShapes.catchCallSequence(choice + 1));
        default:
            int[] values = choice == 0 ? null : new int[choice - 1];
            return Integer.valueOf(RecoveryShapes.emptyGuards(RecoveryShapes.missing, values));
        }
    }

    public static void main(String[] args) {
        for (int shape = 0; shape < 14; shape++) {
            for (int failure = -6; failure <= 6; failure++) {
                for (int missing = 0; missing <= 4; missing++) {
                    for (int choice = 0; choice < 3; choice++) {
                        RecoveryShapes.trace = 0;
                        RecoveryShapes.failure = failure;
                        RecoveryShapes.missing = missing;
                        Object result;
                        try { result = run(shape, choice); }
                        catch (RuntimeException exception) { result = exception.getClass().getName(); }
                        System.out.println(result + ":" + RecoveryShapes.trace);
                    }
                }
            }
        }
    }
}
