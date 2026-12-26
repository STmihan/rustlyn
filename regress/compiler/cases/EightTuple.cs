using System;
class Program {
    static int Last<A, B, C, D, E, F, G, R>(ValueTuple<A, B, C, D, E, F, G, R> t) where R : struct => t.Rest is ValueTuple<int> one ? one.Item1 : 0;
    static void Main() {
        var plain = (1, 2, 3, 4, 5, 6, 7, 8);
        Console.WriteLine(plain.Item8);
        var written = new ValueTuple<int, int, int, int, int, int, int, ValueTuple<int>>(1, 2, 3, 4, 5, 6, 7, new ValueTuple<int>(9));
        Console.WriteLine(Last(written));
    }
}
