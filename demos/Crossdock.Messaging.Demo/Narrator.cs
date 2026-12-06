using System.Globalization;

namespace Crossdock.Messaging.Demo;

/// <summary>
/// Writes the demo's narration: titles, numbered steps, facts and results, colored with ANSI escape sequences (written
/// directly, so the colors survive a pipe and the terminal recorder sees them). Pauses between steps keep a live run
/// readable; a pace of 0 removes them (tests).
/// </summary>
internal sealed class Narrator(TextWriter output, bool color, double pace)
{
    private const string Reset = "\e[0m";
    private int _step;

    public TextWriter Output => output;

    public bool Color => color;

    public double Pace => pace;

    public void Title(string text)
    {
        _step = 0;
        output.WriteLine();
        output.WriteLine(Paint("1;97;44", $"  {text}  "));
        Pause(800);
    }

    public void Step(string text)
    {
        _step++;
        output.WriteLine();
        output.WriteLine($"{Paint("1;36", $"Step {_step}.")} {Paint("1", text)}");
        Pause(900);
    }

    /// <summary>An explanatory line under a step.</summary>
    public void Say(string text)
    {
        output.WriteLine($"  {text}");
        Pause(350);
    }

    /// <summary>A line of data (a table row, a record), shown without a pause.</summary>
    public void Data(string text) => output.WriteLine($"    {text}");

    public void DataHeader(string text) => output.WriteLine($"    {Paint("2", text)}");

    public void Good(string text)
    {
        output.WriteLine($"  {Paint("1;32", "OK")}  {text}");
        Pause(600);
    }

    public void Bad(string text)
    {
        output.WriteLine($"  {Paint("1;31", "FAIL")}  {text}");
        Pause(600);
    }

    public void Alert(string label, string text)
    {
        output.WriteLine($"  {Paint("1;97;41", $" {label} ")}  {text}");
        Pause(900);
    }

    public void Note(string text)
    {
        output.WriteLine($"  {Paint("33", text)}");
        Pause(350);
    }

    private string? _progress;

    /// <summary>Rewrites the current line (a progress counter). Without color only the final value is written.</summary>
    public void Progress(string text)
    {
        _progress = text;
        if (!color)
            return;
        output.Write($"\r  {text}\e[K");
        output.Flush();
    }

    /// <summary>Removes the progress line without keeping it, so other output can take its place.</summary>
    public void ClearProgress()
    {
        if (color && _progress is not null)
            output.Write("\r\e[K");
        _progress = null;
    }

    public void EndProgress()
    {
        if (!color && _progress is not null)
            output.Write($"  {_progress}");
        _progress = null;
        output.WriteLine();
    }

    private int _panelLines;
    private IReadOnlyList<string>? _pendingPanel;

    /// <summary>
    /// Draws a block of lines that later calls redraw in place (cursor up, then each line again), for a live view. Without
    /// color the block is written once, at <see cref="EndPanel"/>, so plain output stays a clean log.
    /// </summary>
    public void Panel(IReadOnlyList<string> lines)
    {
        if (!color)
        {
            _pendingPanel = lines;
            return;
        }

        var text = new System.Text.StringBuilder();
        if (_panelLines > 0)
            text.Append($"\e[{_panelLines}A");
        foreach (var line in lines)
            text.Append($"\r    {line}\e[K\n");
        for (var i = lines.Count; i < _panelLines; i++)
            text.Append("\r\e[K\n"); // a shorter panel clears the lines the longer one used
        output.Write(text.ToString());
        _panelLines = Math.Max(lines.Count, _panelLines);
        output.Flush();
    }

    /// <summary>Ends the live view: the next panel starts below it.</summary>
    public void EndPanel()
    {
        if (!color && _pendingPanel is not null)
        {
            foreach (var line in _pendingPanel)
                output.WriteLine($"    {line}");
        }

        _pendingPanel = null;
        _panelLines = 0;
    }

    public string Paint(string sgr, string text) => color ? $"\e[{sgr}m{text}{Reset}" : text;

    public string Dim(string text) => Paint("2", text);

    public string Bold(string text) => Paint("1", text);

    public string Red(string text) => Paint("31", text);

    public string Green(string text) => Paint("32", text);

    public string Yellow(string text) => Paint("33", text);

    public string Cyan(string text) => Paint("36", text);

    public void Pause(int milliseconds)
    {
        output.Flush();
        if (pace > 0)
            Thread.Sleep(TimeSpan.FromMilliseconds(milliseconds * pace));
    }

    public static string N(long value) => value.ToString("N0", CultureInfo.InvariantCulture);
}
