using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Recording;

/// <summary>Output as it arrived: <see cref="Text"/> written <see cref="TimeMs"/> milliseconds after the recording began.</summary>
internal sealed record OutputEvent(long TimeMs, string Text);

/// <summary>A frame of the finished animation: what the screen showed from <see cref="StartMs"/> for <see cref="DurationMs"/>.</summary>
internal sealed record Frame(long StartMs, long DurationMs, ScreenSnapshot Screen);

/// <summary>How recorded output becomes frames.</summary>
internal sealed record TimelineOptions
{
    /// <summary>Changes closer together than this are merged into one frame (the later content wins).</summary>
    public int MinFrameMs { get; init; } = 33;

    /// <summary>A pause longer than this is shortened to it, so waiting does not dominate the animation.</summary>
    public int MaxIdleMs { get; init; } = 2000;

    /// <summary>How long the last frame stays before the animation starts again.</summary>
    public int FinalHoldMs { get; init; } = 5000;
}

/// <summary>A recorded terminal session: its size, title and frames.</summary>
internal sealed record TerminalRecording(string Title, int Columns, int Rows, IReadOnlyList<Frame> Frames)
{
    public long DurationMs => Frames.Count == 0 ? 0 : Frames[^1].StartMs + Frames[^1].DurationMs;

    public ScreenSnapshot LastScreen => Frames[^1].Screen;

    /// <summary>
    /// Plays <paramref name="events"/> on a screen of the given size and turns the screens they produce into frames:
    /// unchanged screens are dropped, changes closer than <see cref="TimelineOptions.MinFrameMs"/> are merged, pauses are
    /// capped at <see cref="TimelineOptions.MaxIdleMs"/>, and the last frame is held for
    /// <see cref="TimelineOptions.FinalHoldMs"/>. Events must be in time order.
    /// </summary>
    public static TerminalRecording FromEvents(string title, int columns, int rows, IEnumerable<OutputEvent> events, TimelineOptions? options = null)
    {
        options ??= new TimelineOptions();
        var screen = new Screen(columns, rows);
        var snapshots = new List<(long TimeMs, ScreenSnapshot Screen)> { (0, screen.Snapshot()) };
        var last = -1L;
        foreach (var e in events)
        {
            if (e.TimeMs < last)
                throw new ArgumentException("Output events must be in time order.", nameof(events));
            last = e.TimeMs;
            screen.Write(e.Text);
            snapshots.Add((e.TimeMs, screen.Snapshot()));
        }

        return new TerminalRecording(title, columns, rows, BuildFrames(snapshots, options));
    }

    /// <summary>One frame showing <paramref name="screen"/>: a still picture.</summary>
    public static TerminalRecording Still(string title, ScreenSnapshot screen) =>
        new(title, screen.Columns, screen.Lines.Count, [new Frame(0, 0, screen)]);

    internal static List<Frame> BuildFrames(IReadOnlyList<(long TimeMs, ScreenSnapshot Screen)> snapshots, TimelineOptions options)
    {
        // Keep a frame per visible change, at least MinFrameMs apart; a change that comes sooner replaces the content of the
        // frame before it.
        var kept = new List<(long TimeMs, ScreenSnapshot Screen)>();
        foreach (var snapshot in snapshots)
        {
            if (kept.Count > 0 && kept[^1].Screen.SameContent(snapshot.Screen))
                continue;
            if (kept.Count > 0 && snapshot.TimeMs - kept[^1].TimeMs < options.MinFrameMs)
            {
                kept[^1] = (kept[^1].TimeMs, snapshot.Screen);
                if (kept.Count > 1 && kept[^2].Screen.SameContent(kept[^1].Screen))
                    kept.RemoveAt(kept.Count - 1);
                continue;
            }

            kept.Add(snapshot);
        }

        var frames = new List<Frame>(kept.Count);
        var start = 0L;
        for (var i = 0; i < kept.Count; i++)
        {
            var duration = i + 1 < kept.Count
                ? Math.Clamp(kept[i + 1].TimeMs - kept[i].TimeMs, 1, options.MaxIdleMs)
                : options.FinalHoldMs;
            frames.Add(new Frame(start, duration, kept[i].Screen));
            start += duration;
        }

        return frames;
    }
}
