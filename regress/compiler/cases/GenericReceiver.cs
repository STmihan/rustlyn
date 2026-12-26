using System;
interface IMove { int At { get; set; } }
class Item : IMove {
    public string Name;
    public int At { get { Console.Write("get " + Name + ";"); return 0; } set { Console.Write("set " + Name + ";"); } }
}
class Program {
    static int Swap<T>(ref T item) { item = (T)(object)new Item { Name = "new" }; return 1; }
    static void Add<T>(T item) where T : IMove { item.At += Swap(ref item); }
    static void Main() { Add(new Item { Name = "old" }); Console.WriteLine(); }
}
