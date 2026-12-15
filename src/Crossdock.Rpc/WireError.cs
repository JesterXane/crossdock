namespace Crossdock.Rpc;

/// <summary>
/// A stable refusal code (wiki ARCH-RPC-Format, "Reader errors"). The golden <c>bad-&lt;name&gt;.error</c> files hold
/// its text, <see cref="WireCodes.Text"/>. The same list as Rust's <c>arch_wire::Code</c>.
/// </summary>
public enum WireCode
{
    // cxw
    Truncated,
    BadVarint,
    BadWireType,
    BadTag,
    WrongWireType,
    MissingField,
    RepeatedField,
    OutOfRange,
    UnknownEnum,
    BadUtf8,
    BadUuid,
    BadDecimal,
    RepeatedKey,
    BadReply,
    TooDeep,
    TooManyItems,

    // The JSON debug mode's own codes (it also uses MissingField, OutOfRange, UnknownEnum, TooDeep and TooManyItems).
    BadJson,
    UnknownMember,
    WrongType,
    BadFormat,
}

/// <summary>The text of each <see cref="WireCode"/>.</summary>
public static class WireCodes
{
    private static readonly string[] Texts =
    [
        "truncated", "bad-varint", "bad-wire-type", "bad-tag", "wrong-wire-type", "missing-field", "repeated-field",
        "out-of-range", "unknown-enum", "bad-utf8", "bad-uuid", "bad-decimal", "repeated-key", "bad-reply", "too-deep",
        "too-many-items", "bad-json", "unknown-member", "wrong-type", "bad-format",
    ];

    /// <summary>Every code, cxw's first.</summary>
    public static IReadOnlyList<WireCode> All { get; } = Enum.GetValues<WireCode>();

    /// <summary>The code's text, as the wiki and the golden files write it.</summary>
    public static string Text(this WireCode code) => Texts[(int)code];

    /// <summary>The code whose text is <paramref name="text"/>, or null.</summary>
    public static WireCode? Parse(string text)
    {
        var i = Array.IndexOf(Texts, text);
        return i < 0 ? null : (WireCode)i;
    }
}

/// <summary>A refused value: its code and a description for people. Only the code is stable.</summary>
public sealed class WireException : Exception
{
    public WireException(WireCode code, string detail)
        : base($"{code.Text()}: {detail}")
    {
        Code = code;
        Detail = detail;
    }

    public WireCode Code { get; }

    public string Detail { get; }

    /// <summary>The same error, with <paramref name="context"/> (a field or member name) put in front of its detail.</summary>
    public WireException Within(string context) => new(Code, $"{context}: {Detail}");
}
