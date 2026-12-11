public class StringConcatenation {
    static int effects;
    static final RuntimeException failure = new RuntimeException("same");

    static String next() { effects = effects * 10 + 2; return "next"; }
    static int capacity() { effects = effects * 10 + 3; return 4; }
    static String warning(char value) {
        return new StringBuffer().append("symbol ").append(value).append(" (").append((int)value).append(")").toString();
    }
    static String numbers(int a, int b) {
        return new StringBuffer().append(a).append(b).append(a + b).toString();
    }
    static String floating(float value) {
        return new StringBuffer().append(value).append(':').append((double)value).toString();
    }
    static String floatingPrefix(String suffix) {
        return new StringBuffer("v=").append(1.0E23D).append(':').append(0.1F).append(suffix).toString();
    }
    static String floatingOnly() {
        return new StringBuffer().append(1.0E23D).toString();
    }
    static String nullSuffix(int value) {
        String s = null;
        return value + s;
    }
    static String nullAppend(int value) {
        String s = null;
        return new StringBuffer().append(value).append(s).toString();
    }
    static String objectFirst(Object value) {
        return new StringBuffer().append(value).append(next()).append('!').toString();
    }
    static void discarded(Object value) { new StringBuffer().append(value).append(next()).append('!').toString(); }
    static String constant() {
        return new StringBuffer().append("a").append("bc").toString();
    }
    static String foldedNumber(int value) {
        return new StringBuffer().append(value == 2 ? 2 : 2).toString();
    }
    static String foldedText(boolean choose) {
        String text = choose ? "abc" : "abc";
        return new StringBuilder().append(text).toString();
    }
    static String nestedFold(boolean choose) {
        return new StringBuffer().append(
            new StringBuffer().append(choose ? "x" : "x").toString()).append(2).toString();
    }
    static String foldedEmpty(boolean choose) {
        String text = choose ? "" : "";
        return new StringBuffer().append(text).toString();
    }
    static String guardedEmpty(boolean choose) {
        String text = choose ? "" : "nonempty";
        if (!choose) return "other";
        return new StringBuilder().append(text).toString();
    }
    static String nestedEmpty(boolean choose) {
        return new StringBuilder().append(
            new StringBuffer().append(choose ? "" : "").toString()).toString();
    }
    static String single(String value) { return new StringBuffer().append(value).toString(); }
    static String pair(String left, String right) {
        return new StringBuilder().append(left).append(right).toString();
    }
    static String staged(Object value, char code, float number, boolean flag) {
        StringBuffer start = new StringBuffer("id:");
        StringBuffer prefix = start.append(value);
        return prefix.append(flag ? next() : "-").append((int)code).append((double)number).toString();
    }
    static String prefix(int value) { return new StringBuffer("prefix:").append(value).toString(); }
    static String stringConstructor(String value) {
        return new StringBuffer(value).append(next()).toString();
    }
    static String negativeCapacity() { return new StringBuffer(-1).append(next()).toString(); }
    static String dynamicCapacity() { return new StringBuffer(capacity()).append(next()).toString(); }
    static String characters(char[] value) { return new StringBuffer().append(value).append(next()).append('!').toString(); }
    static String objectArray(char[] value) { return new StringBuffer().append((Object)value).append('!').toString(); }
    static String shared() {
        StringBuffer buffer = new StringBuffer();
        String first = buffer.append("a").append("b").toString();
        buffer.append("c");
        return new StringBuffer().append(first).append(':').append(buffer.toString()).toString();
    }
    static String wrappedObject(Object value) {
        return String.valueOf(new StringBuffer().append(value).append(next()).append('!'));
    }
    static String nestedWrapped(Object value) {
        return String.valueOf(String.valueOf(new StringBuffer().append(value).append(next()).append('!')));
    }
    static String wrappedSaved(Object value) {
        String first = String.valueOf(new StringBuffer().append(value).append(next()).append('!'));
        return first + ':' + first;
    }
    static String wrappedNumbers(char value, int number) {
        return String.valueOf(new StringBuffer().append(value).append((int)value).append(number));
    }
    static String wrappedConstant() {
        return String.valueOf(new StringBuffer().append("a").append("bc"));
    }
    static String wrappedCharacters(char[] value) {
        return String.valueOf(new StringBuffer().append(value).append(next()).append('!'));
    }
    static String wrappedSeed(String value) {
        return String.valueOf(new StringBuffer(value).append(next()));
    }
    static String wrappedCapacity(int value) {
        return String.valueOf(new StringBuffer(value).append(next()));
    }
    static String wrappedShared() {
        StringBuffer buffer = new StringBuffer();
        String first = String.valueOf(buffer.append("a").append("b"));
        buffer.append("c");
        return first + ':' + String.valueOf(buffer);
    }
    static StringBuffer escaped;
    static StringBuffer retain(StringBuffer value) { escaped = value; return value; }
    static String wrappedEscaped() {
        String first = String.valueOf(retain(new StringBuffer()).append("a"));
        escaped.append("b");
        return first + ':' + escaped;
    }
    static String builderDirect(Object value) {
        return new StringBuilder().append(value).append(next()).append('!').toString();
    }
    static String builderWrapped(Object value) {
        return String.valueOf(new StringBuilder().append(value).append(next()).append('!'));
    }
    static String wrappedBuilderString(Object value) {
        return String.valueOf(new StringBuilder().append(value).append(next()).append('!').toString());
    }
    static int find(String text) { return text.indexOf(47) + text.lastIndexOf(58, 47); }

    public static void main(String[] args) {
        System.out.println(warning('\u00e9'));
        System.out.println(numbers(1, 2));
        System.out.println(floating(0.1f));
        System.out.println(floatingPrefix("!"));
        System.out.println(floatingOnly());
        System.out.println(floatingOnly() == floatingOnly());
        System.out.println(nullSuffix(17));
        System.out.println(nullAppend(17));
        effects = 0;
        System.out.println(objectFirst(new ConcatObject(0)));
        System.out.println(effects);
        effects = 0;
        discarded(new ConcatObject(0));
        System.out.println(effects);
        effects = 0;
        try { objectFirst(new ConcatObject(1)); }
        catch (RuntimeException value) { System.out.println(value == failure); }
        System.out.println(effects);
        effects = 0;
        System.out.println(objectFirst(new ConcatObject(2)));
        System.out.println(effects);
        System.out.println(constant() == "abc");
        System.out.println(constant() == constant());
        System.out.println(foldedNumber(2) == "2");
        System.out.println(foldedNumber(1) == foldedNumber(2));
        System.out.println(foldedText(true) == "abc");
        System.out.println(foldedText(false) == foldedText(true));
        System.out.println(nestedFold(true) == "x2");
        System.out.println(foldedEmpty(false) == "");
        System.out.println(foldedEmpty(false) == foldedEmpty(true));
        System.out.println(nestedEmpty(true) == "");
        System.out.println(guardedEmpty(true) == "");
        System.out.println(single("abc") == "abc");
        System.out.println(single(null));
        System.out.println(single("") == "");
        System.out.println(pair("", "") == "");
        effects = 0;
        System.out.println(staged(new ConcatObject(0), 'A', 0.1F, true));
        System.out.println(effects);
        System.out.println(prefix(7));
        effects = 0;
        try { stringConstructor(null); }
        catch (NullPointerException value) { System.out.println(effects); }
        try { negativeCapacity(); }
        catch (NegativeArraySizeException value) { System.out.println(effects); }
        System.out.println(dynamicCapacity());
        System.out.println(effects);
        effects = 0;
        System.out.println(characters(new char[] { 'a', 'b' }));
        System.out.println(effects);
        effects = 0;
        try { characters(null); }
        catch (NullPointerException value) { System.out.println(effects); }
        char[] chars = new char[] { 'a', 'b' };
        System.out.println(objectArray(chars).equals(new StringBuffer().append(chars.toString()).append('!').toString()));
        System.out.println(shared());
        System.out.println(find("a/b:c"));
        for (int mode = 0; mode < 3; mode++) {
            effects = 0;
            try { System.out.println(wrappedObject(new ConcatObject(mode))); }
            catch (RuntimeException value) { System.out.println(value == failure); }
            System.out.println(effects);
            effects = 0;
            try { System.out.println(builderDirect(new ConcatObject(mode))); }
            catch (RuntimeException value) { System.out.println(value == failure); }
            System.out.println(effects);
            effects = 0;
            try { System.out.println(builderWrapped(new ConcatObject(mode))); }
            catch (RuntimeException value) { System.out.println(value == failure); }
            System.out.println(effects);
        }
        effects = 0;
        System.out.println(wrappedObject(null));
        System.out.println(effects);
        effects = 0;
        System.out.println(nestedWrapped(new ConcatObject(2)));
        System.out.println(effects);
        effects = 0;
        System.out.println(wrappedSaved(new ConcatObject(0)));
        System.out.println(effects);
        effects = 0;
        System.out.println(wrappedBuilderString(new ConcatObject(2)));
        System.out.println(effects);
        System.out.println(wrappedNumbers('\u00e9', 7));
        System.out.println(wrappedConstant() == "abc");
        System.out.println(wrappedConstant() == wrappedConstant());
        effects = 0;
        System.out.println(wrappedCharacters(new char[] { 'a', 'b' }));
        System.out.println(effects);
        effects = 0;
        try { wrappedCharacters(null); }
        catch (NullPointerException value) { System.out.println(effects); }
        try { wrappedSeed(null); }
        catch (NullPointerException value) { System.out.println(effects); }
        try { wrappedCapacity(-1); }
        catch (NegativeArraySizeException value) { System.out.println(effects); }
        System.out.println(wrappedSeed("seed"));
        System.out.println(wrappedCapacity(capacity()));
        System.out.println(effects);
        System.out.println(wrappedShared());
        System.out.println(wrappedEscaped());
    }
}

class ConcatObject {
    final int mode;
    ConcatObject(int mode) { this.mode = mode; }
    public String toString() {
        StringConcatenation.effects = StringConcatenation.effects * 10 + 1;
        if (mode == 1) throw StringConcatenation.failure;
        if (mode == 2) return null;
        return "object";
    }
}
