namespace Crossdock.Orm.Demo;

/// <summary>
/// Writes the demo's narration: titles, numbered steps, code, facts and results, colored with ANSI escape sequences
/// (written directly, so the colors survive a pipe and the terminal recorder sees them). Pauses between steps keep a
/// live run readable; a pace of 0 removes them (tests).
/// </summary>
internal sealed class Narrator(TextWriter output, bool color, double pace)
{
    private const string Reset = "\e[0m";
    private int _step;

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

    /// <summary>A command or a line of C#, as typed.</summary>
    public void Code(string text)
    {
        output.WriteLine($"  {Paint("35", text)}");
        Pause(450);
    }

    /// <summary>A line of output or data, shown without a pause.</summary>
    public void Data(string text) => output.WriteLine($"    {text}");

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

    public string Paint(string sgr, string text) => color ? $"\e[{sgr}m{text}{Reset}" : text;

    public string Dim(string text) => Paint("2", text);

    public string Red(string text) => Paint("31", text);

    public void Pause(int milliseconds)
    {
        output.Flush();
        if (pace > 0)
        {
            Thread.Sleep(TimeSpan.FromMilliseconds(milliseconds * pace));
        }
    }
}
