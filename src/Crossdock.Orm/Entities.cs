using System.Runtime.CompilerServices;

namespace Crossdock.Orm;

/// <summary>Whether an entity is a new row or a loaded one (wiki ORM-CSharp-Output, "Entities").</summary>
public enum EntityState
{
    /// <summary>Made with the constructor, to be inserted whole. Never dirty.</summary>
    New,
    /// <summary>Made from a view. Its setters record changes.</summary>
    Loaded,
}

/// <summary>A column's loaded value, kept only while the column is changed (decision 13).</summary>
/// <typeparam name="T">The column's type.</typeparam>
public struct Original<T>
{
    /// <summary>Whether the column has changed since it was loaded.</summary>
    public bool HasValue { readonly get; private set; }

    /// <summary>The loaded value; meaningful only when <see cref="HasValue"/>.</summary>
    public T Value { readonly get; private set; }

    internal void Set(T value)
    {
        HasValue = true;
        Value = value;
    }

    internal void Clear()
    {
        HasValue = false;
        Value = default!;
    }
}

/// <summary>Exact equality, as dirty bits use it (decision 13): floats by bit pattern, text ordinally, bytes by
/// content, <see cref="DateTimeOffset"/> by instant and offset, everything else by <see cref="IEquatable{T}"/>.</summary>
public static class Same
{
    /// <summary>Whether <paramref name="a"/> and <paramref name="b"/> are the same stored value.</summary>
    public static bool Equal<T>(T a, T b)
    {
        if (typeof(T) == typeof(double))
        {
            return BitConverter.DoubleToInt64Bits(Unsafe.As<T, double>(ref a)) ==
                   BitConverter.DoubleToInt64Bits(Unsafe.As<T, double>(ref b));
        }
        if (typeof(T) == typeof(float))
        {
            return BitConverter.SingleToInt32Bits(Unsafe.As<T, float>(ref a)) ==
                   BitConverter.SingleToInt32Bits(Unsafe.As<T, float>(ref b));
        }
        if (typeof(T) == typeof(Half))
        {
            return BitConverter.HalfToInt16Bits(Unsafe.As<T, Half>(ref a)) ==
                   BitConverter.HalfToInt16Bits(Unsafe.As<T, Half>(ref b));
        }
        if (typeof(T) == typeof(double?))
        {
            var x = Unsafe.As<T, double?>(ref a);
            var y = Unsafe.As<T, double?>(ref b);
            return x.HasValue == y.HasValue && (!x.HasValue || Equal(x.GetValueOrDefault(), y.GetValueOrDefault()));
        }
        if (typeof(T) == typeof(float?))
        {
            var x = Unsafe.As<T, float?>(ref a);
            var y = Unsafe.As<T, float?>(ref b);
            return x.HasValue == y.HasValue && (!x.HasValue || Equal(x.GetValueOrDefault(), y.GetValueOrDefault()));
        }
        if (typeof(T) == typeof(Half?))
        {
            var x = Unsafe.As<T, Half?>(ref a);
            var y = Unsafe.As<T, Half?>(ref b);
            return x.HasValue == y.HasValue && (!x.HasValue || Equal(x.GetValueOrDefault(), y.GetValueOrDefault()));
        }
        if (typeof(T) == typeof(DateTimeOffset))
        {
            return Unsafe.As<T, DateTimeOffset>(ref a).EqualsExact(Unsafe.As<T, DateTimeOffset>(ref b));
        }
        if (typeof(T) == typeof(DateTimeOffset?))
        {
            var x = Unsafe.As<T, DateTimeOffset?>(ref a);
            var y = Unsafe.As<T, DateTimeOffset?>(ref b);
            return x.HasValue == y.HasValue && (!x.HasValue || x.GetValueOrDefault().EqualsExact(y.GetValueOrDefault()));
        }
        if (typeof(T) == typeof(DateTime))
        {
            // Generated entities hold Unspecified values; Kind is part of the exact value all the same.
            var x = Unsafe.As<T, DateTime>(ref a);
            var y = Unsafe.As<T, DateTime>(ref b);
            return x.Ticks == y.Ticks && x.Kind == y.Kind;
        }
        if (a is string s)
        {
            return string.Equals(s, b as string, StringComparison.Ordinal);
        }
        if (a is byte[] bytes)
        {
            return b is byte[] other && bytes.AsSpan().SequenceEqual(other);
        }
        return EqualityComparer<T>.Default.Equals(a, b);
    }
}

/// <summary>Dirty-bit bookkeeping that generated setters call (decision 13).</summary>
public static class Track
{
    /// <summary>Records that column bit <paramref name="bit"/> (of its 64-bit word) changed from
    /// <paramref name="old"/> to <paramref name="now"/>: the first change keeps the loaded value in
    /// <paramref name="original"/>; setting the loaded value back clears the bit and the slot.</summary>
    public static void Change<T>(ref ulong word, int bit, ref Original<T> original, T old, T now)
    {
        var mask = 1UL << bit;
        if ((word & mask) == 0)
        {
            if (Same.Equal(old, now))
            {
                return;
            }
            original.Set(old);
            word |= mask;
        }
        else if (Same.Equal(original.Value, now))
        {
            original.Clear();
            word &= ~mask;
        }
    }

    /// <summary>The set bits of <paramref name="word"/>, as column positions offset by <paramref name="first"/>.</summary>
    public static void Bits(ulong word, int first, List<int> into)
    {
        while (word != 0)
        {
            into.Add(first + System.Numerics.BitOperations.TrailingZeroCount(word));
            word &= word - 1;
        }
    }
}
