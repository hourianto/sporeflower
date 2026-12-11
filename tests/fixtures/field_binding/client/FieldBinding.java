package client;

public class FieldBinding extends hidden.PublicChild {
    public int select() { return 2; }

    public static void main(String[] args) {
        hidden.PublicChild child = new hidden.PublicChild();
        System.out.println(child.link != null);
        child.link = null;
        System.out.println(child.link == null);
        System.out.println(child.own());
        System.out.println(hidden.PublicChild.access(new FieldBinding()));
    }
}
