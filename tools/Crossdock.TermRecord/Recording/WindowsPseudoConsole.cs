using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace Crossdock.TermRecord.Recording;

/// <summary>
/// Captures through a Windows pseudoconsole (ConPTY, Windows 10 1809 and later). The command runs attached to a console
/// of the recording's size; the pseudoconsole turns everything written to that console into text with escape sequences.
/// </summary>
/// <remarks>
/// <para>
/// The pseudoconsole is created with PSEUDOCONSOLE_INHERIT_CURSOR: instead of clearing the screen it asks where the
/// cursor is (CSI 6 n) and starts from there, so the command's output continues below the typed command line. The
/// recorder's live screen answers the query through <see cref="WriteInput"/>.
/// </para>
/// <para>
/// The child gets STARTF_USESTDHANDLES with no handles and inherits no handles, so it writes to the pseudoconsole even
/// when this tool's own output is redirected. When the command exits, the pseudoconsole is closed; that ends any
/// console program the command left running in it and ends the output.
/// </para>
/// </remarks>
internal sealed partial class WindowsPseudoConsole : CapturedProcess
{
    private const uint PseudoConsoleInheritCursor = 1;
    private const uint ExtendedStartupInfoPresent = 0x00080000;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const int StartfUseStdHandles = 0x00000100;
    private const uint Infinite = 0xFFFFFFFF;
    private static readonly IntPtr ProcThreadAttributePseudoConsole = 0x00020016;

    private readonly Lock _lock = new();
    private readonly FileStream _input;
    private IntPtr _pseudoConsole;
    private IntPtr _process;
    private Task<int> _completion = Task.FromResult(0);

    private WindowsPseudoConsole(IntPtr pseudoConsole, FileStream input)
    {
        _pseudoConsole = pseudoConsole;
        _input = input;
    }

    [SupportedOSPlatformGuard("windows")]
    public static bool IsSupported => OperatingSystem.IsWindowsVersionAtLeast(10, 0, 17763);

    public override CaptureKind Kind => CaptureKind.PseudoTerminal;

    public override Task<int> Completion => _completion;

    [SupportedOSPlatform("windows")]
    public static WindowsPseudoConsole Start(ProcessLaunch launch, Action<string> output)
    {
        if (!CreatePipe(out var inputRead, out var inputWrite, IntPtr.Zero, 0) ||
            !CreatePipe(out var outputRead, out var outputWrite, IntPtr.Zero, 0))
            throw new Win32Exception(Marshal.GetLastPInvokeError(), "CreatePipe failed.");

        var size = new Coord { X = checked((short)launch.Columns), Y = checked((short)launch.Rows) };
        var result = CreatePseudoConsole(size, inputRead, outputWrite, PseudoConsoleInheritCursor, out var pseudoConsole);
        // The pseudoconsole holds its own copies of its ends of the pipes.
        inputRead.Dispose();
        outputWrite.Dispose();
        if (result != 0)
        {
            inputWrite.Dispose();
            outputRead.Dispose();
            throw new Win32Exception(result, "CreatePseudoConsole failed.");
        }

        var console = new WindowsPseudoConsole(pseudoConsole, new FileStream(inputWrite, FileAccess.Write, 1));
        // Read from the start: the pseudoconsole asks for the cursor position before the command can run.
        var reading = Task.Factory.StartNew(() => Pump(outputRead, output), CancellationToken.None,
            TaskCreationOptions.LongRunning, TaskScheduler.Default);
        try
        {
            console._process = CreateProcess(launch, pseudoConsole);
        }
        catch
        {
            console.ClosePseudoConsole();
            reading.Wait();
            console.Dispose();
            throw;
        }

        var exited = Task.Factory.StartNew(console.WaitForExit, CancellationToken.None, TaskCreationOptions.LongRunning,
            TaskScheduler.Default);
        console.SetCompletion(exited, reading);
        return console;
    }

    private void SetCompletion(Task<int> exited, Task reading) => _completion = Finish(exited, reading);

    private static async Task<int> Finish(Task<int> exited, Task reading)
    {
        var exitCode = await exited;
        await reading;
        return exitCode;
    }

    private int WaitForExit()
    {
        _ = WaitForSingleObject(_process, Infinite);
        if (!GetExitCodeProcess(_process, out var exitCode))
            throw new Win32Exception(Marshal.GetLastPInvokeError(), "GetExitCodeProcess failed.");
        // Closing the pseudoconsole flushes its last output and then ends it (the reader sees the end of the pipe).
        ClosePseudoConsole();
        return unchecked((int)exitCode);
    }

    private static void Pump(SafeFileHandle outputRead, Action<string> output)
    {
        using var stream = new FileStream(outputRead, FileAccess.Read, 1);
        var sink = new Utf8Sink(output);
        var buffer = new byte[8192];
        while (true)
        {
            int read;
            try
            {
                read = stream.Read(buffer);
            }
            catch (IOException)
            {
                break;
            }

            if (read == 0)
                break;
            sink.Write(buffer.AsSpan(0, read));
        }

        sink.Flush();
    }

    private static unsafe IntPtr CreateProcess(ProcessLaunch launch, IntPtr pseudoConsole)
    {
        nint listSize = 0;
        _ = InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref listSize);
        var attributeList = Marshal.AllocHGlobal(listSize);
        var commandLine = Marshal.StringToHGlobalUni(WindowsCommandLine.Join(launch.Arguments));
        var environment = Marshal.StringToHGlobalUni(EnvironmentBlock(launch.Environment));
        try
        {
            if (!InitializeProcThreadAttributeList(attributeList, 1, 0, ref listSize))
                throw new Win32Exception(Marshal.GetLastPInvokeError(), "InitializeProcThreadAttributeList failed.");
            try
            {
                if (!UpdateProcThreadAttribute(attributeList, 0, ProcThreadAttributePseudoConsole, pseudoConsole,
                        IntPtr.Size, IntPtr.Zero, IntPtr.Zero))
                    throw new Win32Exception(Marshal.GetLastPInvokeError(), "UpdateProcThreadAttribute failed.");

                var startup = new StartupInfoEx { AttributeList = attributeList };
                startup.StartupInfo.Size = sizeof(StartupInfoEx);
                startup.StartupInfo.Flags = StartfUseStdHandles;
                if (!CreateProcessW(null, commandLine, IntPtr.Zero, IntPtr.Zero, false,
                        ExtendedStartupInfoPresent | CreateUnicodeEnvironment, environment, launch.WorkingDirectory,
                        ref startup, out var information))
                {
                    var error = Marshal.GetLastPInvokeError();
                    throw new Win32Exception(error, $"'{launch.Arguments[0]}' did not start: {new Win32Exception(error).Message}");
                }

                CloseHandle(information.Thread);
                return information.Process;
            }
            finally
            {
                DeleteProcThreadAttributeList(attributeList);
            }
        }
        finally
        {
            Marshal.FreeHGlobal(environment);
            Marshal.FreeHGlobal(commandLine);
            Marshal.FreeHGlobal(attributeList);
        }
    }

    /// <summary>A Unicode environment block: NAME=value entries sorted by name, each ended by a NUL, then one more NUL.</summary>
    internal static string EnvironmentBlock(IReadOnlyDictionary<string, string> environment)
    {
        var block = new StringBuilder();
        foreach (var (name, value) in environment.OrderBy(e => e.Key.ToUpperInvariant(), StringComparer.Ordinal))
            block.Append(name).Append('=').Append(value).Append('\0');
        if (block.Length == 0)
            block.Append('\0');
        return block.Append('\0').ToString();
    }

    public override void WriteInput(string text)
    {
        try
        {
            lock (_lock)
            {
                _input.Write(Encoding.UTF8.GetBytes(text));
                _input.Flush();
            }
        }
        catch (IOException)
        {
            // The pseudoconsole is closing.
        }
        catch (ObjectDisposedException)
        {
        }
    }

    public override void Kill()
    {
        lock (_lock)
        {
            if (_process != IntPtr.Zero)
                _ = TerminateProcess(_process, 1);
        }

        ClosePseudoConsole();
    }

    private void ClosePseudoConsole()
    {
        IntPtr pseudoConsole;
        lock (_lock)
        {
            pseudoConsole = _pseudoConsole;
            _pseudoConsole = IntPtr.Zero;
        }

        if (pseudoConsole != IntPtr.Zero)
            ClosePseudoConsoleNative(pseudoConsole);
    }

    public override void Dispose()
    {
        ClosePseudoConsole();
        lock (_lock)
        {
            _input.Dispose();
            if (_process != IntPtr.Zero)
                CloseHandle(_process);
            _process = IntPtr.Zero;
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Coord
    {
        public short X;
        public short Y;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfo
    {
        public int Size;
        public IntPtr Reserved;
        public IntPtr Desktop;
        public IntPtr Title;
        public int X;
        public int Y;
        public int XSize;
        public int YSize;
        public int XCountChars;
        public int YCountChars;
        public int FillAttribute;
        public int Flags;
        public short ShowWindow;
        public short Reserved2Size;
        public IntPtr Reserved2;
        public IntPtr StdInput;
        public IntPtr StdOutput;
        public IntPtr StdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfoEx
    {
        public StartupInfo StartupInfo;
        public IntPtr AttributeList;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation
    {
        public IntPtr Process;
        public IntPtr Thread;
        public int ProcessId;
        public int ThreadId;
    }

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool CreatePipe(out SafeFileHandle read, out SafeFileHandle write, IntPtr attributes, int size);

    [LibraryImport("kernel32.dll")]
    private static partial int CreatePseudoConsole(Coord size, SafeFileHandle input, SafeFileHandle output, uint flags, out IntPtr pseudoConsole);

    [LibraryImport("kernel32.dll", EntryPoint = "ClosePseudoConsole")]
    private static partial void ClosePseudoConsoleNative(IntPtr pseudoConsole);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref nint size);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute, IntPtr value, nint size, IntPtr previousValue, IntPtr returnSize);

    [LibraryImport("kernel32.dll")]
    private static partial void DeleteProcThreadAttributeList(IntPtr list);

    [LibraryImport("kernel32.dll", SetLastError = true, StringMarshalling = StringMarshalling.Utf16)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool CreateProcessW(string? applicationName, IntPtr commandLine, IntPtr processAttributes,
        IntPtr threadAttributes, [MarshalAs(UnmanagedType.Bool)] bool inheritHandles, uint creationFlags, IntPtr environment,
        string? currentDirectory, ref StartupInfoEx startupInfo, out ProcessInformation processInformation);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    private static partial uint WaitForSingleObject(IntPtr handle, uint milliseconds);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool GetExitCodeProcess(IntPtr process, out uint exitCode);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool TerminateProcess(IntPtr process, uint exitCode);

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool CloseHandle(IntPtr handle);
}

/// <summary>Joins arguments into one Windows command line that CommandLineToArgvW and the C runtime split back unchanged.</summary>
internal static class WindowsCommandLine
{
    public static string Join(IReadOnlyList<string> arguments)
    {
        var line = new StringBuilder();
        foreach (var argument in arguments)
        {
            if (line.Length > 0)
                line.Append(' ');
            Append(line, argument);
        }

        return line.ToString();
    }

    private static void Append(StringBuilder line, string argument)
    {
        if (argument.Length > 0 && argument.IndexOfAny([' ', '\t', '\n', '\v', '"']) < 0)
        {
            line.Append(argument);
            return;
        }

        line.Append('"');
        for (var i = 0; i < argument.Length; i++)
        {
            var backslashes = 0;
            while (i < argument.Length && argument[i] == '\\')
            {
                backslashes++;
                i++;
            }

            if (i == argument.Length)
            {
                // Backslashes before the closing quote are doubled.
                line.Append('\\', backslashes * 2);
                break;
            }

            if (argument[i] == '"')
            {
                // Backslashes before a quote are doubled, and the quote is escaped.
                line.Append('\\', backslashes * 2 + 1).Append('"');
            }
            else
            {
                line.Append('\\', backslashes).Append(argument[i]);
            }
        }

        line.Append('"');
    }
}
