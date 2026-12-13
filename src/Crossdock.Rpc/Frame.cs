using System.Buffers.Binary;
using System.Globalization;

namespace Crossdock.Rpc;

/// <summary>
/// gRPC's length-prefixed messages and its <c>grpc-timeout</c> field (wiki ARCH-RPC-Format, "Framing" and "Deadlines
/// and cancellation"; gRPC's PROTOCOL-HTTP2.md); a port of Rust's <c>arch_wire::frame</c>.
/// </summary>
public static class Frame
{
    /// <summary>A length-prefixed message: flag 0, then the length as a big-endian u32, then the message.</summary>
    public static byte[] Message(ReadOnlySpan<byte> message)
    {
        var out_ = new byte[message.Length + 5];
        BinaryPrimitives.WriteUInt32BigEndian(out_.AsSpan(1), (uint)message.Length);
        message.CopyTo(out_.AsSpan(5));
        return out_;
    }

    /// <summary>Reads <c>grpc-timeout</c>: 1 to 8 ASCII digits, then <c>H</c>, <c>M</c>, <c>S</c>, <c>m</c>, <c>u</c> or <c>n</c>.</summary>
    public static TimeSpan? ParseTimeout(string s)
    {
        if (s.Length < 2 || s.Length > 9)
        {
            return null;
        }

        var digits = s[..^1];
        if (!digits.All(char.IsAsciiDigit))
        {
            return null;
        }

        var n = long.Parse(digits, NumberStyles.None, CultureInfo.InvariantCulture);
        return s[^1] switch
        {
            'H' => TimeSpan.FromTicks(n * TimeSpan.TicksPerHour),
            'M' => TimeSpan.FromTicks(n * TimeSpan.TicksPerMinute),
            'S' => TimeSpan.FromTicks(n * TimeSpan.TicksPerSecond),
            'm' => TimeSpan.FromTicks(n * TimeSpan.TicksPerMillisecond),
            'u' => TimeSpan.FromTicks(n * 10),
            // Ticks are 100 ns; a timeout in nanoseconds is rounded up so it is never shorter than asked.
            'n' => TimeSpan.FromTicks((n + 99) / 100),
            _ => null,
        };
    }

    /// <summary>
    /// Writes <c>grpc-timeout</c> for the time left: the finest unit whose value fits 8 digits, rounded up, so the
    /// server never gets a shorter deadline than the client's.
    /// </summary>
    public static string FormatTimeout(TimeSpan left)
    {
        const long max = 99_999_999;
        var nanos = (Int128)left.Ticks * 100;
        foreach (var (unit, per) in new (string, long)[]
                 {
                     ("n", 1), ("u", 1_000), ("m", 1_000_000), ("S", 1_000_000_000), ("M", 60_000_000_000),
                     ("H", 3_600_000_000_000),
                 })
        {
            var v = (nanos + per - 1) / per;
            if (v <= max)
            {
                return v.ToString(CultureInfo.InvariantCulture) + unit;
            }
        }

        return max.ToString(CultureInfo.InvariantCulture) + "H";
    }
}

/// <summary>Splits a body into length-prefixed messages as its bytes arrive.</summary>
public sealed class Deframer(int maxMessageBytes)
{
    private byte[] _buf = new byte[256];
    private int _start;
    private int _end;

    /// <summary>Adds bytes of the body.</summary>
    public void Push(ReadOnlySpan<byte> bytes)
    {
        if (_end + bytes.Length > _buf.Length)
        {
            var live = _end - _start;
            var next = live + bytes.Length > _buf.Length ? new byte[Math.Max(_buf.Length * 2, live + bytes.Length)] : _buf;
            Buffer.BlockCopy(_buf, _start, next, 0, live);
            _buf = next;
            _start = 0;
            _end = live;
        }

        bytes.CopyTo(_buf.AsSpan(_end));
        _end += bytes.Length;
    }

    /// <summary>
    /// The next whole message, null if more bytes are needed, or an <see cref="RpcException"/> for a bad prefix. A
    /// length over the limit fails as soon as the prefix is here, before the message's bytes.
    /// </summary>
    public byte[]? Next()
    {
        var live = _end - _start;
        if (live < 5)
        {
            return null;
        }

        switch (_buf[_start])
        {
            case 0: break;
            case 1: throw new RpcException(RpcStatus.Unimplemented, "compressed messages are not supported");
            case var f: throw new RpcException(RpcStatus.Internal, $"compressed flag {f}");
        }

        var len = BinaryPrimitives.ReadUInt32BigEndian(_buf.AsSpan(_start + 1));
        if (len > (uint)maxMessageBytes)
        {
            throw new RpcException(
                RpcStatus.ResourceExhausted, $"a message of {len} bytes is over the limit of {maxMessageBytes}");
        }

        if (live < 5 + (int)len)
        {
            return null;
        }

        var msg = _buf.AsSpan(_start + 5, (int)len).ToArray();
        _start += 5 + (int)len;
        return msg;
    }

    /// <summary>At the end of the body: fails if a message was cut off.</summary>
    public void Finish()
    {
        if (_end != _start)
        {
            throw new RpcException(
                RpcStatus.Internal, $"the stream ended inside a message ({_end - _start} bytes left)");
        }
    }
}
