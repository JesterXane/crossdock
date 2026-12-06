using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using System.Text;

namespace Crossdock.TermRecord.Recording;

/// <summary>
/// Captures through a Linux pseudo-terminal (glibc). The command runs in its own session with the pty as its standard
/// input, output and error; this tool reads the master side.
/// </summary>
/// <remarks>
/// <para>
/// The pty comes from posix_openpt, grantpt and unlockpt, and gets the recording's size (TIOCSWINSZ). The command starts
/// with posix_spawnp: POSIX_SPAWN_SETSID puts it in a session of its own, and its first file action opens the pty's
/// terminal side as descriptor 0 (O_NOCTTY); descriptors 1 and 2 are copies. The pty is deliberately not the session's
/// controlling terminal: when a session leader with a controlling terminal exits, the kernel hangs up or signals that
/// terminal, and on Linux CI the command's last output was lost at that moment. Without one, the command's exit is
/// only a close of its descriptors. (A program that opens /dev/tty gets ENXIO.)
/// Signal dispositions are reset to their defaults and the signal mask is cleared, so the command does not inherit the
/// .NET runtime's settings. The master is close-on-exec, so the command does not hold it.
/// </para>
/// <para>
/// This tool holds its own descriptor of the terminal side until the command has exited and the master has been quiet
/// for a moment, so output still on its way through the kernel is not lost; see <see cref="PtyReader"/>. Output then
/// ends at EIO, when no one holds the terminal side. A command may leave a background process holding it (a build
/// server, for example), so reading also stops after <see cref="DrainIdleMs"/> without output.
/// </para>
/// </remarks>
internal sealed partial class UnixPseudoTerminal : CapturedProcess
{
    private const string LibC = "libc.so.6";
    private const int ORdWr = 0x2;
    private const int ONoCtty = 0x100;
    private const int OCloExec = 0x80000;
    private const ulong TiocSWinSz = 0x5414;
    private const short PosixSpawnSetSigDef = 0x04;
    private const short PosixSpawnSetSigMask = 0x08;
    private const short PosixSpawnSetSid = 0x80;
    private const short PollIn = 0x1;
    private const int EIntr = 4;
    private const int SigKill = 9;

    /// <summary>How long reading goes on without output once the command has exited.</summary>
    internal const int DrainIdleMs = 300;

    private static readonly Lazy<bool> Available = new(() =>
        OperatingSystem.IsLinux() && NativeLibrary.TryLoad(LibC, out var handle) &&
        NativeLibrary.TryGetExport(handle, "posix_spawn_file_actions_addchdir_np", out _));

    private readonly Lock _lock = new();
    private readonly int _pid;
    private int _master;
    private int _terminal;
    private Task<int> _completion = Task.FromResult(0);
    private volatile bool _exited;

    private UnixPseudoTerminal(int master, int terminal, int pid)
    {
        _master = master;
        _terminal = terminal;
        _pid = pid;
    }

    [SupportedOSPlatformGuard("linux")]
    public static bool IsSupported => OperatingSystem.IsLinux() && Available.Value;

    public override CaptureKind Kind => CaptureKind.PseudoTerminal;

    public override Task<int> Completion => _completion;

    [SupportedOSPlatform("linux")]
    public static UnixPseudoTerminal Start(ProcessLaunch launch, Action<string> output)
    {
        var master = posix_openpt(ORdWr | ONoCtty | OCloExec);
        if (master < 0)
            throw new Win32Exception(Marshal.GetLastPInvokeError(), "posix_openpt failed.");

        string terminalPath;
        int terminal;
        try
        {
            if (grantpt(master) != 0 || unlockpt(master) != 0)
                throw new Win32Exception(Marshal.GetLastPInvokeError(), "grantpt or unlockpt failed.");
            terminalPath = TerminalName(master);
            var size = new WinSize { Rows = checked((ushort)launch.Rows), Columns = checked((ushort)launch.Columns) };
            if (ioctl(master, TiocSWinSz, ref size) != 0)
                throw new Win32Exception(Marshal.GetLastPInvokeError(), "Setting the terminal size failed.");
            // This tool holds the terminal side open too until the command exits, so the master never sees it closed
            // before the command has opened it.
            terminal = open(terminalPath, ORdWr | ONoCtty | OCloExec, 0);
            if (terminal < 0)
                throw new Win32Exception(Marshal.GetLastPInvokeError(), $"Opening {terminalPath} failed.");
        }
        catch
        {
            _ = close(master);
            throw;
        }

        int pid;
        try
        {
            pid = Spawn(launch, terminalPath);
        }
        catch
        {
            _ = close(terminal);
            _ = close(master);
            throw;
        }

        var pty = new UnixPseudoTerminal(master, terminal, pid);
        var exited = Task.Factory.StartNew(pty.WaitForExit, CancellationToken.None, TaskCreationOptions.LongRunning,
            TaskScheduler.Default);
        var reading = Task.Factory.StartNew(() => pty.Pump(output), CancellationToken.None,
            TaskCreationOptions.LongRunning, TaskScheduler.Default);
        pty._completion = Finish(exited, reading);
        return pty;
    }

    private static async Task<int> Finish(Task<int> exited, Task reading)
    {
        var exitCode = await exited;
        await reading;
        return exitCode;
    }

    private static unsafe string TerminalName(int master)
    {
        var buffer = stackalloc byte[256];
        var error = ptsname_r(master, buffer, 256);
        if (error != 0)
            throw new Win32Exception(error, "ptsname_r failed.");
        return Marshal.PtrToStringUTF8((IntPtr)buffer) ?? throw new InvalidOperationException("ptsname_r returned no name.");
    }

    private static unsafe int Spawn(ProcessLaunch launch, string terminalPath)
    {
        // posix_spawn_file_actions_t is 80 bytes and posix_spawnattr_t 336 on 64-bit glibc; sigset_t is 128.
        // Generous buffers keep this independent of the exact sizes.
        var actions = Marshal.AllocHGlobal(1024);
        var attributes = Marshal.AllocHGlobal(1024);
        var signals = Marshal.AllocHGlobal(256);
        var argv = NullTerminatedArray(launch.Arguments);
        var envp = NullTerminatedArray(launch.Environment.Select(e => $"{e.Key}={e.Value}").ToList());
        try
        {
            Check(posix_spawn_file_actions_init(actions), "posix_spawn_file_actions_init");
            Check(posix_spawnattr_init(attributes), "posix_spawnattr_init");
            try
            {
                Check(posix_spawn_file_actions_addopen(actions, 0, terminalPath, ORdWr | ONoCtty, 0), "posix_spawn_file_actions_addopen");
                Check(posix_spawn_file_actions_adddup2(actions, 0, 1), "posix_spawn_file_actions_adddup2");
                Check(posix_spawn_file_actions_adddup2(actions, 0, 2), "posix_spawn_file_actions_adddup2");
                Check(posix_spawn_file_actions_addchdir_np(actions, launch.WorkingDirectory), "posix_spawn_file_actions_addchdir_np");

                Check(posix_spawnattr_setflags(attributes, PosixSpawnSetSid | PosixSpawnSetSigDef | PosixSpawnSetSigMask), "posix_spawnattr_setflags");
                _ = sigfillset(signals);
                Check(posix_spawnattr_setsigdefault(attributes, signals), "posix_spawnattr_setsigdefault");
                _ = sigemptyset(signals);
                Check(posix_spawnattr_setsigmask(attributes, signals), "posix_spawnattr_setsigmask");

                var error = posix_spawnp(out var pid, launch.Arguments[0], actions, attributes, argv, envp);
                if (error != 0)
                    throw new Win32Exception(error, $"'{launch.Arguments[0]}' did not start: {new Win32Exception(error).Message}");
                return pid;
            }
            finally
            {
                _ = posix_spawnattr_destroy(attributes);
                _ = posix_spawn_file_actions_destroy(actions);
            }
        }
        finally
        {
            FreeArray(envp);
            FreeArray(argv);
            Marshal.FreeHGlobal(signals);
            Marshal.FreeHGlobal(attributes);
            Marshal.FreeHGlobal(actions);
        }
    }

    private static void Check(int error, string function)
    {
        if (error != 0)
            throw new Win32Exception(error, $"{function} failed.");
    }

    private static IntPtr NullTerminatedArray(IReadOnlyList<string> values)
    {
        var array = Marshal.AllocHGlobal(IntPtr.Size * (values.Count + 1));
        for (var i = 0; i < values.Count; i++)
            Marshal.WriteIntPtr(array, i * IntPtr.Size, Marshal.StringToCoTaskMemUTF8(values[i]));
        Marshal.WriteIntPtr(array, values.Count * IntPtr.Size, IntPtr.Zero);
        return array;
    }

    private static void FreeArray(IntPtr array)
    {
        for (var i = 0; ; i++)
        {
            var value = Marshal.ReadIntPtr(array, i * IntPtr.Size);
            if (value == IntPtr.Zero)
                break;
            Marshal.FreeCoTaskMem(value);
        }

        Marshal.FreeHGlobal(array);
    }

    private int WaitForExit()
    {
        int status;
        while (waitpid(_pid, out status, 0) < 0)
        {
            var error = Marshal.GetLastPInvokeError();
            if (error != EIntr)
                throw new Win32Exception(error, "waitpid failed.");
        }

        _exited = true;
        // Exited normally: the exit status; killed by a signal: 128 + the signal, as shells report it.
        return (status & 0x7F) == 0 ? (status >> 8) & 0xFF : 128 + (status & 0x7F);
    }

    private void Pump(Action<string> output) => PtyReader.ReadAll(new Master(this), () => _exited, ReleaseTerminalSide, output);

    /// <summary>Closes this tool's own descriptor of the terminal side, so the master reads EIO once the command's are closed.</summary>
    private void ReleaseTerminalSide()
    {
        lock (_lock)
        {
            if (_terminal >= 0)
                _ = close(_terminal);
            _terminal = -1;
        }
    }

    /// <summary>The master side of this terminal, as <see cref="PtyReader"/> reads it.</summary>
    private sealed class Master(UnixPseudoTerminal terminal) : IPtyMaster
    {
        public int Poll(int timeoutMs, out PtyEvents events)
        {
            var descriptor = new PollFd { Descriptor = terminal._master, Events = PollIn };
            var ready = poll(ref descriptor, 1, timeoutMs);
            events = (PtyEvents)descriptor.Returned;
            return ready < 0 && Marshal.GetLastPInvokeError() == EIntr ? PtyReader.Interrupted : ready;
        }

        public unsafe int Read(Span<byte> buffer)
        {
            nint read;
            fixed (byte* pointer = buffer)
                read = ReadNative(terminal._master, pointer, buffer.Length);
            if (read < 0)
                return Marshal.GetLastPInvokeError() == EIntr ? PtyReader.Interrupted : 0;
            return (int)read;
        }
    }

    public override void WriteInput(string text)
    {
        var bytes = Encoding.UTF8.GetBytes(text);
        lock (_lock)
        {
            if (_master < 0)
                return;
            unsafe
            {
                fixed (byte* pointer = bytes)
                    _ = WriteNative(_master, pointer, bytes.Length);
            }
        }
    }

    public override void Kill()
    {
        if (!_exited)
            _ = kill(-_pid, SigKill); // The whole session's process group: the command leads it.
    }

    public override void Dispose()
    {
        lock (_lock)
        {
            if (_master >= 0)
                _ = close(_master);
            _master = -1;
            if (_terminal >= 0)
                _ = close(_terminal);
            _terminal = -1;
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WinSize
    {
        public ushort Rows;
        public ushort Columns;
        public ushort XPixels;
        public ushort YPixels;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PollFd
    {
        public int Descriptor;
        public short Events;
        public short Returned;
    }

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int posix_openpt(int flags);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int grantpt(int fd);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int unlockpt(int fd);

    [LibraryImport(LibC)]
    private static unsafe partial int ptsname_r(int fd, byte* buffer, nint length);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int ioctl(int fd, ulong request, ref WinSize size);

    [LibraryImport(LibC)]
    private static partial int posix_spawn_file_actions_init(IntPtr actions);

    [LibraryImport(LibC)]
    private static partial int posix_spawn_file_actions_destroy(IntPtr actions);

    [LibraryImport(LibC, StringMarshalling = StringMarshalling.Utf8)]
    private static partial int posix_spawn_file_actions_addopen(IntPtr actions, int fd, string path, int flags, uint mode);

    [LibraryImport(LibC)]
    private static partial int posix_spawn_file_actions_adddup2(IntPtr actions, int fd, int newFd);

    [LibraryImport(LibC, StringMarshalling = StringMarshalling.Utf8)]
    private static partial int posix_spawn_file_actions_addchdir_np(IntPtr actions, string path);

    [LibraryImport(LibC)]
    private static partial int posix_spawnattr_init(IntPtr attributes);

    [LibraryImport(LibC)]
    private static partial int posix_spawnattr_destroy(IntPtr attributes);

    [LibraryImport(LibC)]
    private static partial int posix_spawnattr_setflags(IntPtr attributes, short flags);

    [LibraryImport(LibC)]
    private static partial int posix_spawnattr_setsigdefault(IntPtr attributes, IntPtr signals);

    [LibraryImport(LibC)]
    private static partial int posix_spawnattr_setsigmask(IntPtr attributes, IntPtr signals);

    [LibraryImport(LibC)]
    private static partial int sigfillset(IntPtr signals);

    [LibraryImport(LibC)]
    private static partial int sigemptyset(IntPtr signals);

    [LibraryImport(LibC, StringMarshalling = StringMarshalling.Utf8)]
    private static partial int posix_spawnp(out int pid, string file, IntPtr actions, IntPtr attributes, IntPtr argv, IntPtr envp);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int waitpid(int pid, out int status, int options);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int poll(ref PollFd fds, ulong count, int timeoutMs);

    [LibraryImport(LibC, EntryPoint = "read", SetLastError = true)]
    private static unsafe partial nint ReadNative(int fd, byte* buffer, nint count);

    [LibraryImport(LibC, EntryPoint = "write", SetLastError = true)]
    private static unsafe partial nint WriteNative(int fd, byte* buffer, nint count);

    [LibraryImport(LibC, SetLastError = true, StringMarshalling = StringMarshalling.Utf8)]
    private static partial int open(string path, int flags, uint mode);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int close(int fd);

    [LibraryImport(LibC, SetLastError = true)]
    private static partial int kill(int pid, int signal);
}
