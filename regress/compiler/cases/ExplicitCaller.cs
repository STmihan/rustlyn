using System;
using System.Runtime.CompilerServices;
class Model {
    public void Changed([CallerMemberName] string name = null) => Console.WriteLine("changed: " + (name ?? "everything"));
    public void All() { Changed(null); }
    public void One() { Changed(); }
}
class Program {
    static void Main() { new Model().All(); new Model().One(); }
}
