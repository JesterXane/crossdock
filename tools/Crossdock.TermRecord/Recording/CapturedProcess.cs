using System.Diagnostics;
using System.Text;

namespace Crossdock.TermRecord.Recording;

/// <summary>How a command's output is captured.</summary>
internal enum CaptureMode
{
    /// <summary>A pseudo-terminal where the operating system has one this tool supports, pipes otherwise.</summary>
    Auto,

    /// <summary>A pseudo-terminal only; starting fails where none is supported.</summary>
    PseudoTerminal,

    /// <summary>Pipes for standard output and standard error.</summary>
    Pipes,
}

/// <summary>How a command's output was captured.</summary>
internal enum CaptureKind
{
    /// <summary>
    /// A pseudo-terminal: the command sees a terminal of the recording's size, so it keeps its colors and its terminal
    /// layout. Windows: a pseudoconsole (ConPTY). Linux: a pty pair, the command started in its own session with the pty
    /// as its controlling terminal.
    /// </summary>
    PseudoTerminal,

    /// <summary>Pipes: the command sees redirected output, so it may drop colors.</summary>
    Pipes,
}

/// <summary>What to start: the program and its arguments, where, with which variables, and the terminal size.</summary>
internal sealed record ProcessLaunch(
    IReadOnlyList<string> Arguments,
    string WorkingDirectory,
    IReadOnlyDictionary<string, string> Environment,
    int Columns,
    int Rows);

/// <summary>
/// A started command whose output is being captured. Output arrives through the callback given at start, as text, on a
/// background thread, in the order it was read. <see cref="Completion"/> ends when the command has exited and its
/// output has been read.
/// </summary>
internal abstract class CapturedProcess : IDisposable
{
    public abstract CaptureKind Kind { get; }

    /// <summary>The exit code, once the command has exited and all its output has been delivered.</summary>
    public abstract Task<int> Completion { get; }

    /// <summary>Writes to the command's input, as a terminal answers a program's query. Ignored when there is no input.</summary>
    public abstract void WriteInput(string text);

    /// <summary>Ends the command and everything it started in the terminal.</summary>
    public abstract void Kill();

    public abstract void Dispose();

    /// <summary>Whether this operating system has a pseudo-terminal this tool supports.</summary>
    public static bool PseudoTerminalSupported =>
        WindowsPseudoConsole.IsSupported || UnixPseudoTerminal.IsSupported;

    /// <summary>Starts a command. Errors starting it (such as a program that does not exist) are thrown.</summary>
    public static CapturedProcess Start(ProcessLaunch launch, CaptureMode mode, Action<string> output)
    {
        if (mode != CaptureMode.Pipes)
        {
            if (WindowsPseudoConsole.IsSupported)
                return WindowsPseudoConsole.Start(launch, output);
            if (UnixPseudoTerminal.IsSupported)
                return UnixPseudoTerminal.Start(launch, output);
            if (mode == CaptureMode.PseudoTerminal)
                throw new PlatformNotSupportedException("No supported pseudo-terminal: one needs Windows 10 1809 or later (ConPTY) or Linux with glibc.");
        }

        return PipeProcess.Start(launch, output);
    }
}

/// <summary>Decodes UTF-8 output that arrives in pieces, keeping a character split between pieces whole.</summary>
internal sealed class Utf8Sink(Action<string> output)
{
    private readonly Decoder _decoder = Encoding.UTF8.GetDecoder();
    private char[] _chars = [];

    public void Write(ReadOnlySpan<byte> bytes, bool flush = false)
    {
        var needed = _decoder.GetCharCount(bytes, flush);
        if (_chars.Length < needed)
            _chars = new char[Math.Max(needed, 1024)];
        var count = _decoder.GetChars(bytes, _chars, flush);
        if (count > 0)
            output(new string(_chars, 0, count));
    }

    public void Flush() => Write([], flush: true);
}

/// <summary>Captures through pipes, with <see cref="Process"/>: standard output and standard error, read at once.</summary>
internal sealed class PipeProcess : CapturedProcess
{
    private readonly Process _process;

    private PipeProcess(Process process, Task<int> completion)
    {
        _process = process;
        Completion = completion;
    }

    public override CaptureKind Kind => CaptureKind.Pipes;

    public override Task<int> Completion { get; }

    public static PipeProcess Start(ProcessLaunch launch, Action<string> output)
    {
        var start = new ProcessStartInfo(launch.Arguments[0])
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            UseShellExecute = false,
            WorkingDirectory = launch.WorkingDirectory,
        };
        foreach (var argument in launch.Arguments.Skip(1))
            start.ArgumentList.Add(argument);
        start.Environment.Clear();
        foreach (var (name, value) in launch.Environment)
            start.Environment[name] = value;

        var process = Process.Start(start) ?? throw new InvalidOperationException($"'{launch.Arguments[0]}' did not start.");
        process.StandardInput.Close();
        return new PipeProcess(process, RunAsync(process, output));
    }

    private static async Task<int> RunAsync(Process process, Action<string> output)
    {
        await Task.WhenAll(
            Task.Run(() => Pump(process.StandardOutput.BaseStream, output)),
            Task.Run(() => Pump(process.StandardError.BaseStream, output)));
        await process.WaitForExitAsync();
        return process.ExitCode;
    }

    private static void Pump(Stream stream, Action<string> output)
    {
        var sink = new Utf8Sink(output);
        var buffer = new byte[8192];
        int read;
        while ((read = stream.Read(buffer)) > 0)
            sink.Write(buffer.AsSpan(0, read));
        sink.Flush();
    }

    public override void WriteInput(string text)
    {
    }

    public override void Kill()
    {
        try
        {
            _process.Kill(entireProcessTree: true);
        }
        catch (InvalidOperationException)
        {
            // Already exited.
        }
    }

    public override void Dispose() => _process.Dispose();
}
