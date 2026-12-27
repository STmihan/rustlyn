// Compiled with Roslyn into roslyn_receivers.dll (optimized). What Roslyn
// calls members on: a receiver of a type parameter's type, copied in case it
// is a class; a lambda; a tuple of more than seven, made in place.
using System;

namespace Receivers
{
    public interface ICounter
    {
        int Count { get; set; }
    }

    public delegate int Step(int n);

    public static class Extensions
    {
        public static int Twice(this Func<int, int> f, int n) => f(f(n));
        public static string Kind(this Delegate d) => d.GetType().Name;
    }

    public static class Generic
    {
        public static int Replace<T>(ref T item, T other)
        {
            item = other;
            return 1;
        }

        // `item` is another when the count is set.
        public static void Replaced<T>(T item, T other) where T : ICounter
        {
            item.Count += Replace(ref item, other);
        }

        // Nothing sets it here.
        public static void Kept<T>(T item) where T : ICounter
        {
            item.Count += 2;
        }

        // The variables Roslyn keeps for one are those of the next.
        public static void Again<T>(T item, T other) where T : ICounter
        {
            item.Count += Replace(ref item, other);
            item.Count -= Replace(ref item, other);
        }
    }

    public static class Lambdas
    {
        public static int Doubled() => ((Func<int, int>)(n => n * 3)).Twice(2);
        public static string Named() => ((Step)(n => n * 3)).Kind();
    }

    public static class Tuples
    {
        public static int Eight(int n)
        {
            var t = (n, 2, 3, 4, 5, 6, 7, 8);
            t.Item8 += t.Item1;
            t.Item1 = t.Item8;
            return t.Item8;
        }
    }
}
