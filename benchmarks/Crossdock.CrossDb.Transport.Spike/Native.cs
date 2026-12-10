using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>The engine's run settings; the layout of the Rust <c>EngineConfig</c> (<c>engine.rs</c>).</summary>
[StructLayout(LayoutKind.Sequential)]
public struct EngineConfig
{
    public int Cpu;
    public uint Hold;
    public uint MaxDelayNs;
    public uint MaxSpinNs;
    public ulong Seed;

    public static EngineConfig Plain(int cpu, uint maxSpinNs) =>
        new() { Cpu = cpu, Hold = 0, MaxDelayNs = 0, MaxSpinNs = maxSpinNs, Seed = 0 };
}

/// <summary>A completion; the layout of the Rust <c>Cqe</c> (<c>mem.rs</c>), 32 bytes.</summary>
[StructLayout(LayoutKind.Sequential, Size = 32)]
public struct Cqe
{
    public ulong Tag;
    public ulong Result;
    public uint Index;
    public uint Flags;
    public ulong Reserved;

    public const uint FlagMore = 1;
}

/// <summary>A logical processor's core; the layout of the Rust <c>CoreInfo</c> (<c>topology.rs</c>).</summary>
[StructLayout(LayoutKind.Sequential)]
public struct CoreInfo
{
    public int Sibling;
    public int EfficiencyClass;
}

/// <summary>
/// The exports of <c>crossdb/testing/crossdb-ffi-spike</c> (<c>ffi.rs</c>). Calls that never block and take well under a
/// microsecond carry <c>SuppressGCTransition</c>, which skips the GC-mode switch of an ordinary P/Invoke; Microsoft's
/// documentation limits it to functions that run for under 1 microsecond, make no blocking system call, do not call
/// back into the runtime, do not throw and do not "manipulate locks or other concurrency primitives"
/// ("SuppressGCTransitionAttribute", learn.microsoft.com). So only pure memory or counter reads carry it; submit,
/// the waits, the doorbells and the rivals do not.
/// </summary>
public static unsafe partial class Native
{
    private const string Lib = "crossdb_ffi_spike";

    public const int ErrFull = -4;

    [LibraryImport(Lib, EntryPoint = "spike_abi_version")]
    [SuppressGCTransition]
    public static partial uint AbiVersion();

    [LibraryImport(Lib, EntryPoint = "spike_max_payload")]
    [SuppressGCTransition]
    public static partial uint MaxPayload();

    /// <summary>The CPU counter (RDTSC or CNTVCT_EL0) used for every per-operation stamp.</summary>
    [LibraryImport(Lib, EntryPoint = "spike_ticks")]
    [SuppressGCTransition]
    public static partial ulong Ticks();

    [LibraryImport(Lib, EntryPoint = "spike_ticks_invariant")]
    public static partial int TicksInvariant();

    [LibraryImport(Lib, EntryPoint = "spike_available_cpus")]
    public static partial int AvailableCpus();

    [LibraryImport(Lib, EntryPoint = "spike_pin_current_thread")]
    public static partial int PinCurrentThread(int cpu);

    [LibraryImport(Lib, EntryPoint = "spike_core_info")]
    public static partial int CoreInfo(int cpu, CoreInfo* info);

    [LibraryImport(Lib, EntryPoint = "spike_ping_pong")]
    public static partial double PingPong(int a, int b, ulong rounds);

    [LibraryImport(Lib, EntryPoint = "spike_checksum")]
    [SuppressGCTransition]
    public static partial ulong Checksum(byte* data, uint len);

    // The proven design and the callbacks.

    [LibraryImport(Lib, EntryPoint = "spike_q_create")]
    public static partial nint QueueCreate(uint entries, EngineConfig* config);

    [LibraryImport(Lib, EntryPoint = "spike_cb_create")]
    public static partial nint CallbackCreate(
        uint entries, EngineConfig* config, delegate* unmanaged<nint, Cqe*, void> f, nint context);

    // No SuppressGCTransition: submit may wake the parked engine (Thread::unpark), and the attribute's documentation
    // forbids functions that "manipulate locks or other concurrency primitives".
    [LibraryImport(Lib, EntryPoint = "spike_q_submit")]
    public static partial int QueueSubmit(nint h, ulong tag, byte* data, uint* lens, uint count);

    [LibraryImport(Lib, EntryPoint = "spike_q_poll")]
    [SuppressGCTransition]
    public static partial int QueuePoll(nint h, Cqe* output, uint cap);

    [LibraryImport(Lib, EntryPoint = "spike_q_wait")]
    public static partial int QueueWait(nint h, Cqe* output, uint cap);

    [LibraryImport(Lib, EntryPoint = "spike_q_destroy")]
    public static partial void QueueDestroy(nint h);

    // The rings.

    [LibraryImport(Lib, EntryPoint = "spike_ring_create")]
    public static partial nint RingCreate(uint entries, EngineConfig* config);

    [LibraryImport(Lib, EntryPoint = "spike_ring_base")]
    public static partial byte* RingBase(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_ring_doorbell")]
    public static partial void RingDoorbell(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_ring_wait")]
    public static partial int RingWait(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_ring_destroy")]
    public static partial void RingDestroy(nint h);

    // In-place slots.

    [LibraryImport(Lib, EntryPoint = "spike_inplace_create")]
    public static partial nint InPlaceCreate(uint slots, EngineConfig* config);

    [LibraryImport(Lib, EntryPoint = "spike_inplace_base")]
    public static partial byte* InPlaceBase(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_inplace_doorbell")]
    public static partial void InPlaceDoorbell(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_inplace_wait")]
    public static partial int InPlaceWait(nint h, uint seen);

    [LibraryImport(Lib, EntryPoint = "spike_inplace_destroy")]
    public static partial void InPlaceDestroy(nint h);

    // The OS rivals.

    [LibraryImport(Lib, EntryPoint = "spike_rival_roundtrip_create")]
    public static partial nint RoundTripCreate();

    [LibraryImport(Lib, EntryPoint = "spike_rival_roundtrip_once")]
    public static partial int RoundTripOnce(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_rival_roundtrip_destroy")]
    public static partial void RoundTripDestroy(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_rival_handoff_create")]
    public static partial nint HandoffCreate(int cpu);

    [LibraryImport(Lib, EntryPoint = "spike_rival_handoff_once")]
    public static partial int HandoffOnce(nint h);

    [LibraryImport(Lib, EntryPoint = "spike_rival_handoff_destroy")]
    public static partial void HandoffDestroy(nint h);

    /// <summary>A full fence, the counterpart of Rust's <c>fence(SeqCst)</c> on the other side.</summary>
    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    public static void FullFence() => Interlocked.MemoryBarrier();
}
