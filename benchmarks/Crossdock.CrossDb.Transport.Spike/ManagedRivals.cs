using System.IO.Hashing;
using System.Threading.Channels;
using Disruptor;

namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>
/// The managed rivals. Each runs the same engine work (<c>xxh3-64</c>, seed 0, of every statement's payload) on a
/// pinned .NET thread, so they show what a transport inside .NET alone costs, with no FFI at all.
/// </summary>
internal static class EngineWork
{
    public static ulong Execute(ReadOnlySpan<byte> payload) => XxHash3.HashToUInt64(payload);

    public static void PinOnce(ref bool pinned, int cpu)
    {
        if (pinned || cpu < 0) return;
        if (Native.PinCurrentThread(cpu) != 0) throw new InvalidOperationException($"pinning the engine to {cpu} failed");
        pinned = true;
    }
}

/// <summary>
/// <c>System.Threading.Channels</c>: a bounded single-reader single-writer channel each way. Payloads go through a
/// preallocated arena indexed by statement number, so no statement allocates.
/// </summary>
public sealed class ChannelsTransport : ITransport
{
    private readonly record struct Req(ulong Tag, uint Index, uint Flags, int Len, int Slot);

    private readonly Channel<Req> _sq;
    private readonly Channel<Cqe> _cq;
    private readonly byte[] _arena;
    private readonly int _mask;
    private long _next;
    private int _outstanding;
    private readonly int _capacity;
    private readonly Thread _engine;

    public ChannelsTransport(int capacity, int engineCpu)
    {
        _capacity = capacity;
        _mask = capacity - 1;
        _arena = new byte[capacity * 256];
        var options = new BoundedChannelOptions(capacity)
        {
            SingleReader = true,
            SingleWriter = true,
            FullMode = BoundedChannelFullMode.Wait,
            AllowSynchronousContinuations = false,
        };
        _sq = Channel.CreateBounded<Req>(options);
        _cq = Channel.CreateBounded<Cqe>(options);
        _engine = new Thread(() => Run(engineCpu)) { IsBackground = true, Name = "channels-engine" };
        _engine.Start();
    }

    private void Run(int cpu)
    {
        var pinned = false;
        EngineWork.PinOnce(ref pinned, cpu);
        var reader = _sq.Reader;
        var writer = _cq.Writer;
        while (true)
        {
            while (reader.TryRead(out var r))
            {
                var result = EngineWork.Execute(_arena.AsSpan(r.Slot * 256, r.Len));
                var c = new Cqe { Tag = r.Tag, Result = result, Index = r.Index, Flags = r.Flags };
                // The caller keeps at most `capacity` statements outstanding, so this never waits.
                if (!writer.TryWrite(c)) writer.WriteAsync(c).AsTask().Wait();
            }
            if (!reader.WaitToReadAsync().AsTask().Result) return;
        }
    }

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        if (_outstanding + lens.Length > _capacity) return false;
        var at = 0;
        for (var i = 0; i < lens.Length; i++)
        {
            var slot = (int)(_next++ & _mask);
            var len = (int)lens[i];
            data.Slice(at, len).CopyTo(_arena.AsSpan(slot * 256, len));
            at += len;
            var flags = i + 1 < lens.Length ? Cqe.FlagMore : 0u;
            if (!_sq.Writer.TryWrite(new Req(tag, (uint)i, flags, len, slot)))
                throw new InvalidOperationException("the submission channel is full");
        }
        _outstanding += lens.Length;
        return true;
    }

    public int Wait(Span<Cqe> output)
    {
        var reader = _cq.Reader;
        var n = 0;
        while (true)
        {
            while (n < output.Length && reader.TryRead(out var c)) output[n++] = c;
            if (n > 0)
            {
                _outstanding -= n;
                return n;
            }
            reader.WaitToReadAsync().AsTask().Wait();
        }
    }

    public void Dispose()
    {
        _sq.Writer.TryComplete();
        _engine.Join();
    }
}

/// <summary>
/// Disruptor-net (the <c>Disruptor</c> package): a single-producer ring buffer to an event handler on the engine
/// thread, and a second ring buffer back, which the caller reads with an <see cref="EventPoller{T}"/>. The forward
/// wait strategy is <see cref="BusySpinWaitStrategy"/> (Disruptor's lowest-latency setting) or
/// <see cref="YieldingWaitStrategy"/>; the caller polls the return ring the same way: busy-spinning, or spinning then
/// yielding (<see cref="SpinWait"/>).
/// </summary>
public sealed class DisruptorTransport : ITransport
{
    public sealed class Req
    {
        public ulong Tag;
        public uint Index;
        public uint Flags;
        public int Len;
        public readonly byte[] Payload = new byte[256];
    }

    public sealed class Done
    {
        public Cqe Value;
    }

    private sealed class Handler(RingBuffer<Done> back, int cpu) : IEventHandler<Req>
    {
        private bool _pinned;

        public void OnEvent(Req data, long sequence, bool endOfBatch)
        {
            EngineWork.PinOnce(ref _pinned, cpu);
            var result = EngineWork.Execute(data.Payload.AsSpan(0, data.Len));
            using var scope = back.PublishEvent();
            scope.Event().Value = new Cqe { Tag = data.Tag, Result = result, Index = data.Index, Flags = data.Flags };
        }
    }

    private readonly Disruptor.Dsl.Disruptor<Req> _disruptor;
    private readonly RingBuffer<Req> _forward;
    private readonly EventPoller<Done> _poller;
    private readonly int _capacity;
    private readonly bool _busySpin;
    private int _outstanding;
    private Cqe[] _target = [];
    private readonly EventPoller.Handler<Done> _onDone;
    private int _filled;

    public DisruptorTransport(int capacity, int engineCpu, bool busySpin)
    {
        _capacity = capacity;
        _busySpin = busySpin;
        // Cached once: a method group converted on every poll would allocate a delegate per call.
        _onDone = OnDone;
        var back = RingBuffer<Done>.CreateSingleProducer(() => new Done(), capacity, new BusySpinWaitStrategy());
        _poller = back.NewPoller();
        back.AddGatingSequences(_poller.Sequence);
        IWaitStrategy wait = busySpin ? new BusySpinWaitStrategy() : new YieldingWaitStrategy();
        _disruptor = new Disruptor.Dsl.Disruptor<Req>(
            () => new Req(), capacity, TaskScheduler.Default, Disruptor.Dsl.ProducerType.Single, wait);
        _disruptor.HandleEventsWith(new Handler(back, engineCpu));
        _forward = _disruptor.Start();
    }

    public bool Submit(ulong tag, ReadOnlySpan<byte> data, ReadOnlySpan<uint> lens)
    {
        if (_outstanding + lens.Length > _capacity) return false;
        var at = 0;
        for (var i = 0; i < lens.Length; i++)
        {
            var len = (int)lens[i];
            using var scope = _forward.PublishEvent();
            var e = scope.Event();
            e.Tag = tag;
            e.Index = (uint)i;
            e.Flags = i + 1 < lens.Length ? Cqe.FlagMore : 0u;
            e.Len = len;
            data.Slice(at, len).CopyTo(e.Payload);
            at += len;
        }
        _outstanding += lens.Length;
        return true;
    }

    private bool OnDone(Done d, long sequence, bool endOfBatch)
    {
        _target[_filled++] = d.Value;
        return _filled < _target.Length;
    }

    public int Wait(Span<Cqe> output)
    {
        if (_target.Length != output.Length) _target = new Cqe[output.Length];
        _filled = 0;
        var spin = new SpinWait();
        while (true)
        {
            _poller.Poll(_onDone);
            if (_filled > 0) break;
            if (_busySpin) Thread.SpinWait(1);
            else spin.SpinOnce(sleep1Threshold: -1);
        }
        _target.AsSpan(0, _filled).CopyTo(output);
        _outstanding -= _filled;
        return _filled;
    }

    public void Dispose() => _disruptor.Halt();
}
