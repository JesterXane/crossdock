using System.Globalization;
using System.Text;
using Crossdock.TermRecord;

// Crossdock.TermRecord: records terminal sessions and renders them as an animated SVG (text stays text) and a PNG of the
// last frame.
//
//   record --out <path> [--title <text>] [--cols 100] [--rows 30] [--max-idle 2000] [--type-delay 40]
//          [--cwd <dir>] [--allow-failure] --command "<command line>" [--command ...]
//       Runs each command in turn (no shell) and writes <path>.svg (animated) and <path>.png (last frame).
//
//   render --out <path> [--title <text>] [--cols <n>] (--in <file> | --markdown <file>) [...]
//       Draws files as one still picture, in the order given: <path>.svg and <path>.png. --in is text (escape sequences
//       allowed); --markdown is a benchmark report in GitHub Markdown (BenchmarkDotNet's *-report-github.md, or the
//       append latency report), drawn with its tables aligned.
//
//   chart history --results <tree> --class <machine class> --bench <suite/name> --out <path> [--last 30]
//   chart bars --run <run file> [--suite <name>] --out <path>
//       CrossDB benchmark charts from the result format (DB 9, JAM-736): one benchmark's history on one machine class
//       (a checkout of the bench-results branch), or one run's benchmarks against their hardware limits. Writes
//       <path>.svg and <path>.png.
//
//   chart values --in <tsv> --unit <unit> [--title <text>] --out <path>
//       One bar per line of a tab-separated file ('label<TAB>value', '-' for not measured; '#' lines skipped), for
//       numbers the result format does not hold (JAM-954). --unit bytes prints kB, MB and GB; any other unit is
//       printed after the number. Writes <path>.svg and <path>.png.
//   chart csv --out <path> --csv <file> --unit <text> [--title <text>] --group <name> [...] [--neutral <name> ...]
//       Draws a horizontal bar chart with confidence-interval whiskers (CSV header: panel,label,group,value,low,high)
//       as <path>.svg and <path>.png. Each --group takes the next categorical color, in the order given (at most 3);
//       each --neutral group is drawn in gray (JAM-942).
return await Cli.RunAsync(args, Console.Out, Console.Error);

namespace Crossdock.TermRecord
{
    using Crossdock.TermRecord.Recording;
    using Crossdock.TermRecord.Rendering;
    using Crossdock.TermRecord.Terminal;

    internal static class Cli
    {
        public static async Task<int> RunAsync(string[] args, TextWriter output, TextWriter error)
        {
            if (args.Length > 0 && args[0] == "chart")
            {
                return args.Length > 1 && args[1] == "csv"
                    ? await ChartAsync(args[2..], output, error)
                    : await Charts.ChartCommand.RunAsync(args[1..], output, error);
            }

            if (args.Length == 0 || args[0] is not ("record" or "render"))
            {
                error.WriteLine("usage: record --out <path> --command \"<command line>\" [...] | render --out <path> (--in <file> | --markdown <file>) [...] | chart (history|bars|values|csv) ...");
                return 2;
            }

            Options options;
            try
            {
                options = Options.Parse(args.Skip(1).ToArray());
            }
            catch (ArgumentException e)
            {
                error.WriteLine(e.Message);
                return 2;
            }

            TerminalRecording recording;
            var exitCode = 0;
            if (args[0] == "record")
            {
                if (options.Commands.Count == 0)
                {
                    error.WriteLine("record needs at least one --command.");
                    return 2;
                }

                var recorder = new CommandRecorder(new RecorderOptions
                {
                    Columns = options.Columns ?? 100,
                    Rows = options.Rows,
                    TypeDelayMs = options.TypeDelayMs,
                    WorkingDirectory = options.WorkingDirectory,
                });
                var results = await recorder.RunAsync(options.Commands);
                recording = TerminalRecording.FromEvents(options.Title, options.Columns ?? 100, options.Rows, recorder.Events,
                    new TimelineOptions { MaxIdleMs = options.MaxIdleMs });
                output.WriteLine("captured through: " + string.Join(", ", results.Select(r => r.Capture switch
                {
                    CaptureKind.PseudoTerminal => "a pseudo-terminal",
                    _ => "pipes",
                }).Distinct()));
                foreach (var result in results.Where(r => r.ExitCode != 0))
                {
                    error.WriteLine($"exit code {result.ExitCode}: {result.CommandLine}");
                    if (!options.AllowFailure)
                        exitCode = 1;
                }
            }
            else
            {
                if (options.Inputs.Count == 0)
                {
                    error.WriteLine("render needs at least one --in or --markdown.");
                    return 2;
                }

                recording = Still(options.Title, RenderInputs(options.Inputs), options.Columns);
            }

            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(options.Output))!);
            var svgPath = options.Output + ".svg";
            await File.WriteAllTextAsync(svgPath, new SvgRenderer(Theme.Dark).Render(recording), new UTF8Encoding(false));
            output.WriteLine(string.Create(CultureInfo.InvariantCulture,
                $"{svgPath}: {recording.Frames.Count} frames, {recording.DurationMs / 1000.0:0.0} s, {new FileInfo(svgPath).Length:N0} bytes"));

            var pngPath = options.Output + ".png";
            await File.WriteAllBytesAsync(pngPath, new PngRenderer(Theme.Dark, GlyphSources.Default).Render(options.Title, recording.LastScreen));
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"{pngPath}: {new FileInfo(pngPath).Length:N0} bytes"));

            return exitCode;
        }

        /// <summary>The <c>chart csv</c> command: a bar chart with confidence-interval whiskers, as an SVG and a PNG.</summary>
        internal static async Task<int> ChartAsync(string[] args, TextWriter output, TextWriter error)
        {
            string? outPath = null, csvPath = null, unit = null;
            var title = "Crossdock";
            var groups = new List<string>();
            var neutral = new List<string>();
            for (var i = 0; i < args.Length; i++)
            {
                string Value() => i + 1 < args.Length ? args[++i] : throw new ArgumentException($"{args[i]} needs a value");
                try
                {
                    switch (args[i])
                    {
                        case "--out": outPath = Value(); break;
                        case "--csv": csvPath = Value(); break;
                        case "--unit": unit = Value(); break;
                        case "--title": title = Value(); break;
                        case "--group": groups.Add(Value()); break;
                        case "--neutral": neutral.Add(Value()); break;
                        default: throw new ArgumentException($"unknown option {args[i]}");
                    }
                }
                catch (ArgumentException e)
                {
                    error.WriteLine(e.Message);
                    return 2;
                }
            }

            if (outPath is null || csvPath is null || unit is null || groups.Count == 0)
            {
                error.WriteLine("chart csv needs --out, --csv, --unit and at least one --group.");
                return 2;
            }

            BarChart chart;
            try
            {
                chart = new BarChart(Theme.Dark, BarChart.ParseCsv(await File.ReadAllTextAsync(csvPath)), groups, neutral, unit);
            }
            catch (ArgumentException e)
            {
                error.WriteLine($"{csvPath}: {e.Message}");
                return 2;
            }

            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(outPath))!);
            await File.WriteAllTextAsync(outPath + ".svg", chart.RenderSvg(title), new UTF8Encoding(false));
            await File.WriteAllBytesAsync(outPath + ".png", chart.RenderPng(title, GlyphSources.Default));
            output.WriteLine($"{outPath}.svg, {outPath}.png");
            return 0;
        }

        /// <summary>
        /// The text of the inputs, in order, separated by blank lines. Consecutive Markdown reports are drawn together, so
        /// their shared environment lines appear once.
        /// </summary>
        internal static string RenderInputs(IReadOnlyList<RenderInput> inputs)
        {
            var parts = new List<string>();
            var reports = new List<(string Name, string Markdown)>();
            void FlushReports()
            {
                if (reports.Count > 0)
                    parts.Add(MarkdownReport.ToTerminalText(reports));
                reports.Clear();
            }

            foreach (var input in inputs)
            {
                var content = File.ReadAllText(input.Path);
                if (input.Markdown)
                {
                    reports.Add((MarkdownReport.NameOf(input.Path), content));
                    continue;
                }

                FlushReports();
                parts.Add(content.Replace("\r\n", "\n", StringComparison.Ordinal).TrimEnd('\n'));
            }

            FlushReports();
            return string.Join("\n\n", parts);
        }

        /// <summary>Text drawn as one still screen: as wide as its widest line (or <paramref name="columns"/>), as tall as needed.</summary>
        internal static TerminalRecording Still(string title, string text, int? columns)
        {
            var lines = text.Split('\n');
            var width = columns ?? Math.Max(1, lines.Max(VisibleLength));
            var rows = 0;
            foreach (var line in lines)
                rows += Math.Max(1, (VisibleLength(line) + width - 1) / width);

            var screen = new Screen(width, Math.Max(rows, 1));
            screen.Write(text);
            return TerminalRecording.Still(title, screen.Snapshot());
        }

        /// <summary>Characters a line takes on screen: escape sequences and control characters take none.</summary>
        internal static int VisibleLength(string line)
        {
            var counter = new PrintCounter();
            new AnsiParser(counter).Feed(line);
            return counter.Count;
        }

        private sealed class PrintCounter : IAnsiHandler
        {
            public int Count { get; private set; }

            public void Print(Rune rune) => Count++;

            public void Execute(char control)
            {
                if (control == '\t')
                    Count = (Count / 8 + 1) * 8;
            }

            public void Csi(char privateMarker, IReadOnlyList<int> parameters, string intermediates, char final)
            {
            }

            public void Escape(string intermediates, char final)
            {
            }

            public void OperatingSystemCommand(string text)
            {
            }
        }
    }

    /// <summary>A file to render: text with escape sequences, or a Markdown benchmark report.</summary>
    internal sealed record RenderInput(string Path, bool Markdown);

    /// <summary>The parsed command line.</summary>
    internal sealed record Options
    {
        public string Output { get; private init; } = "";

        public string Title { get; private init; } = "Terminal";

        public int? Columns { get; private init; }

        public int Rows { get; private init; } = 30;

        public int MaxIdleMs { get; private init; } = 2000;

        public int TypeDelayMs { get; private init; } = 40;

        public string? WorkingDirectory { get; private init; }

        public bool AllowFailure { get; private init; }

        public List<string> Commands { get; } = [];

        public List<RenderInput> Inputs { get; } = [];

        public static Options Parse(string[] args)
        {
            var options = new Options();
            for (var i = 0; i < args.Length; i++)
            {
                string Value() => i + 1 < args.Length ? args[++i] : throw new ArgumentException($"{args[i]} needs a value.");
                int Number(int min)
                {
                    var name = args[i];
                    var value = Value();
                    return int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var n) && n >= min
                        ? n
                        : throw new ArgumentException($"{name} must be a whole number of at least {min}; it is '{value}'.");
                }

                options = args[i] switch
                {
                    "--out" => options with { Output = Value() },
                    "--title" => options with { Title = Value() },
                    "--cols" => options with { Columns = Number(1) },
                    "--rows" => options with { Rows = Number(1) },
                    "--max-idle" => options with { MaxIdleMs = Number(1) },
                    "--type-delay" => options with { TypeDelayMs = Number(0) },
                    "--cwd" => options with { WorkingDirectory = Value() },
                    "--allow-failure" => options with { AllowFailure = true },
                    "--command" => options.With(o => o.Commands.Add(Value())),
                    "--in" => options.With(o => o.Inputs.Add(new RenderInput(Value(), Markdown: false))),
                    "--markdown" => options.With(o => o.Inputs.Add(new RenderInput(Value(), Markdown: true))),
                    _ => throw new ArgumentException($"Unknown option '{args[i]}'."),
                };
            }

            if (options.Output.Length == 0)
                throw new ArgumentException("--out is required.");
            return options;
        }

        private Options With(Action<Options> change)
        {
            change(this);
            return this;
        }
    }
}
