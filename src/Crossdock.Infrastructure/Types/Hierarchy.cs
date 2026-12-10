using System.Diagnostics.CodeAnalysis;
using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// A CrossDB <c>HIERARCHY</c> value: an ORDPATH label, an immutable sequence of signed 64-bit components
/// (wiki CrossDB-Storage-Format, "Hierarchy values"; P. O'Neil, E. O'Neil, S. Pal, I. Cseri, G. Schaller and N. Westbury,
/// "ORDPATHs: Insert-Friendly XML Node Labels", SIGMOD 2004).
/// </summary>
/// <remarks>
/// <para>Each level of the tree is zero or more even components (a caret, which makes room between two siblings) followed by
/// exactly one odd component. The root is the empty sequence. So a sequence is a valid label exactly when it is empty or its
/// last component is odd, and its levels end at its odd components. Parity is that of the integer, so −1 is odd and −2 even.</para>
/// <para>Order is component by component, a prefix first: that is depth-first order, and a node's label is a prefix of each
/// of its descendants' labels (the spec and the ORDPATH paper). Equality is component-wise.</para>
/// <para>The canonical text is <c>/</c> for the root, otherwise <c>/</c>, the levels separated by <c>/</c>, then <c>/</c>, with the
/// components of a level separated by <c>.</c>: <c>/1/4.1/</c> is the node between siblings <c>/1/3/</c> and <c>/1/5/</c>.
/// Formatting and parsing are invariant: any <see cref="IFormatProvider"/> is ignored and the only format accepted is null or
/// empty; any other format string throws <see cref="FormatException"/>.</para>
/// <para><c>default(Hierarchy)</c> is the root.</para>
/// </remarks>
public readonly struct Hierarchy :
    IEquatable<Hierarchy>,
    IComparable<Hierarchy>,
    IComparable,
    IComparisonOperators<Hierarchy, Hierarchy, bool>,
    ISpanFormattable,
    IUtf8SpanFormattable,
    ISpanParsable<Hierarchy>,
    IUtf8SpanParsable<Hierarchy>
{
    private readonly long[]? _components;

    private Hierarchy(long[] components) => _components = components.Length == 0 ? null : components;

    /// <summary>The root, the empty label, text <c>/</c>.</summary>
    public static Hierarchy Root => default;

    /// <summary>The label's components, in order.</summary>
    public ReadOnlySpan<long> Components => _components;

    /// <summary>True for the root.</summary>
    public bool IsRoot => _components is null;

    /// <summary>True when <paramref name="components"/> is a valid label: empty, or ending in an odd component.</summary>
    public static bool IsValid(ReadOnlySpan<long> components) => components.IsEmpty || (components[^1] & 1) != 0;

    /// <summary>Creates a label from its components.</summary>
    /// <exception cref="ArgumentException">The sequence is not empty and its last component is even, so its last level has
    /// no odd component.</exception>
    public static Hierarchy Create(ReadOnlySpan<long> components)
    {
        if (!IsValid(components))
        {
            throw new ArgumentException("A HIERARCHY label's last level must end with an odd component.", nameof(components));
        }

        return new Hierarchy(components.ToArray());
    }

    /// <summary>
    /// The number of levels: 0 for the root. Like SQL Server's <c>hierarchyid::GetLevel</c>
    /// (<see href="https://learn.microsoft.com/en-us/sql/t-sql/data-types/getlevel-database-engine"/>).
    /// </summary>
    public int GetLevel()
    {
        var levels = 0;
        foreach (var component in Components)
        {
            if ((component & 1) != 0)
            {
                levels++;
            }
        }

        return levels;
    }

    /// <summary>
    /// The ancestor <paramref name="n"/> levels up: itself for 0, null when <paramref name="n"/> is more than
    /// <see cref="GetLevel"/>. Like SQL Server's <c>hierarchyid::GetAncestor</c>, which returns NULL in that case
    /// (<see href="https://learn.microsoft.com/en-us/sql/t-sql/data-types/getancestor-database-engine"/>).
    /// </summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="n"/> is negative.</exception>
    public Hierarchy? GetAncestor(int n)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(n);
        if (n == 0)
        {
            return this;
        }

        var components = Components;
        var length = components.Length;
        var remaining = n;
        while (remaining > 0)
        {
            if (length == 0)
            {
                return null;
            }

            // Drop one level: the odd last component and the even components before it.
            length--;
            while (length > 0 && (components[length - 1] & 1) == 0)
            {
                length--;
            }

            remaining--;
        }

        return new Hierarchy(components[..length].ToArray());
    }

    /// <summary>The parent, <see cref="GetAncestor"/>(1): null for the root.</summary>
    public Hierarchy? Parent => GetAncestor(1);

    /// <summary>
    /// True when this node is <paramref name="ancestor"/> or below it, that is when <paramref name="ancestor"/>'s label is a
    /// prefix of this one. A node counts as its own descendant, as in SQL Server's <c>hierarchyid::IsDescendantOf</c>
    /// (<see href="https://learn.microsoft.com/en-us/sql/t-sql/data-types/isdescendantof-database-engine"/>).
    /// </summary>
    public bool IsDescendantOf(Hierarchy ancestor) => Components.StartsWith(ancestor.Components);

    /// <summary>
    /// A new child of this node, after <paramref name="lower"/> and before <paramref name="upper"/>, either of which may be
    /// null, as SQL Server's <c>hierarchyid::GetDescendant</c>
    /// (<see href="https://learn.microsoft.com/en-us/sql/t-sql/data-types/getdescendant-database-engine"/>):
    /// both null gives the first child <c>…/1/</c>; only <paramref name="lower"/> gives the next odd ordinal after it; only
    /// <paramref name="upper"/> gives the odd ordinal before it (which may be negative, as ORDPATH allows); both give a label
    /// between them, careting with an even component when no odd ordinal fits (between <c>3</c> and <c>5</c> it is
    /// <c>4.1</c>). The new label is never a descendant of either sibling.
    /// </summary>
    /// <exception cref="ArgumentException">A sibling is not a child of this node, or <paramref name="lower"/> is not less than
    /// <paramref name="upper"/>.</exception>
    /// <exception cref="OverflowException">An ordinal would pass <see cref="long"/>'s range.</exception>
    public Hierarchy GetDescendant(Hierarchy? lower, Hierarchy? upper)
    {
        var level = GetLevel();
        if (lower is { } l && (!l.IsDescendantOf(this) || l.GetLevel() != level + 1))
        {
            throw new ArgumentException("The lower sibling is not a child of this node.", nameof(lower));
        }

        if (upper is { } u && (!u.IsDescendantOf(this) || u.GetLevel() != level + 1))
        {
            throw new ArgumentException("The upper sibling is not a child of this node.", nameof(upper));
        }

        if (lower is { } lo && upper is { } up && lo.CompareTo(up) >= 0)
        {
            throw new ArgumentException("The lower sibling must sort before the upper sibling.", nameof(lower));
        }

        var prefix = Components.Length;
        var result = new List<long>(Components.ToArray());
        if (lower is null && upper is null)
        {
            result.Add(1);
        }
        else if (upper is null)
        {
            After(lower!.Value.Components[prefix..], result);
        }
        else if (lower is null)
        {
            Before(upper.Value.Components[prefix..], result);
        }
        else
        {
            Between(lower.Value.Components[prefix..], upper.Value.Components[prefix..], result);
        }

        return new Hierarchy(result.ToArray());
    }

    /// <summary>
    /// This node moved from under <paramref name="oldRoot"/> to under <paramref name="newRoot"/>: <paramref name="oldRoot"/>'s
    /// prefix replaced by <paramref name="newRoot"/>'s, as SQL Server's <c>hierarchyid::GetReparentedValue</c>
    /// (<see href="https://learn.microsoft.com/en-us/sql/t-sql/data-types/getreparentedvalue-database-engine"/>).
    /// </summary>
    /// <exception cref="ArgumentException">This node is not a descendant of <paramref name="oldRoot"/>.</exception>
    public Hierarchy GetReparentedValue(Hierarchy oldRoot, Hierarchy newRoot)
    {
        if (!IsDescendantOf(oldRoot))
        {
            throw new ArgumentException("The node is not a descendant of the old root.", nameof(oldRoot));
        }

        var tail = Components[oldRoot.Components.Length..];
        var components = new long[newRoot.Components.Length + tail.Length];
        newRoot.Components.CopyTo(components);
        tail.CopyTo(components.AsSpan(newRoot.Components.Length));
        return new Hierarchy(components);
    }

    // The smallest single odd ordinal after a level.
    private static void After(ReadOnlySpan<long> level, List<long> result) =>
        result.Add((level[0] & 1) != 0 ? checked(level[0] + 2) : checked(level[0] + 1));

    // The largest single odd ordinal before a level.
    private static void Before(ReadOnlySpan<long> level, List<long> result) =>
        result.Add((level[0] & 1) != 0 ? checked(level[0] - 2) : checked(level[0] - 1));

    // A level strictly between a and b (a < b), descending from neither.
    private static void Between(ReadOnlySpan<long> a, ReadOnlySpan<long> b, List<long> result)
    {
        while (a[0] == b[0])
        {
            // Equal first components are an even caret both share (an odd one would end both levels and make them equal).
            result.Add(a[0]);
            a = a[1..];
            b = b[1..];
        }

        long a0 = a[0], b0 = b[0];
        var odd = (a0 & 1) != 0 ? checked(a0 + 2) : checked(a0 + 1);
        if (odd < b0)
        {
            result.Add(odd);
            return;
        }

        var even = (a0 & 1) == 0 ? checked(a0 + 2) : checked(a0 + 1);
        if (even < b0)
        {
            result.Add(even);
            result.Add(1);
            return;
        }

        // b0 == a0 + 1: the even one of the two is a caret with more components after it.
        if ((a0 & 1) == 0)
        {
            result.Add(a0);
            After(a[1..], result);
        }
        else
        {
            result.Add(b0);
            Before(b[1..], result);
        }
    }

    /// <inheritdoc/>
    public bool Equals(Hierarchy other) => Components.SequenceEqual(other.Components);

    /// <inheritdoc/>
    public override bool Equals([NotNullWhen(true)] object? obj) => obj is Hierarchy other && Equals(other);

    /// <summary>A hash of the components, consistent with <see cref="Equals(Hierarchy)"/>.</summary>
    public override int GetHashCode()
    {
        var hash = default(HashCode);
        foreach (var component in Components)
        {
            hash.Add(component);
        }

        return hash.ToHashCode();
    }

    /// <summary>Component-wise comparison, a prefix first (depth-first order).</summary>
    public int CompareTo(Hierarchy other) => Components.SequenceCompareTo(other.Components);

    /// <inheritdoc/>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        Hierarchy other => CompareTo(other),
        _ => throw new ArgumentException($"Object must be of type {nameof(Hierarchy)}.", nameof(obj)),
    };

    /// <summary>Equal components.</summary>
    public static bool operator ==(Hierarchy left, Hierarchy right) => left.Equals(right);

    /// <summary>Different components.</summary>
    public static bool operator !=(Hierarchy left, Hierarchy right) => !left.Equals(right);

    /// <summary>Depth-first order.</summary>
    public static bool operator <(Hierarchy left, Hierarchy right) => left.CompareTo(right) < 0;

    /// <summary>Depth-first order.</summary>
    public static bool operator >(Hierarchy left, Hierarchy right) => left.CompareTo(right) > 0;

    /// <summary>Depth-first order.</summary>
    public static bool operator <=(Hierarchy left, Hierarchy right) => left.CompareTo(right) <= 0;

    /// <summary>Depth-first order.</summary>
    public static bool operator >=(Hierarchy left, Hierarchy right) => left.CompareTo(right) >= 0;

    /// <summary>The length of the canonical text, in characters (equal to its UTF-8 bytes; it is ASCII).</summary>
    public int GetTextLength()
    {
        var components = Components;
        var length = 1;
        foreach (var component in components)
        {
            length += (component < 0 ? 1 : 0) + DigitCount(Magnitude(component)) + 1; // the digits and a '.' or '/'
        }

        return length;
    }

    /// <summary>The canonical text, for example <c>/</c> or <c>/1/4.1/</c>.</summary>
    public override string ToString() => string.Create(GetTextLength(), this, static (span, value) => value.Write(span));

    /// <summary>The canonical text. <paramref name="format"/> must be null or empty; <paramref name="formatProvider"/> is ignored.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is neither null nor empty.</exception>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        CheckFormat(format);
        return ToString();
    }

    /// <summary>Writes the canonical text as UTF-16. Allocation-free.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        CheckFormat(format);
        var length = GetTextLength();
        if (destination.Length < length)
        {
            charsWritten = 0;
            return false;
        }

        Write(destination[..length]);
        charsWritten = length;
        return true;
    }

    /// <summary>Writes the canonical text as UTF-8. Allocation-free.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        CheckFormat(format);
        var length = GetTextLength();
        if (utf8Destination.Length < length)
        {
            bytesWritten = 0;
            return false;
        }

        Write(utf8Destination[..length]);
        bytesWritten = length;
        return true;
    }

    private static void CheckFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException("Hierarchy has only its canonical text format; pass a null or empty format.");
        }
    }

    private static ulong Magnitude(long value) => value < 0 ? (ulong)(-(value + 1)) + 1 : (ulong)value;

    private static int DigitCount(ulong value)
    {
        var digits = 1;
        while (value >= 10)
        {
            value /= 10;
            digits++;
        }

        return digits;
    }

    private void Write<T>(Span<T> destination)
        where T : unmanaged, IBinaryInteger<T>
    {
        var i = 0;
        destination[i++] = T.CreateTruncating((uint)'/');
        foreach (var component in Components)
        {
            if (component < 0)
            {
                destination[i++] = T.CreateTruncating((uint)'-');
            }

            var magnitude = Magnitude(component);
            var digits = DigitCount(magnitude);
            for (var d = digits - 1; d >= 0; d--)
            {
                destination[i + d] = T.CreateTruncating((uint)('0' + (magnitude % 10)));
                magnitude /= 10;
            }

            i += digits;
            destination[i++] = T.CreateTruncating((uint)((component & 1) != 0 ? '/' : '.'));
        }
    }

    /// <summary>
    /// Parses the canonical text: <c>/</c>, or <c>/</c> followed by levels each ending in <c>/</c>, the components of a level
    /// separated by <c>.</c>, every component but a level's last even and the last odd. A component is a decimal
    /// <see cref="long"/>: an optional <c>-</c>, no <c>+</c>, no leading zeros (a single <c>0</c> is allowed, <c>-0</c> is not).
    /// No whitespace and no empty level (<c>//</c>).
    /// </summary>
    /// <exception cref="FormatException">The text is not a valid label.</exception>
    public static Hierarchy Parse(ReadOnlySpan<char> s) =>
        TryParseCore(s, out var result) ? result : throw new FormatException("Not a valid HIERARCHY text.");

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static Hierarchy Parse(ReadOnlySpan<byte> utf8Text) =>
        TryParseCore(utf8Text, out var result) ? result : throw new FormatException("Not a valid HIERARCHY text.");

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    /// <exception cref="ArgumentNullException"><paramref name="s"/> is null.</exception>
    public static Hierarchy Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return Parse(s.AsSpan());
    }

    /// <inheritdoc cref="Parse(string)"/>
    public static Hierarchy Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static Hierarchy Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{byte})"/>
    public static Hierarchy Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Tries to parse; returns false for invalid text.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, out Hierarchy result) => TryParseCore(s, out result);

    /// <summary>Tries to parse UTF-8 text; returns false for invalid text.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out Hierarchy result) => TryParseCore(utf8Text, out result);

    /// <summary>Tries to parse; returns false for null or invalid text.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out Hierarchy result)
    {
        if (s is null)
        {
            result = default;
            return false;
        }

        return TryParseCore(s.AsSpan(), out result);
    }

    /// <inheritdoc cref="TryParse(string, out Hierarchy)"/>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out Hierarchy result) => TryParse(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{char}, out Hierarchy)"/>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out Hierarchy result) => TryParseCore(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{byte}, out Hierarchy)"/>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out Hierarchy result) => TryParseCore(utf8Text, out result);

    private static bool TryParseCore<T>(ReadOnlySpan<T> s, out Hierarchy result)
        where T : unmanaged, IBinaryInteger<T>
    {
        result = default;
        if (s.IsEmpty || uint.CreateTruncating(s[0]) != '/')
        {
            return false;
        }

        var components = new List<long>();
        var i = 1;
        while (i < s.Length)
        {
            if (!ReadComponent(s, ref i, out var component) || i >= s.Length)
            {
                return false;
            }

            var separator = uint.CreateTruncating(s[i++]);
            var odd = (component & 1) != 0;
            if ((separator == '/' && !odd) || (separator == '.' && odd) || (separator != '/' && separator != '.'))
            {
                return false;
            }

            components.Add(component);
        }

        // The loop ends right after a '/', so the last component read (if any) was odd.
        result = new Hierarchy(components.ToArray());
        return true;
    }

    private static bool ReadComponent<T>(ReadOnlySpan<T> s, ref int i, out long value)
        where T : unmanaged, IBinaryInteger<T>
    {
        value = 0;
        var negative = false;
        if (i < s.Length && uint.CreateTruncating(s[i]) == '-')
        {
            negative = true;
            i++;
        }

        var start = i;
        ulong magnitude = 0;
        while (i < s.Length && uint.CreateTruncating(s[i]) - '0' <= 9)
        {
            var digit = uint.CreateTruncating(s[i]) - '0';
            if (magnitude > (ulong.MaxValue - digit) / 10)
            {
                return false;
            }

            magnitude = (magnitude * 10) + digit;
            i++;
        }

        var count = i - start;
        if (count == 0 || (count > 1 && uint.CreateTruncating(s[start]) == '0'))
        {
            return false;
        }

        if (negative)
        {
            if (magnitude == 0 || magnitude > (ulong)long.MaxValue + 1)
            {
                return false;
            }

            value = (long)(0UL - magnitude);
        }
        else
        {
            if (magnitude > long.MaxValue)
            {
                return false;
            }

            value = (long)magnitude;
        }

        return true;
    }
}
