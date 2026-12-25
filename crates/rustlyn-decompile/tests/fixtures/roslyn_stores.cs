// Compiled with Roslyn into roslyn_stores.dll (optimized). What is stored
// through a reference the stack holds, and a variable whose value the
// decompiler does not find.
using System;
using System.Threading.Tasks;

namespace Stores
{
    public struct Slot
    {
        public int? Count;
    }

    public static class Lifted
    {
        // The address is worked out once, read and stored through.
        public static int Add(int?[] values, int at)
        {
            values[at++] += 2;
            return at;
        }

        public static void Move(Slot[] slots, int at)
        {
            slots[at].Count -= 1;
        }
    }

    public static class Captured
    {
        // `factor` is two closures away from the one that reads it.
        public static async Task<int> Compute(int seed)
        {
            int result = 0;
            await Task.Delay(1);
            Process(seed, 3);
            return result;

            void Process(int factor, int count)
            {
                for (int i = 0; i < count; i++)
                {
                    if (!Step(i)) break;
                }

                bool Step(int step)
                {
                    result += step * factor;
                    Func<int> peek = () => factor + step;
                    return peek() < 20;
                }
            }
        }
    }
}
