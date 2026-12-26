using System;
class Locked(object gate) {
    public void Run() { lock (gate) { Console.WriteLine("in " + gate); } }
}
class Copied(string name) {
    public string Run() { var copy = name; name = "changed"; return copy + " " + name; }
}
class Program {
    static void Main() { new Locked("gate").Run(); Console.WriteLine(new Copied("first").Run()); }
}
