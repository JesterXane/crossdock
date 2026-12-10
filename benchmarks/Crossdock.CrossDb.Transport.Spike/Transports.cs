using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>
/// A transport as the benchmark drives it: submit an entry of statements (payloads laid end to end), then wait for
/// completions. One thread uses a transport.
/// </summary>
public interface ITransport : IDisposable
{
    /// <summary>Submits one entry; false when there is no room.</summary>
    bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens);

    /// <summary>Blocks until at least one completion is available, then copies up to <c>output.Length</c>.</summary>
    int Wait(Span<Cqe> output);
}

/// <summary>A round trip with no payload and no result: the OS rivals.</summary>
public interface IRoundTrip : IDisposable
{
    void Once();
}

/// <summary>
/// The adaptive spin budget, the same rule as the Rust <c>SpinBudget</c> (<c>engine.rs</c>): spin for twice the
/// weighted mean of recent gaps, capped.
/// </summary>
public struct SpinBudget(long maxTicks)
{
    private double _meanTicks = maxTicks / 2.0;

    public readonly long Budget => Math.Min((long)(_meanTicks * 2), maxTicks);

    public void Record(long gapTicks) => _meanTicks += (Math.Min(gapTicks, maxTicks) - _meanTicks) / 8.0;

    public static long TicksFromNs(uint ns) => (long)(ns * (double)Stopwatch.Frequency / 1e9);
}

/// <summary>The proven design: <c>spike_q_submit</c>, then <c>spike_q_poll</c> and <c>spike_q_wait</c>.</summary>
public sealed unsafe class QueueTransport : ITransport
{
    private nint _h;
    private readonly long _maxSpin;
    private SpinBudget _spin;

    public QueueTransport(uint entries, EngineConfig config, uint callerSpinNs)
    {
        _h = Native.QueueCreate(entries, &config);
        if (_h == 0) throw new InvalidOperationException("spike_q_create failed");
        _maxSpin = SpinBudget.TicksFromNs(callerSpinNs);
        _spin = new SpinBudget(_maxSpin);
    }

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        fixed (byte* d = data)
        fixed (uint* l = lens)
        {
            var rc = Native.QueueSubmit(_h, tag, d, l, (uint)lens.Length);
            if (rc == Native.ErrFull) return false;
            if (rc != 0) throw new InvalidOperationException($"spike_q_submit: {rc}");
            return true;
        }
    }

    public int Wait(Span<Cqe> output)
    {
        fixed (Cqe* o = output)
        {
            var n = Native.QueuePoll(_h, o, (uint)output.Length);
            if (n != 0) return Check(n);
            if (_maxSpin > 0)
            {
                var start = Stopwatch.GetTimestamp();
                var budget = _spin.Budget;
                while (Stopwatch.GetTimestamp() - start < budget)
                {
                    n = Native.QueuePoll(_h, o, (uint)output.Length);
                    if (n != 0)
                    {
                        _spin.Record(Stopwatch.GetTimestamp() - start);
                        return Check(n);
                    }
                    Thread.SpinWait(1);
                }
                n = Native.QueueWait(_h, o, (uint)output.Length);
                _spin.Record(Stopwatch.GetTimestamp() - start);
                return Check(n);
            }
            return Check(Native.QueueWait(_h, o, (uint)output.Length));
        }
    }

    private static int Check(int n) => n >= 0 ? n : throw new InvalidOperationException($"spike_q_poll/wait: {n}");

    public void Dispose()
    {
        if (_h != 0) Native.QueueDestroy(_h);
        _h = 0;
    }
}

/// <summary>
/// The platform option: the engine calls an <c>[UnmanagedCallersOnly]</c> method for every completion, on its own
/// thread. The method copies the completion into a single-producer single-consumer array the caller reads; a waiting
/// caller sleeps on a <see cref="ManualResetEventSlim"/> with no spinning of its own (the event policy), or first spins
/// with the same adaptive budget as the other designs (spin-then-park).
/// </summary>
public sealed unsafe class CallbackTransport : ITransport
{
    private sealed class Inbox(int capacity)
    {
        public readonly Cqe[] Items = new Cqe[capacity];
        public readonly int Mask = capacity - 1;
        public long Head;
        public long Tail;
        public int Waiting;
        public readonly ManualResetEventSlim Signal = new(false, 0);
    }

    private nint _h;
    private readonly Inbox _inbox;
    private GCHandle _self;

    private readonly long _maxSpin;
    private SpinBudget _spin;

    /// <param name="callerSpinNs">0: the event policy; otherwise spin up to this long on the inbox before sleeping.</param>
    public CallbackTransport(uint entries, EngineConfig config, uint callerSpinNs = 0)
    {
        _maxSpin = SpinBudget.TicksFromNs(callerSpinNs);
        _spin = new SpinBudget(_maxSpin);
        _inbox = new Inbox((int)entries);
        _self = GCHandle.Alloc(_inbox);
        _h = Native.CallbackCreate(entries, &config, &OnComplete, GCHandle.ToIntPtr(_self));
        if (_h == 0)
        {
            _self.Free();
            throw new InvalidOperationException("spike_cb_create failed");
        }
    }

    [UnmanagedCallersOnly]
    private static void OnComplete(nint context, Cqe* c)
    {
        var inbox = (Inbox)GCHandle.FromIntPtr(context).Target!;
        var tail = inbox.Tail;
        // The caller keeps at most `entries` statements outstanding, so the array never overflows.
        inbox.Items[(int)(tail & inbox.Mask)] = *c;
        Volatile.Write(ref inbox.Tail, tail + 1);
        Native.FullFence();
        if (Volatile.Read(ref inbox.Waiting) != 0) inbox.Signal.Set();
    }

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        fixed (byte* d = data)
        fixed (uint* l = lens)
        {
            var rc = Native.QueueSubmit(_h, tag, d, l, (uint)lens.Length);
            if (rc == Native.ErrFull) return false;
            if (rc != 0) throw new InvalidOperationException($"spike_q_submit: {rc}");
            return true;
        }
    }

    public int Wait(Span<Cqe> output)
    {
        var n = Drain(output);
        if (n > 0) return n;
        var start = Stopwatch.GetTimestamp();
        if (_maxSpin > 0)
        {
            var budget = _spin.Budget;
            while (Stopwatch.GetTimestamp() - start < budget)
            {
                if (Volatile.Read(ref _inbox.Tail) != _inbox.Head)
                {
                    _spin.Record(Stopwatch.GetTimestamp() - start);
                    return Drain(output);
                }
                Thread.SpinWait(1);
            }
        }
        _inbox.Signal.Reset();
        Volatile.Write(ref _inbox.Waiting, 1);
        Native.FullFence();
        while ((n = Drain(output)) == 0) _inbox.Signal.Wait();
        Volatile.Write(ref _inbox.Waiting, 0);
        if (_maxSpin > 0) _spin.Record(Stopwatch.GetTimestamp() - start);
        return n;
    }

    private int Drain(Span<Cqe> output)
    {
        var tail = Volatile.Read(ref _inbox.Tail);
        var head = _inbox.Head;
        var n = 0;
        while (head != tail && n < output.Length)
        {
            output[n++] = _inbox.Items[(int)(head & _inbox.Mask)];
            head++;
        }
        Volatile.Write(ref _inbox.Head, head);
        return n;
    }

    public void Dispose()
    {
        if (_h != 0)
        {
            Native.QueueDestroy(_h);
            _self.Free();
            _inbox.Signal.Dispose();
        }
        _h = 0;
    }
}

/// <summary>Candidates 1 and 2: the SQ/CQ ring protocol of <c>rings.rs</c>, written against the shared block.</summary>
public sealed unsafe class RingTransport : ITransport
{
    private const int OffSqTail = 128, OffSqHead = 256, OffCqTail = 384, OffCqHead = 512;
    private const int OffEngineSleeping = 640;
    private const uint Magic = 0x51435153; // "SQCQ" little-endian
    private const int SqeSize = 32, MaxPayload = 256;

    private nint _h;
    private readonly byte* _b;
    private readonly uint _entries, _mask;
    private readonly byte* _sq, _cq, _payload;
    private uint _sqTail, _cqHead;
    private readonly long _maxSpin;
    private SpinBudget _spin;

    public RingTransport(uint entries, EngineConfig config, uint callerSpinNs)
    {
        _h = Native.RingCreate(entries, &config);
        if (_h == 0) throw new InvalidOperationException("spike_ring_create failed");
        _b = Native.RingBase(_h);
        var cfg = (uint*)_b;
        if (cfg[0] != Magic || cfg[1] != 1) throw new InvalidOperationException("unknown ring layout");
        _entries = cfg[2];
        _mask = _entries - 1;
        _sq = _b + cfg[4];
        _cq = _b + cfg[5];
        _payload = _b + cfg[6];
        _maxSpin = SpinBudget.TicksFromNs(callerSpinNs);
        _spin = new SpinBudget(_maxSpin);
    }

    private ref uint At(int offset) => ref *(uint*)(_b + offset);

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        var n = (uint)lens.Length;
        var head = Volatile.Read(ref At(OffSqHead));
        if (_sqTail - head + n > _entries) return false;
        var at = 0;
        for (var i = 0u; i < n; i++)
        {
            var slot = _sqTail & _mask;
            var len = (int)lens[(int)i];
            var sqe = _sq + slot * SqeSize;
            *(ulong*)sqe = tag;
            *(uint*)(sqe + 8) = 0;
            *(uint*)(sqe + 12) = i + 1 < n ? Cqe.FlagMore : 0u;
            *(uint*)(sqe + 16) = (uint)len;
            data.Slice(at, len).CopyTo(new Span<byte>(_payload + slot * MaxPayload, len));
            at += len;
            _sqTail++;
        }
        Volatile.Write(ref At(OffSqTail), _sqTail);
        Native.FullFence();
        if (Volatile.Read(ref At(OffEngineSleeping)) != 0) Native.RingDoorbell(_h);
        return true;
    }

    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    private int Reap(Span<Cqe> output)
    {
        var tail = Volatile.Read(ref At(OffCqTail));
        var n = 0;
        while (_cqHead != tail && n < output.Length)
        {
            output[n++] = *(Cqe*)(_cq + (_cqHead & _mask) * 32);
            _cqHead++;
        }
        if (n > 0) Volatile.Write(ref At(OffCqHead), _cqHead);
        return n;
    }

    public int Wait(Span<Cqe> output)
    {
        var n = Reap(output);
        if (n > 0) return n;
        if (_maxSpin > 0)
        {
            var start = Stopwatch.GetTimestamp();
            var budget = _spin.Budget;
            while (Stopwatch.GetTimestamp() - start < budget)
            {
                if (Volatile.Read(ref At(OffCqTail)) != _cqHead)
                {
                    _spin.Record(Stopwatch.GetTimestamp() - start);
                    return Reap(output);
                }
                Thread.SpinWait(1);
            }
            Native.RingWait(_h);
            _spin.Record(Stopwatch.GetTimestamp() - start);
            return Reap(output);
        }
        Native.RingWait(_h);
        return Reap(output);
    }

    public void Dispose()
    {
        if (_h != 0) Native.RingDestroy(_h);
        _h = 0;
    }
}

/// <summary>Candidate 3: the in-place slot protocol of <c>inplace.rs</c>.</summary>
public sealed unsafe class InPlaceTransport : ITransport
{
    private const uint Free = 0, Request = 1, Done = 2, Follower = 3;
    private const uint Magic = 0x4C504E49; // "INPL" little-endian
    private const int OffEngineSleeping = 128, OffDoneCount = 384;
    private const int SlotSize = 64, MaxPayload = 256;

    private nint _h;
    private readonly byte* _b, _slots, _payload;
    private readonly uint _count, _mask;
    private uint _cursor;
    private readonly (uint First, uint N)[] _outstanding;
    private int _outstandingCount;
    private readonly long _maxSpin;
    private SpinBudget _spin;

    public InPlaceTransport(uint slots, EngineConfig config, uint callerSpinNs)
    {
        _h = Native.InPlaceCreate(slots, &config);
        if (_h == 0) throw new InvalidOperationException("spike_inplace_create failed");
        _b = Native.InPlaceBase(_h);
        var cfg = (uint*)_b;
        if (cfg[0] != Magic || cfg[1] != 1) throw new InvalidOperationException("unknown in-place layout");
        _count = cfg[2];
        _mask = _count - 1;
        _slots = _b + cfg[4];
        _payload = _b + cfg[5];
        _outstanding = new (uint, uint)[_count];
        _maxSpin = SpinBudget.TicksFromNs(callerSpinNs);
        _spin = new SpinBudget(_maxSpin);
    }

    private byte* Slot(uint i) => _slots + (i & _mask) * SlotSize;

    private static ref uint State(byte* slot) => ref *(uint*)slot;

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        var n = (uint)lens.Length;
        for (var k = 0u; k < n; k++)
            if (Volatile.Read(ref State(Slot(_cursor + k))) != Free) return false;
        var first = _cursor;
        // Followers first, the first slot last: its Release store of Request publishes the whole entry.
        var offsets = 0;
        Span<int> starts = stackalloc int[(int)n];
        for (var k = 0; k < n; k++)
        {
            starts[k] = offsets;
            offsets += (int)lens[k];
        }
        for (var k = (int)n - 1; k >= 0; k--)
        {
            var i = first + (uint)k;
            var s = Slot(i);
            var len = (int)lens[k];
            *(uint*)(s + 4) = (uint)k + 1 < n ? Cqe.FlagMore : 0u;
            *(ulong*)(s + 8) = tag;
            *(ulong*)(s + 16) = 0;
            *(uint*)(s + 24) = (uint)len;
            *(uint*)(s + 28) = k == 0 ? n : 0u;
            data.Slice(starts[k], len).CopyTo(new Span<byte>(_payload + (i & _mask) * MaxPayload, len));
            if (k > 0) State(s) = Follower;
        }
        Volatile.Write(ref State(Slot(first)), Request);
        _cursor = first + n;
        _outstanding[_outstandingCount++] = (first, n);
        Native.FullFence();
        if (Volatile.Read(ref *(uint*)(_b + OffEngineSleeping)) != 0) Native.InPlaceDoorbell(_h);
        return true;
    }

    private int Reap(Span<Cqe> output)
    {
        var found = 0;
        var k = 0;
        while (k < _outstandingCount)
        {
            var (first, n) = _outstanding[k];
            var head = Slot(first);
            if (Volatile.Read(ref State(head)) != Done || found + n > output.Length)
            {
                k++;
                continue;
            }
            var tag = *(ulong*)(head + 8);
            for (var j = 0u; j < n; j++)
            {
                output[found++] = new Cqe
                {
                    Tag = tag,
                    Result = *(ulong*)(Slot(first + j) + 16),
                    Index = j,
                    Flags = j + 1 < n ? Cqe.FlagMore : 0u,
                };
            }
            for (var j = (int)n - 1; j >= 0; j--) Volatile.Write(ref State(Slot(first + (uint)j)), Free);
            _outstanding[k] = _outstanding[--_outstandingCount];
        }
        return found;
    }

    public int Wait(Span<Cqe> output)
    {
        var start = Stopwatch.GetTimestamp();
        var seen = Volatile.Read(ref *(uint*)(_b + OffDoneCount));
        var n = Reap(output);
        if (n > 0 || _outstandingCount == 0) return n;
        if (_maxSpin > 0)
        {
            var budget = _spin.Budget;
            while (Stopwatch.GetTimestamp() - start < budget)
            {
                if (Volatile.Read(ref *(uint*)(_b + OffDoneCount)) != seen)
                {
                    _spin.Record(Stopwatch.GetTimestamp() - start);
                    return Reap(output);
                }
                Thread.SpinWait(1);
            }
        }
        Native.InPlaceWait(_h, seen);
        if (_maxSpin > 0) _spin.Record(Stopwatch.GetTimestamp() - start);
        return Reap(output);
    }

    public void Dispose()
    {
        if (_h != 0) Native.InPlaceDestroy(_h);
        _h = 0;
    }
}

/// <summary>The kernel round trip: io_uring NOP (Linux) or an IOCP post (Windows), on the calling thread.</summary>
public sealed class KernelRoundTrip : IRoundTrip
{
    private nint _h = Native.RoundTripCreate();

    public bool Available => _h != 0;

    public void Once()
    {
        if (Native.RoundTripOnce(_h) != 0) throw new InvalidOperationException("spike_rival_roundtrip_once failed");
    }

    public void Dispose()
    {
        if (_h != 0) Native.RoundTripDestroy(_h);
        _h = 0;
    }
}

/// <summary>The kernel hand-off: a no-op to an engine thread waiting in the kernel, and back.</summary>
public sealed class KernelHandoff(int engineCpu) : IRoundTrip
{
    private nint _h = Native.HandoffCreate(engineCpu);

    public bool Available => _h != 0;

    public void Once()
    {
        if (Native.HandoffOnce(_h) != 0) throw new InvalidOperationException("spike_rival_handoff_once failed");
    }

    public void Dispose()
    {
        if (_h != 0) Native.HandoffDestroy(_h);
        _h = 0;
    }
}
