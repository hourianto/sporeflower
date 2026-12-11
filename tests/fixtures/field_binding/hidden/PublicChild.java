package hidden;

public class PublicChild extends HiddenBase {
    private String mark = "child";
    public String own() { return mark; }

    int select() { return 1; }
    int onlyHere() { return 3; }
    int state;
    public static int access(client.FieldBinding child) {
        ((PublicChild) child).state = ((PublicChild) child).onlyHere();
        return 10 * ((PublicChild) child).select() + ((PublicChild) child).state;
    }
}

class HiddenBase {
    public Object link = new Object();
}
