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
internal static class PtyReader
{
    /// <summary>A call interrupted by a signal (EINTR): try again.</summary>
    public const int Interrupted = int.MinValue;

    private const int PollMs = 50;

    /// <summary>
    /// Reads until the master reports the end, or, once <paramref name="exited"/> is true, until
    /// <see cref="UnixPseudoTerminal.DrainIdleMs"/> pass without output.
    /// </summary>
    /// <remarks>
    /// A hang-up is not the end. When the command closes the terminal side, the kernel may still hold output it wrote just
    /// before, not yet moved to the master's read buffer, and poll can report the hang-up without input. A read moves that
    /// output and returns it; only then does the master read EIO. Stopping at the hang-up lost the CR LF a program wrote
    /// last (seen on Linux CI: the next prompt was drawn on the same line as the output).
    /// </remarks>
    public static void ReadAll(IPtyMaster master, Func<bool> exited, Action<string> output)
    {
        var sink = new Utf8Sink(output);
        var buffer = new byte[8192];
        var idleSinceExitMs = 0;
        while (true)
        {
            var ready = master.Poll(PollMs, out _);
            if (ready == Interrupted)
                continue;
            if (ready < 0)
                break;
            if (ready == 0)
            {
                if (exited() && (idleSinceExitMs += PollMs) >= UnixPseudoTerminal.DrainIdleMs)
                    break;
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

        sink.Flush();
    }
}
