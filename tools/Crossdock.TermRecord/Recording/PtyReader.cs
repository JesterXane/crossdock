namespace Crossdock.TermRecord.Recording;

/// <summary>What poll reported for a pty master (the Linux POLLIN, POLLERR and POLLHUP bits).</summary>
[Flags]
internal enum PtyEvents : short
{
    None = 0,
    Input = 0x1,
    Error = 0x8,
    HangUp = 0x10,
}

/// <summary>The master side of a pseudo-terminal, as <see cref="PtyReader"/> reads it.</summary>
internal interface IPtyMaster
{
    /// <summary>
    /// Waits up to <paramref name="timeoutMs"/> for something to report: 0 on timeout, more than 0 with
    /// <paramref name="events"/> set, <see cref="PtyReader.Interrupted"/> to try again, or below 0 on failure.
    /// </summary>
    int Poll(int timeoutMs, out PtyEvents events);

    /// <summary>
    /// Reads into <paramref name="buffer"/>: the number of bytes read, 0 at the end (EIO once no one holds the terminal side,
    /// or any other error), or <see cref="PtyReader.Interrupted"/> to try again.
    /// </summary>
    int Read(Span<byte> buffer);
}

/// <summary>Reads a pseudo-terminal's master side to the end of the command's output.</summary>
/// <remarks>
/// <para>
/// The recorder holds its own descriptor of the terminal side while the command runs, so the master cannot report the
/// end early. Once the command has exited, reading goes on until <see cref="QuietMs"/> pass without output; only then is
/// that descriptor released, and reading ends at EIO (no one holds the terminal side) or after
/// <see cref="UnixPseudoTerminal.DrainIdleMs"/> more without output (a background process the command left still holds it).
/// </para>
/// <para>
/// Why the wait: the kernel moves what a program writes to the terminal side into the master's read buffer a little later
/// (the pty's flip buffer is pushed by a worker). On Linux CI, a command's last write (the CR LF that the terminal's
/// output processing makes of "\n") was still on its way when the command exited; the recorder released the terminal
/// side at once and the master read EIO, so the CR LF was lost and the next prompt was drawn on the same line as the
/// output. Holding the terminal side open keeps EIO away until the output has arrived.
/// </para>
/// <para>A hang-up reported by poll does not end reading either: a read follows, and only EIO ends it.</para>
/// </remarks>
internal static class PtyReader
{
    /// <summary>A call interrupted by a signal (EINTR): try again.</summary>
    public const int Interrupted = int.MinValue;

    /// <summary>How long the master must stay quiet after the command exits before the terminal side is released.</summary>
    public const int QuietMs = 100;

    private const int PollMs = 25;

    public static void ReadAll(IPtyMaster master, Func<bool> exited, Action releaseTerminalSide, Action<string> output)
    {
        var sink = new Utf8Sink(output);
        var buffer = new byte[8192];
        var released = false;
        var idleSinceExitMs = 0;
        try
        {
            while (true)
            {
                var ready = master.Poll(PollMs, out _);
                if (ready == Interrupted)
                    continue;
                if (ready < 0)
                    break;
                if (ready == 0)
                {
                    if (!exited())
                        continue;
                    idleSinceExitMs += PollMs;
                    if (!released && idleSinceExitMs >= QuietMs)
                    {
                        releaseTerminalSide();
                        released = true;
                        idleSinceExitMs = 0;
                    }
                    else if (released && idleSinceExitMs >= UnixPseudoTerminal.DrainIdleMs)
                    {
                        break;
                    }

                    continue;
                }

                var read = master.Read(buffer);
                if (read == Interrupted)
                    continue;
                if (read <= 0)
                    break;
                idleSinceExitMs = 0;
                sink.Write(buffer.AsSpan(0, read));
            }
        }
        finally
        {
            if (!released)
                releaseTerminalSide();
        }

        sink.Flush();
    }
}
