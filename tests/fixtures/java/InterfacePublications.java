public class InterfacePublications {
    static String trace = "";

    static int record(int value) {
        trace += value + ":" + PublicationFields.first + "," + PublicationFields.second
            + "," + PublicationFields.observed + ";";
        return value;
    }

    static int observe() {
        return PublicationFields.first * 100 + PublicationFields.second * 10
            + PublicationFields.observed;
    }

    public static void main(String[] args) {
        System.out.println(PublicationFields.observed);
        System.out.println(trace);
        System.out.println(PublicationFields.missing);
        System.out.println(PublicationFields.absent);
        System.out.println(UnwrittenFields.missing);
        System.out.println(UnwrittenFields.absent);
        System.out.println(IndependentPublicationLocals.first);
        System.out.println(IndependentPublicationLocals.second);
        System.out.println(trace);
    }
}

// Converted to an interface by the test. Ordinary Java interface syntax cannot
// express a local shared across publications or effects after the last one.
class PublicationFields {
    static int first;
    static int second;
    static int observed;
    static int missing;
    static Object absent;

    static {
        int shared = InterfacePublications.record(2);
        first = shared;
        for (int i = 0; i < 2; i++) {
            shared += InterfacePublications.record(3);
        }
        second = shared;
        observed = InterfacePublications.observe();
        InterfacePublications.record(shared);
    }
}

class UnwrittenFields {
    static int missing;
    static Object absent;
}

class IndependentPublicationLocals {
    static int first;
    static int second;

    static {
        int local = InterfacePublications.record(4);
        first = local * local;
        local = InterfacePublications.record(5);
        second = local * local;
    }
}
